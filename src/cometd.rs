//! Cometd (Bayeux) endpoint as used by SqueezePlay (Touch/Radio/Controller),
//! Squeezer, iPeng, etc. Supports long-polling and streaming connections,
//! `/slim/request` and `/slim/subscribe` with event-driven refresh.

use crate::server::Server;
use axum::body::Body;
use crate::access::Caller;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use std::net::SocketAddr;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

struct Sub {
    caller: Caller,
    player: Option<String>,
    cmd: Vec<String>,
    interval: Option<Duration>,
    last_sent: Instant,
    dirty_since: Option<Instant>,
    last_menu: Option<Value>,
}

struct Client {
    ip: std::net::IpAddr,
    queue: Mutex<VecDeque<Value>>,
    notify: Notify,
    subs: Mutex<HashMap<String, Sub>>,
    last_seen: Mutex<Instant>,
    /// Streaming connections open for this client: events go down those,
    /// not back in replies to other requests (as LMS does).
    streams: std::sync::atomic::AtomicUsize,
}

/// Counts an open streaming response; dropped when the response ends.
struct StreamGuard(Arc<Client>);

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.0.streams.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Client {
    fn push(&self, v: Value) {
        let mut q = self.queue.lock();
        q.push_back(v);
        // bound memory for clients that vanished without disconnecting
        while q.len() > 500 {
            q.pop_front();
        }
        drop(q);
        self.notify.notify_one();
    }
    fn drain(&self) -> Vec<Value> {
        self.queue.lock().drain(..).collect()
    }
}

static CLIENTS: LazyLock<Mutex<HashMap<String, Arc<Client>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn client(id: &str, ip: std::net::IpAddr) -> Option<Arc<Client>> {
    let c = CLIENTS.lock().get(id).filter(|c| c.ip == ip).cloned();
    if let Some(c) = &c {
        *c.last_seen.lock() = Instant::now();
    }
    c
}

fn advice() -> Value {
    json!({"reconnect": "retry", "interval": 0, "timeout": 60000})
}

fn parse_request(data: &Value) -> (Option<String>, Vec<String>) {
    let req = data.get("request").cloned().unwrap_or(json!([]));
    let player = req.get(0).and_then(|p| p.as_str()).map(|s| s.to_string()).filter(|s| !s.is_empty());
    let cmd: Vec<String> = req.get(1).and_then(|c| c.as_array()).map(|a| a.iter().map(crate::http::value_to_arg).collect()).unwrap_or_default();
    (player, cmd)
}

/// A subscription to popups: pushed as they happen, never refreshed.
fn is_display(cmd: &[String]) -> bool {
    cmd.first().is_some_and(|c| c == "displaystatus")
}

async fn run_cmd(server: &Arc<Server>, caller: &Caller, player: Option<&str>, cmd: &[String]) -> Value {
    match crate::commands::execute(server, caller, player, cmd).await {
        Ok(v) => v,
        Err(e) => json!({"error": e}),
    }
}

pub async fn handle(State(server): State<Arc<Server>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let caller = crate::http::identify_http(&server, addr, &headers, crate::access::Via::Cometd).await;
    let msgs: Vec<Value> = match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Array(a)) => a,
        Ok(v @ Value::Object(_)) => vec![v],
        _ => return (axum::http::StatusCode::BAD_REQUEST, "bad json").into_response(),
    };
    if msgs.len() > 64 { return axum::http::StatusCode::PAYLOAD_TOO_LARGE.into_response(); }
    let mut replies: Vec<Value> = Vec::new();
    let mut spans: Vec<(usize, Value)> = Vec::new();
    let mut wait_client: Option<(Arc<Client>, bool)> = None;
    for m in msgs {
        let channel = m.get("channel").and_then(|c| c.as_str()).unwrap_or("").to_string();
        // Like LMS: when a /slim request has no clientId, it's the first part
        // of its response channel ("/6486f19f/slim/serverstatus"). Orange
        // Squeeze sends subscriptions like that.
        let client_id = m
            .get("clientId")
            .and_then(|c| c.as_str())
            .filter(|c| !c.is_empty())
            .map(|c| c.to_string())
            .or_else(|| {
                let resp = m.get("data")?.get("response")?.as_str()?;
                resp.trim_start_matches('/').split('/').next().map(|c| c.to_string())
            })
            .unwrap_or_default();
        // Like LMS, every reply carries an "id" (empty when the request had
        // none): some apps (e.g. Orange Squeeze) fail without it.
        let id = Some(m.get("id").cloned().unwrap_or_else(|| json!("")));
        spans.push((replies.len(), id.clone().unwrap_or(json!(""))));
        let mut ack = json!({"channel": channel, "successful": true});
        if let Some(id) = &id {
            ack["id"] = id.clone();
        }
        match channel.as_str() {
            "/meta/handshake" => {
                let cid = crate::security::random_hex(16);
                let mut clients = CLIENTS.lock();
                if clients.len() >= 256 { return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response(); }
                clients.insert(
                    cid.clone(),
                    Arc::new(Client {
                        ip: addr.ip(),
                        queue: Mutex::new(VecDeque::new()),
                        notify: Notify::new(),
                        subs: Mutex::new(HashMap::new()),
                        last_seen: Mutex::new(Instant::now()),
                        streams: std::sync::atomic::AtomicUsize::new(0),
                    }),
                );
                ack["clientId"] = json!(cid);
                ack["version"] = json!("1.0");
                ack["supportedConnectionTypes"] = json!(["long-polling", "streaming"]);
                ack["advice"] = advice();
                replies.push(ack);
            }
            "/meta/connect" | "/meta/reconnect" => {
                let Some(c) = client(&client_id, addr.ip()) else {
                    replies.push(json!({"channel": channel, "successful": false, "error": "402::Unknown client", "advice": {"reconnect": "handshake"}}));
                    continue;
                };
                let streaming = m.get("connectionType").and_then(|t| t.as_str()) == Some("streaming");
                ack["clientId"] = json!(client_id);
                ack["advice"] = advice();
                ack["timestamp"] = json!(chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string());
                replies.push(ack);
                wait_client = Some((c, streaming));
            }
            "/meta/disconnect" => {
                if client(&client_id, addr.ip()).is_some() { CLIENTS.lock().remove(&client_id); }
                ack["clientId"] = json!(client_id);
                replies.push(ack);
            }
            "/meta/subscribe" | "/meta/unsubscribe" => {
                ack["clientId"] = json!(client_id);
                ack["subscription"] = m.get("subscription").cloned().unwrap_or(Value::Null);
                replies.push(ack);
            }
            "/slim/subscribe" | "/slim/request" => {
                let Some(c) = client(&client_id, addr.ip()) else {
                    replies.push(json!({"channel": channel, "successful": false, "error": "402::Unknown client", "advice": {"reconnect": "handshake"}}));
                    continue;
                };
                let data = m.get("data").cloned().unwrap_or(json!({}));
                let (player, cmd) = parse_request(&data);
                let response = data.get("response").and_then(|r| r.as_str()).map(|s| s.to_string());
                let result = run_cmd(&server, &caller, player.as_deref(), &cmd).await;
                ack["clientId"] = json!(client_id);
                replies.push(ack);
                // The Radio's own popups: what its last button press did.
                if channel == "/slim/request" && let Some(popup) = crate::commands::popup(&server, &cmd, &result) {
                    let channels: Vec<String> = c.subs.lock().iter()
                        .filter(|(_, s)| is_display(&s.cmd) && s.player.as_deref().zip(player.as_deref()).is_some_and(|(x, y)| x.eq_ignore_ascii_case(y)))
                        .map(|(channel, _)| channel.clone()).collect();
                    for channel in channels {
                        c.push(json!({"channel": channel, "data": {"display": popup}}));
                    }
                }
                if let Some(resp) = &response {
                    let menu = cmd.first().is_some_and(|cmd| cmd == "menustatus");
                    let last_menu = menu.then(|| result.clone());
                    let mut msg = json!({"channel": resp, "data": result});
                    if let Some(id) = &id {
                        msg["id"] = id.clone();
                    }
                    c.push(msg);
                    if channel == "/slim/subscribe" {
                        let interval = cmd
                            .iter()
                            .find_map(|a| a.strip_prefix("subscribe:"))
                            .and_then(|v| v.parse::<u64>().ok())
                            .filter(|v| *v > 0)
                            .map(Duration::from_secs)
                            .or_else(|| menu.then(|| Duration::from_secs(15)));
                        let player = match player {
                            Some(p) => {
                                let p2 = p.clone();
                                server.call(move |core| core.resolve_player(&p2)).await.or(Some(p.to_ascii_lowercase()))
                            }
                            None => None,
                        };
                        let mut subs = c.subs.lock();
                        if subs.len() >= 64 && !subs.contains_key(resp) {
                            return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
                        }
                        subs.insert(resp.clone(), Sub { caller: caller.clone(), player, cmd, interval, last_sent: Instant::now(), dirty_since: None, last_menu });
                    }
                }
            }
            "/slim/unsubscribe" => {
                if let Some(c) = client(&client_id, addr.ip())
                    && let Some(u) = m.get("data").and_then(|d| d.get("unsubscribe")).and_then(|u| u.as_str()) {
                        c.subs.lock().remove(u);
                    }
                ack["clientId"] = json!(client_id);
                replies.push(ack);
            }
            _ => {
                ack["successful"] = json!(false);
                ack["error"] = json!("unsupported channel");
                replies.push(ack);
            }
        }
    }
    // Each message's replies (errors included) carry its id.
    for (i, (start, id)) in spans.iter().enumerate() {
        let end = spans.get(i + 1).map(|s| s.0).unwrap_or(replies.len());
        for r in &mut replies[*start..end] {
            if r.get("id").is_none() {
                r["id"] = id.clone();
            }
        }
    }

    match wait_client {
        None => {
            // Deliver anything produced by these requests right away.
            if let Some(cid) = replies.iter().find_map(|r| r.get("clientId").and_then(|c| c.as_str()).map(|s| s.to_string()))
                && let Some(c) = client(&cid, addr.ip())
                && c.streams.load(std::sync::atomic::Ordering::SeqCst) == 0
            {
                replies.extend(c.drain());
            }
            json_response(Value::Array(replies))
        }
        Some((c, false)) => {
            // long-polling: wait for events (or timeout)
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            while c.queue.lock().is_empty() {
                if tokio::time::timeout_at(deadline, c.notify.notified()).await.is_err() {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await; // coalesce bursts
            replies.extend(c.drain());
            json_response(Value::Array(replies))
        }
        Some((c, true)) => {
            // streaming: keep the response open, one JSON array per chunk.
            replies.extend(c.drain());
            let first = serde_json::to_vec(&Value::Array(replies)).unwrap_or_default();
            c.streams.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let guard = Arc::new(StreamGuard(c.clone()));
            let stream = futures_util::stream::unfold((Some(first), c, guard), |(first, c, guard)| async move {
                if let Some(f) = first {
                    return Some((Ok::<_, std::io::Error>(bytes::Bytes::from(f)), (None, c, guard)));
                }
                loop {
                    if !c.queue.lock().is_empty() {
                        break;
                    }
                    if tokio::time::timeout(Duration::from_secs(60), c.notify.notified()).await.is_err() {
                        // keep-alive: empty array
                        return Some((Ok(bytes::Bytes::from_static(b"[]")), (None, c, guard)));
                    }
                }
                let msgs = c.drain();
                let b = serde_json::to_vec(&Value::Array(msgs.clone())).unwrap_or_default();
                Some((Ok(bytes::Bytes::from(b)), (None, c, guard)))
            });
            ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-cache"), (header::PRAGMA, "no-cache"), (header::EXPIRES, "-1")], Body::from_stream(stream)).into_response()
        }
    }
}

fn json_response(v: Value) -> Response {
    ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-cache"), (header::PRAGMA, "no-cache"), (header::EXPIRES, "-1")], serde_json::to_vec(&v).unwrap_or_default()).into_response()
}

/// Background task: marks subscriptions dirty on events, re-runs them
/// (debounced), handles periodic refresh and expires idle clients.
pub async fn run(server: Arc<Server>) {
    let mut events = server.events.subscribe();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            ev = events.recv() => {
                let Ok(ev) = ev else { continue };
                let now = Instant::now();
                let clients: Vec<Arc<Client>> = CLIENTS.lock().values().cloned().collect();
                for c in clients {
                    for sub in c.subs.lock().values_mut().filter(|s| !is_display(&s.cmd)) {
                        let is_server = sub.cmd.first().map(|s| s == "serverstatus").unwrap_or(false);
                        let hit = if sub.last_menu.is_some() {
                            ev.cmd.first().is_some_and(|c| c == "bedtime")
                        } else { match (&ev.player, &sub.player) {
                            (Some(p), Some(sp)) => p == sp,
                            (None, _) => is_server || ev.cmd.first().map(|s| s == "rescan").unwrap_or(false),
                            (Some(_), None) => is_server && ev.cmd.first().map(|s| s != "mixer").unwrap_or(true),
                        }};
                        if hit && sub.dirty_since.is_none() {
                            sub.dirty_since = Some(now);
                        }
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                let clients: Vec<(String, Arc<Client>)> = CLIENTS.lock().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                for (cid, c) in clients {
                    if now.duration_since(*c.last_seen.lock()) > Duration::from_secs(300) {
                        CLIENTS.lock().remove(&cid);
                        continue;
                    }
                    let due: Vec<(String, Caller, Option<String>, Vec<String>)> = {
                        let mut subs = c.subs.lock();
                        subs.iter_mut()
                            .filter(|(_, s)| {
                                s.dirty_since.map(|d| now.duration_since(d) > Duration::from_millis(150)).unwrap_or(false)
                                    || s.interval.map(|i| now.duration_since(s.last_sent) >= i).unwrap_or(false)
                            })
                            .map(|(ch, s)| {
                                s.dirty_since = None;
                                s.last_sent = now;
                                (ch.clone(), s.caller.clone(), s.player.clone(), s.cmd.clone())
                            })
                            .collect()
                    };
                    for (ch, caller, player, cmd) in due {
                        let result = run_cmd(&server, &caller, player.as_deref(), &cmd).await;
                        if cmd.first().is_some_and(|cmd| cmd == "menustatus") {
                            let mut subs = c.subs.lock();
                            let Some(sub) = subs.get_mut(&ch) else { continue };
                            if sub.last_menu.as_ref() == Some(&result) {
                                continue;
                            }
                            sub.last_menu = Some(result.clone());
                        }
                        c.push(json!({"channel": ch, "data": result}));
                    }
                }
            }
        }
    }
}
