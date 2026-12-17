//! Chromecast / Google Cast devices as first-class players.
//!
//! Each Cast device found on the network (mDNS `_googlecast._tcp`) gets a
//! small bridge that presents it to the core as an ordinary player: it is
//! fed the same SlimProto commands (`strm`, `audg`, `aude`) and answers with
//! the same status reports (`STMs`, `STMd`, `STMu`, `STMt`). So queues,
//! parental rules, bedtime, volume limits and every app work unchanged. The
//! device plays our HTTP streams through Trill Cast, falling back to Google’s default receiver.
//!
//! Cast devices can't do sample-accurate timing, so they are never synced
//! with other players.

use crate::core::CoreMsg;
use crate::server::Server;
use crate::slimproto::{ClientMsg, Helo, Stat};
use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

const APP_ID: &str = "3D4475C9";
const DEFAULT_APP_ID: &str = "CC1AD845";
pub(crate) const RECEIVER_ORIGIN: &str = "https://cast.trillplayer.com";
const START_TIMEOUT: Duration = Duration::from_secs(15);
const NS_CONN: &str = "urn:x-cast:com.google.cast.tp.connection";
const NS_HEART: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const NS_RECV: &str = "urn:x-cast:com.google.cast.receiver";
const NS_TRILL: &str = "urn:x-cast:com.trillplayer.slimproto";
const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
const SENDER: &str = "sender-squeeze";

static CONN_IDS: AtomicU64 = AtomicU64::new(1 << 62);

// ------------------------------------------------------------ CastMessage protobuf

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn put_str(out: &mut Vec<u8>, field: u64, s: &str) {
    put_varint(out, field << 3 | 2);
    put_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn encode(dest: &str, ns: &str, payload: &Value) -> Vec<u8> {
    let mut m = Vec::new();
    put_varint(&mut m, 1 << 3); // protocol_version = CASTV2_1_0
    put_varint(&mut m, 0);
    put_str(&mut m, 2, SENDER);
    put_str(&mut m, 3, dest);
    put_str(&mut m, 4, ns);
    put_varint(&mut m, 5 << 3); // payload_type = STRING
    put_varint(&mut m, 0);
    put_str(&mut m, 6, &payload.to_string());
    let mut framed = (m.len() as u32).to_be_bytes().to_vec();
    framed.extend(m);
    framed
}

pub(crate) struct Msg {
    source: String,
    ns: String,
    payload: Value,
}

pub(crate) fn decode(b: &[u8]) -> Option<Msg> {
    let (mut i, mut source, mut ns, mut payload) = (0usize, String::new(), String::new(), String::new());
    let varint = |b: &[u8], i: &mut usize| -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let x = *b.get(*i)?;
            *i += 1;
            v |= ((x & 0x7f) as u64) << shift;
            if x & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    };
    while i < b.len() {
        let key = varint(b, &mut i)?;
        match key & 7 {
            0 => {
                varint(b, &mut i)?;
            }
            2 => {
                let len = usize::try_from(varint(b, &mut i)?).ok()?;
                let s = b.get(i..i.checked_add(len)?)?;
                i += len;
                match key >> 3 {
                    2 => source = String::from_utf8_lossy(s).into(),
                    4 => ns = String::from_utf8_lossy(s).into(),
                    6 => payload = String::from_utf8_lossy(s).into(),
                    _ => {}
                }
            }
            _ => return None,
        }
    }
    Some(Msg { source, ns, payload: serde_json::from_str(&payload).unwrap_or(Value::Null) })
}

// ------------------------------------------------------------ TLS (Cast devices use self-signed certs)

#[derive(Debug)]
struct AcceptAny;
impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        crate::ring_provider().signature_verification_algorithms.supported_schemes()
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(crate::ring_provider()))
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny))
        .with_no_client_auth();
    Arc::new(cfg)
}

// ------------------------------------------------------------ discovery

#[derive(Clone, Debug, PartialEq)]
struct Device {
    id: String,
    name: String,
    model: String,
    addr: SocketAddr,
}

/// A stable, locally administered MAC for a Cast device id.
fn mac_for(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(id.as_bytes());
    format!("02:ca:{:02x}:{:02x}:{:02x}:{:02x}", h[0], h[1], h[2], h[3])
}

pub fn start(server: Arc<Server>) {
    let (tx, mut rx) = mpsc::channel::<Result<Device, String>>(128);
    std::thread::Builder::new()
        .name("cast-mdns".into())
        .spawn(move || {
            let daemon = match mdns_sd::ServiceDaemon::new() {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("Chromecast discovery unavailable: {e}");
                    return;
                }
            };
            let Ok(events) = daemon.browse("_googlecast._tcp.local.") else { return };
            while let Ok(ev) = events.recv() {
                match ev {
                    mdns_sd::ServiceEvent::ServiceResolved(info) => {
                        let Some(ip) = info.get_addresses_v4().into_iter().next() else { continue };
                        let id = info.get_property_val_str("id").unwrap_or(info.get_fullname()).to_string();
                        let dev = Device {
                            name: info.get_property_val_str("fn").unwrap_or("Chromecast").to_string(),
                            model: info.get_property_val_str("md").unwrap_or("Chromecast").to_string(),
                            addr: SocketAddr::new(IpAddr::V4(ip), info.get_port()),
                            id,
                        };
                        if tx.blocking_send(Ok(dev)).is_err() {
                            break;
                        }
                    }
                    mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                        let _ = tx.blocking_send(Err(fullname));
                    }
                    _ => {}
                }
            }
        })
        .ok();
    tokio::spawn(async move {
        let mut running: HashMap<String, (Device, tokio::task::JoinHandle<()>)> = HashMap::new();
        while let Some(ev) = rx.recv().await {
            let Ok(dev) = ev else { continue }; // removals: the bridge notices the lost connection itself
            let IpAddr::V4(ip) = dev.addr.ip() else { continue };
            if !server.ip_allowed(dev.addr.ip()) || !(ip.is_private() || ip.is_link_local()) || dev.addr.port() != 8009 {
                continue;
            }
            if running.len() >= 64 && !running.contains_key(&dev.id) { continue; }
            if let Some((old, h)) = running.get(&dev.id) {
                if *old == dev && !h.is_finished() {
                    continue;
                }
                h.abort();
            }
            tracing::info!("found Cast device \"{}\" ({}) at {}", dev.name, dev.model, dev.addr);
            let h = tokio::spawn(run_device(server.clone(), dev.clone()));
            running.insert(dev.id.clone(), (dev, h));
        }
    });
}

async fn run_device(server: Arc<Server>, dev: Device) {
    let mut backoff = 2;
    let cast = mac_for(&dev.id);
    loop {
        let id = cast.clone();
        let Some(slot) = server.call(move |c| c.cast_slot(&id)).await else {
            tokio::time::sleep(Duration::from_secs(3)).await;
            backoff = 2;
            continue;
        };
        match session(&server, &dev, slot).await {
            Ok(()) => backoff = 2,
            Err(e) => tracing::debug!("cast {}: {e}", dev.name),
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
    }
}

// ------------------------------------------------------------ the bridge

#[derive(Clone, Debug)]
struct Load {
    seq: u32,
    url: String,
    content_type: String,
}

struct Bridge {
    mac: String,
    conn_id: u64,
    epoch: Instant,
    base: String,
    out: mpsc::Sender<Vec<u8>>,
    req: u64,
    session: Option<String>,
    transport: Option<String>,
    app_id: &'static str,
    web_only: bool,
    native: bool,
    challenge: Option<String>,
    launch_request: Option<u64>,
    start_deadline: Option<Instant>,
    media_session: Option<i64>,
    state: String,
    current_time: f64,
    status_at: Instant,
    loaded: Option<Load>,
    started: bool,
    next: Option<Load>,
    pending: Option<Load>,
}

impl Bridge {
    fn new(mac: String, conn_id: u64, base: String, out: mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            mac,
            conn_id,
            epoch: Instant::now(),
            base,
            out,
            req: 0,
            session: None,
            transport: None,
            app_id: APP_ID,
            web_only: false,
            native: false,
            challenge: None,
            launch_request: None,
            start_deadline: None,
            media_session: None,
            state: "IDLE".into(),
            current_time: 0.0,
            status_at: Instant::now(),
            loaded: None,
            started: false,
            next: None,
            pending: None,
        }
    }

    fn launch(&mut self) {
        let types: &[&str] = if self.web_only || self.app_id == DEFAULT_APP_ID { &["WEB"] } else { &["ANDROID_TV", "WEB"] };
        self.send("receiver-0", NS_RECV, json!({"type":"LAUNCH", "appId":self.app_id, "supportedAppTypes":types}));
        self.launch_request = Some(self.req);
        self.start_deadline = Some(Instant::now() + START_TIMEOUT);
    }

    fn cancel_start(&mut self) {
        self.challenge = None;
        self.pending = None;
        self.launch_request = None;
        self.start_deadline = None;
    }

    fn reset_receiver(&mut self) {
        self.cancel_start();
        self.transport = None;
        self.session = None;
        self.media_session = None;
        self.app_id = APP_ID;
        self.web_only = false;
        self.native = false;
    }

    // Retry a failed native handshake on the web receiver before falling
    // back to Google's default. Never retry once playback has started.
    fn retry_receiver(&mut self) -> bool {
        if self.start_deadline.take().is_none() {
            return false;
        }
        let launching = self.launch_request.take().is_some();
        self.transport = None;
        self.session = None;
        self.media_session = None;
        if self.app_id == DEFAULT_APP_ID {
            self.pending = None;
            return false;
        }
        let Some(load) = self.pending.take().or_else(|| self.loaded.take()) else { return false };
        if (self.native || launching) && !self.web_only {
            tracing::info!("Cast {}: native handover unavailable, requesting Trill Web", self.mac);
            self.web_only = true;
        } else {
            tracing::info!("Cast {}: Trill receiver unavailable, trying Google's default", self.mac);
            self.app_id = DEFAULT_APP_ID;
        }
        self.native = false;
        self.challenge = None;
        self.pending = Some(load);
        self.launch();
        true
    }

    fn send(&mut self, dest: &str, ns: &str, mut payload: Value) {
        if payload.get("requestId").is_none() && !matches!(ns, NS_CONN | NS_HEART) {
            self.req += 1;
            payload["requestId"] = json!(self.req);
        }
        let _ = self.out.try_send(encode(dest, ns, &payload));
    }

    fn jiffies(&self) -> u32 {
        self.epoch.elapsed().as_millis() as u32
    }

    fn elapsed_ms(&self) -> u32 {
        let mut t = self.current_time;
        if self.state == "PLAYING" {
            t += self.status_at.elapsed().as_secs_f64();
        }
        (t * 1000.0) as u32
    }

    fn stat(&self, server: &Server, ev: &[u8; 4], server_ts: u32) {
        let s = Stat {
            event: *ev,
            jiffies: self.jiffies(),
            elapsed_ms: self.elapsed_ms(),
            elapsed_seconds: self.elapsed_ms() / 1000,
            server_timestamp: server_ts,
            output_buffer_size: 1,
            output_buffer_fullness: if self.state == "PLAYING" { 1 } else { 0 },
            ..Default::default()
        };
        server.core(CoreMsg::Slim { mac: self.mac.clone(), conn_id: self.conn_id, msg: ClientMsg::Stat(s), at: Instant::now() });
    }

    fn media(&mut self, payload: Value) {
        if let Some(t) = self.transport.clone() {
            self.send(&t, NS_MEDIA, payload);
        }
    }

    async fn load(&mut self, server: &Arc<Server>, l: Load) {
        if l.url.contains("&input=") {
            self.web_only = true;
            if self.native {
                self.transport = None;
                self.native = false;
            }
        }
        let Some(t) = self.transport.clone() else {
            self.pending = Some(l);
            if self.launch_request.is_none() {
                self.launch();
            }
            return;
        };
        if self.native {
            self.pending = Some(l);
            tracing::debug!("Cast {}: requesting native player identity", self.mac);
            self.challenge = Some(crate::security::random_hex(16));
            self.start_deadline = Some(Instant::now() + START_TIMEOUT);
            self.identify(server);
            return;
        }
        let (mac, seq) = (self.mac.clone(), l.seq);
        let meta = server.call(move |c| c.cast_metadata(&mac, seq)).await;
        let live = meta.get("live").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut images = vec![];
        if let Some(a) = meta.get("art").and_then(|v| v.as_str()) {
            // Library art is served by us; internet art (podcasts, BBC) is fetched directly.
            let url = if a.starts_with("http://") || a.starts_with("https://") { a.to_string() } else { format!("{}{a}", self.base) };
            images.push(json!({"url": url}));
        }
        let payload = json!({
            "type": "LOAD", "sessionId": self.session, "autoplay": true, "currentTime": 0,
            "media": {
                "contentId": l.url, "contentType": l.content_type, "streamType": if live { "LIVE" } else { "BUFFERED" },
                "metadata": {"metadataType": 3, "title": meta.get("title"), "artist": meta.get("artist"), "albumName": meta.get("album"), "images": images},
            },
        });
        self.send(&t, NS_MEDIA, payload);
        self.start_deadline = Some(Instant::now() + START_TIMEOUT);
        self.loaded = Some(l);
        self.started = false;
        self.current_time = 0.0;
        self.status_at = Instant::now();
        self.state = "BUFFERING".into();
    }

    async fn on_slim(&mut self, server: &Arc<Server>, frame: &[u8]) {
        if frame.len() < 6 {
            return;
        }
        let op = &frame[2..6];
        let p = &frame[6..];
        match op {
            b"strm" if p.len() >= 24 => {
                let cmd = p[0];
                let fmt = p[2];
                let param = u32::from_be_bytes([p[14], p[15], p[16], p[17]]);
                match cmd {
                    b's' => {
                        let req = String::from_utf8_lossy(&p[24..]).to_string();
                        let Some(path) = req.split_whitespace().nth(1) else { return };
                        let seq: u32 = path.split("seq=").nth(1).and_then(|s| s.split('&').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
                        let (ct, extra) = match fmt {
                            b'f' => ("audio/flac", ""),
                            b'm' => ("audio/mpeg", ""),
                            b'o' | b'u' => ("audio/ogg", ""),
                            b'a' => ("audio/aac", ""),
                            _ => ("audio/wav", "&wav=1"),
                        };
                        let l = Load { seq, url: format!("{}{path}{extra}", self.base), content_type: ct.into() };
                        // While a track plays, the next one waits for it to finish.
                        if self.loaded.is_some() && self.started && self.state != "IDLE" {
                            self.next = Some(l);
                        } else {
                            self.load(server, l).await;
                        }
                    }
                    b'q' => {
                        self.next = None;
                        self.cancel_start();
                        if let Some(ms) = self.media_session {
                            self.media(json!({"type": "STOP", "mediaSessionId": ms}));
                        }
                        self.loaded = None;
                        self.state = "IDLE".into();
                        self.stat(server, b"STMf", 0);
                    }
                    b'p' if param == 0 => {
                        if let Some(ms) = self.media_session {
                            self.media(json!({"type": "PAUSE", "mediaSessionId": ms}));
                        }
                    }
                    b'u' => {
                        if let Some(ms) = self.media_session {
                            self.media(json!({"type": "PLAY", "mediaSessionId": ms}));
                        }
                    }
                    b't' => self.stat(server, b"STMt", param),
                    _ => {} // sync fine-tuning ('a', timed 'p') doesn't apply
                }
            }
            b"audg" if p.len() >= 18 && self.transport.is_some() => {
                let old = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
                let level = (old as f64 * 100.0 / 128.0).round().clamp(0.0, 100.0) / 100.0;
                self.send("receiver-0", NS_RECV, json!({"type": "SET_VOLUME", "volume": {"level": level}}));
            }
            b"aude" if p.len() >= 1 => {
                if p[0] == 0 {
                    self.cancel_start();
                    // switched off: close the app on the device
                    if let Some(sid) = self.session.clone() {
                        self.send("receiver-0", NS_RECV, json!({"type": "STOP", "sessionId": sid}));
                    }
                    self.reset_receiver();
                    self.loaded = None;
                    self.next = None;
                }
            }
            _ => {}
        }
    }

    fn identify(&mut self, server: &Server) {
        if let (Some(nonce), Some(t)) = (&self.challenge, self.transport.clone()) {
            self.send(&t, NS_TRILL, json!({"type":"IDENTIFY","nonce":nonce,"server":server.uuid}));
        }
    }

    async fn on_cast(&mut self, server: &Arc<Server>, m: Msg) {
        let ty = m.payload.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match (m.ns.as_str(), ty) {
            (NS_HEART, "PING") => {
                let _ = self.out.try_send(encode(&m.source, NS_HEART, &json!({"type": "PONG"})));
            }
            (NS_CONN, "CLOSE") => {
                if Some(&m.source) == self.transport.as_ref() {
                    self.reset_receiver();
                }
            }
            (NS_TRILL, "PLAYER") if self.native && self.transport.as_ref() == Some(&m.source) => {
                let (Some(nonce), Some(load), Some(id)) = (&self.challenge, &self.pending, m.payload["player"].as_str()) else { return };
                if m.payload["nonce"] != *nonce {return}
                let (cast, conn, seq, native) = (self.mac.clone(), self.conn_id, load.seq, id.to_owned());
                match server.call(move |c| c.handoff_cast(&cast,conn,seq,&native)).await {
                    Ok(true) => self.cancel_start(),
                    Ok(false) => tracing::debug!("Cast {}: waiting for matching SlimProto session", self.mac),
                    Err(reason) => {
                        tracing::warn!("Cast Connect refused: {reason}");
                        self.cancel_start();
                        let cast = self.mac.clone();
                        server.call(move |c| c.stop_cast_attempt(&cast, conn, seq)).await;
                    }
                }
            }
            (NS_RECV, "LAUNCH_ERROR" | "INVALID_REQUEST") => {
                if self.launch_request.is_some()
                    && m.payload["requestId"].as_u64().is_none_or(|id| Some(id) == self.launch_request)
                    && !self.retry_receiver()
                {
                    self.stat(server, b"STMn", 0);
                }
            }
            (NS_RECV, "RECEIVER_STATUS") => {
                let app = m.payload["status"]["applications"].as_array()
                    .and_then(|apps| apps.iter().find(|app| {
                        // Cast Connect assigns the Android app its own receiver ID.
                        // The launch ID survives in universalAppId.
                        app["transportId"].is_string() && (app["appId"] == self.app_id
                            || self.app_id == APP_ID && app["appType"] == "ANDROID_TV"
                                && app["universalAppId"] == APP_ID)
                    }));
                match app {
                    Some(app) => {
                        let native = app["appType"] == "ANDROID_TV" || app["namespaces"].as_array()
                            .is_some_and(|ns|ns.iter().any(|item| item["name"] == NS_TRILL));
                        if self.web_only && native { return; }
                        if native && self.challenge.is_some() && app["transportId"].as_str() == self.transport.as_deref() {
                            return;
                        }
                        self.native = native;
                        let tid = app["transportId"].as_str().map(|s| s.to_string());
                        if tid != self.transport {
                            self.session = app["sessionId"].as_str().map(|s| s.to_string());
                            self.transport = tid.clone();
                            if let Some(t) = tid {
                                let _ = self.out.try_send(encode(&t, NS_CONN, &json!({"type": "CONNECT"})));
                            }
                        }
                        self.launch_request = None;
                        if let Some(l) = self.pending.take() {
                            self.load(server, l).await;
                        }
                    }
                    None => {
                        if self.transport.is_some() {
                            // Someone else took over the device, or it was stopped.
                            self.reset_receiver();
                            if self.loaded.take().is_some() {
                                self.state = "IDLE".into();
                                self.stat(server, b"STMu", 0);
                            }
                        }
                    }
                }
            }
            (NS_MEDIA, _) if self.native || self.transport.as_ref() != Some(&m.source) => {}
            (NS_MEDIA, "MEDIA_STATUS") => {
                let Some(st) = m.payload["status"].as_array().and_then(|a| a.first()).cloned() else { return };
                if let Some(ms) = st["mediaSessionId"].as_i64() {
                    self.media_session = Some(ms);
                }
                if let Some(t) = st["currentTime"].as_f64() {
                    self.current_time = t;
                    self.status_at = Instant::now();
                }
                let state = st["playerState"].as_str().unwrap_or("").to_string();
                let prev = std::mem::replace(&mut self.state, state.clone());
                match state.as_str() {
                    "PLAYING" if self.loaded.is_some() && !self.started => {
                        self.start_deadline = None;
                        self.started = true;
                        self.stat(server, b"STMs", 0);
                        // Ask the core for the next track now, so it is ready to load.
                        self.stat(server, b"STMd", 0);
                    }
                    "PAUSED" if prev == "PLAYING" => self.stat(server, b"STMp", 0),
                    "PLAYING" if prev == "PAUSED" => self.stat(server, b"STMr", 0),
                    "IDLE" if self.loaded.is_some() => {
                        let reason = st["idleReason"].as_str().unwrap_or("");
                        match reason {
                            "FINISHED" => {
                                self.loaded = None;
                                match self.next.take() {
                                    Some(n) => self.load(server, n).await,
                                    None => self.stat(server, b"STMu", 0),
                                }
                            }
                            "ERROR" if self.retry_receiver() => {}
                            "ERROR" => {
                                self.loaded = None;
                                self.stat(server, b"STMn", 0);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            (NS_MEDIA, "LOAD_FAILED") | (NS_MEDIA, "INVALID_REQUEST") => {
                if self.retry_receiver() { return; }
                tracing::warn!("cast: device couldn't play the stream ({ty})");
                self.loaded = None;
                self.stat(server, b"STMn", 0);
            }
            _ => {}
        }
    }
}

async fn session(server: &Arc<Server>, dev: &Device, mac: String) -> Result<(), String> {
    let tcp = tokio::time::timeout(Duration::from_secs(8), tokio::net::TcpStream::connect(dev.addr)).await.map_err(|_| "connect timeout")?.map_err(|e| e.to_string())?;
    let local_ip = tcp.local_addr().map_err(|e| e.to_string())?.ip();
    let name = rustls::pki_types::ServerName::IpAddress(dev.addr.ip().into());
    let tls = tokio::time::timeout(Duration::from_secs(10), tokio_rustls::TlsConnector::from(tls_config()).connect(name, tcp))
        .await.map_err(|_| "TLS timeout")?.map_err(|e| e.to_string())?;
    let (mut rd, mut wr) = tokio::io::split(tls);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let writer = tokio::spawn(async move {
        while let Some(b) = out_rx.recv().await {
            if wr.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let (in_tx, mut in_rx) = mpsc::channel::<Msg>(16);
    let reader = tokio::spawn(async move {
        let mut len = [0u8; 4];
        loop {
            if rd.read_exact(&mut len).await.is_err() {
                break;
            }
            let n = u32::from_be_bytes(len) as usize;
            if n > 1 << 20 {
                break;
            }
            let mut buf = vec![0u8; n];
            if rd.read_exact(&mut buf).await.is_err() {
                break;
            }
            if let Some(m) = decode(&buf) {
                if in_tx.send(m).await.is_err() {
                    break;
                }
            }
        }
    });

    let cast = mac_for(&dev.id);
    let conn_id = CONN_IDS.fetch_add(1, Ordering::Relaxed);
    let (slim_tx, mut slim_rx) = mpsc::channel::<Bytes>(256);
    let mut b = Bridge::new(mac.clone(), conn_id, format!("http://{}:{}", local_ip, server.cfg.network.http_port), out_tx);
    let _ = b.out.try_send(encode("receiver-0", NS_CONN, &json!({"type": "CONNECT", "origin": {}})));
    b.send("receiver-0", NS_RECV, json!({"type": "GET_STATUS"}));

    // Present the device to the core as a player.
    let helo = Helo {
        device_id: 12,
        revision: 0,
        mac: mac.clone(),
        uuid: None,
        bytes_received: 0,
        reconnect: false,
        caps: ["flc", "mp3", "ogg", "ops", "pcm"].iter().map(|s| s.to_string()).collect(),
        caps_kv: vec![
            ("Model".into(), "chromecast".into()),
            ("ModelName".into(), dev.model.clone()),
            ("MaxSampleRate".into(), "48000".into()),
        ],
    };
    if !server.admit_player(&cast, "chromecast", dev.addr.ip()) {
        reader.abort();
        writer.abort();
        return Err("not approved".into());
    }
    let ip = dev.addr.ip();
    let linked = mac != cast;
    if !server.call(move |c| {
        if c.cast_slot(&cast).as_deref() != Some(&helo.mac) {return false;}
        c.on_connect(helo,conn_id,slim_tx,ip);
        true
    }).await {
        reader.abort();
        writer.abort();
        return Ok(());
    }
    if !linked {
        server.core(CoreMsg::Slim { mac: mac.clone(), conn_id, msg: ClientMsg::Setd { id: 0, data: dev.name.as_bytes().to_vec() }, at: Instant::now() });
    }
    tracing::info!("Cast device \"{}\" connected as player {mac}", dev.name);

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    let mut identify = tokio::time::interval(Duration::from_secs(1));
    identify.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_heard = Instant::now();
    let result = loop {
        tokio::select! {
            m = in_rx.recv() => {
                let Some(m) = m else { break Err("connection closed".to_string()) };
                last_heard = Instant::now();
                b.on_cast(server, m).await;
            }
            f = slim_rx.recv() => {
                let Some(f) = f else { break Ok(()) };
                b.on_slim(server, &f).await;
            }
            _ = identify.tick(), if b.challenge.is_some() => b.identify(server),
            _ = heartbeat.tick() => {
                if b.start_deadline.is_some_and(|deadline| Instant::now() >= deadline) && !b.retry_receiver() {
                    b.loaded = None;
                    b.stat(server, b"STMn", 0);
                }
                if last_heard.elapsed() > Duration::from_secs(20) {
                    break Err("device stopped responding".into());
                }
                let _ = b.out.try_send(encode("receiver-0", NS_HEART, &json!({"type": "PING"})));
                if b.state == "PLAYING" || b.state == "BUFFERING" {
                    b.media(json!({"type": "GET_STATUS"}));
                }
            }
        }
    };
    let reason = result.as_ref().err().cloned().unwrap_or_else(|| "Cast bridge closed".into());
    server.core(CoreMsg::Disconnect { mac, conn_id, reason });
    reader.abort();
    writer.abort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receiver_launch_and_ordered_fallback() {
        let (out, mut rx) = mpsc::channel(8);
        let mut b = Bridge::new("test".into(), 1, String::new(), out);
        b.pending = Some(Load { seq: 7, url: "http://trill/stream".into(), content_type: "audio/flac".into() });
        b.launch();
        let msg = decode(&rx.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(msg.payload["appId"], "3D4475C9");
        assert_eq!(msg.payload["supportedAppTypes"], json!(["ANDROID_TV","WEB"]));
        assert!(b.retry_receiver());
        assert_eq!(b.pending.as_ref().unwrap().seq, 7);
        let msg = decode(&rx.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(msg.payload["appId"], APP_ID);
        assert_eq!(msg.payload["supportedAppTypes"], json!(["WEB"]));
        assert!(b.retry_receiver());
        let msg = decode(&rx.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(msg.payload["appId"], "CC1AD845");
        assert!(!b.retry_receiver());
        assert!(b.pending.is_none());
        b.launch();
        b.cancel_start();
        assert!(!b.retry_receiver());
    }

    #[tokio::test]
    async fn receiver_status_routes_only_the_selected_transport() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-cast-{}", crate::security::random_hex(8)));
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), core));
        let (out, mut rx) = mpsc::channel(16);
        let mut b = Bridge::new("test".into(), 1, String::new(), out);
        let status = |app, transport| Msg {
            ns: NS_RECV.into(), source: "receiver-0".into(),
            payload: json!({"type":"RECEIVER_STATUS","status":{"applications":[
                {"appId": app, "transportId": transport, "sessionId":"session"}
            ]}}),
        };
        let load = Load { seq: 1, url: "http://trill/stream".into(), content_type: "audio/flac".into() };
        b.load(&server, load).await;
        b.on_cast(&server, status(DEFAULT_APP_ID, "other")).await;
        assert!(b.pending.is_some());
        b.on_cast(&server, status(APP_ID, "custom")).await;
        assert_eq!(b.transport.as_deref(), Some("custom"));
        let failed = || Msg { ns: NS_MEDIA.into(), source: "custom".into(), payload: json!({"type":"LOAD_FAILED"}) };
        b.on_cast(&server, failed()).await;
        b.on_cast(&server, status(DEFAULT_APP_ID, "fallback")).await;
        b.on_cast(&server, failed()).await;
        assert_eq!(b.transport.as_deref(), Some("fallback"));
        assert_eq!(b.loaded.as_ref().unwrap().seq, 1);
        for expected in ["LAUNCH", "CONNECT", "LOAD", "LAUNCH", "CONNECT", "LOAD"] {
            let msg = decode(&rx.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(msg.payload["type"], expected);
        }
        assert!(rx.try_recv().is_err());
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }

    #[tokio::test]
    async fn native_receiver_identifies_before_web_fallback() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-identify-{}", crate::security::random_hex(8)));
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), core));
        let (out, mut rx) = mpsc::channel(16);
        let mut b = Bridge::new("test".into(), 1, String::new(), out);
        b.load(&server, Load { seq: 1, url: "http://trill/stream".into(), content_type: "audio/flac".into() }).await;
        let status = || Msg {
            ns: NS_RECV.into(), source: "receiver-0".into(),
            payload: json!({"type":"RECEIVER_STATUS","status":{"applications":[
                {"appId":"BB399F0E", "universalAppId":APP_ID, "appType":"ANDROID_TV", "transportId":"tv", "sessionId":"session"}
            ]}}),
        };
        b.on_cast(&server, status()).await;
        b.on_cast(&server, status()).await;
        for expected in ["LAUNCH", "CONNECT", "IDENTIFY"] {
            let msg = decode(&rx.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(msg.payload["type"], expected);
            if expected == "IDENTIFY" {
                assert_eq!(msg.ns, NS_TRILL);
                assert_eq!(msg.payload["server"], server.uuid);
                assert_eq!(msg.payload["nonce"].as_str(), b.challenge.as_deref());
            }
        }
        assert!(rx.try_recv().is_err());
        assert!(b.retry_receiver());
        let fallback = decode(&rx.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(fallback.payload["supportedAppTypes"], json!(["WEB"]));
        assert_eq!(fallback.payload["appId"], APP_ID);
        assert!(b.challenge.is_none());
        b.reset_receiver();
        b.launch();
        let retry = decode(&rx.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(retry.payload["supportedAppTypes"], json!(["ANDROID_TV","WEB"]));
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }

    #[test]
    fn protobuf_roundtrip() {
        let framed = encode("receiver-0", NS_RECV, &json!({"type": "GET_STATUS", "requestId": 1}));
        let n = u32::from_be_bytes(framed[0..4].try_into().unwrap()) as usize;
        assert_eq!(n, framed.len() - 4);
        let m = decode(&framed[4..]).unwrap();
        assert_eq!(m.source, SENDER);
        assert_eq!(m.ns, NS_RECV);
        assert_eq!(m.payload["type"], "GET_STATUS");
        assert!(mac_for("abc").starts_with("02:ca:"));
    }
}
