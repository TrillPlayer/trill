//! The main server's side of the link to the streamer: connects (and keeps
//! reconnecting) to its socket, turns its messages into the core's player
//! events, and carries what the core sends players back to it.

use super::{FromStreamer, ToStreamer, instant_at};
use crate::core::{Adoption, CoreMsg};
use crate::server::Server;
use bytes::Bytes;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

enum Out {
    Msg(ToStreamer),
    Flush(oneshot::Sender<()>),
}

#[derive(Default)]
struct Status {
    connected_since: Option<Instant>,
    pid: Option<u32>,
    build: Option<String>,
    protocol: Option<u32>,
    error: Option<String>,
    players: usize,
    streams: usize,
    links: u32,
}

#[derive(Default)]
struct Link {
    out: Mutex<Option<mpsc::UnboundedSender<Out>>>,
    status: Mutex<Status>,
    /// Streamer connection number → player.
    conns: Mutex<HashMap<u64, String>>,
    /// The last note sent per player, so only changes go.
    notes: Mutex<HashMap<String, String>>,
}

static LINK: OnceLock<Link> = OnceLock::new();

/// Start linking to the streamer (when `[streamer] enabled`).
pub fn start(server: Arc<Server>) {
    if LINK.set(Link::default()).is_ok() {
        tokio::spawn(run(server));
    }
}

/// Connected to a streamer now?
pub fn up() -> bool {
    LINK.get().is_some_and(|l| l.out.lock().is_some())
}

fn send(msg: ToStreamer) -> bool {
    LINK.get().and_then(|l| l.out.lock().as_ref().map(|tx| tx.send(Out::Msg(msg)).is_ok())).unwrap_or(false)
}

/// Tell the streamer about a stream before the player asks for it.
pub fn register(player: &str, seq: u32, plan: &crate::stream::Plan, native: Option<String>) {
    send(ToStreamer::Register { player: player.into(), seq, plan: plan.clone(), native });
}

/// The core's note on a player (see `core::adopt`); sent only when changed.
pub fn meta(player: &str, note: String) {
    let Some(link) = LINK.get() else { return };
    let mut notes = link.notes.lock();
    if notes.get(player) == Some(&note) {
        return;
    }
    if send(ToStreamer::Meta { player: player.into(), meta: note.clone() }) {
        notes.insert(player.into(), note);
    }
}

/// Wait until everything sent so far has gone to the streamer (before exit).
pub async fn flush() {
    let Some(tx) = LINK.get().and_then(|l| l.out.lock().clone()) else { return };
    let (done, wait) = oneshot::channel();
    if tx.send(Out::Flush(done)).is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(2), wait).await;
    }
}

/// For the status page and health checks.
pub fn status_json() -> Value {
    let Some(link) = LINK.get() else { return json!({"enabled": false}) };
    let s = link.status.lock();
    let mismatch = s.protocol.is_some_and(|p| p != super::PROTOCOL);
    json!({
        "enabled": true,
        "connected": s.connected_since.is_some(),
        "connected_secs": s.connected_since.map(|t| t.elapsed().as_secs()),
        "pid": s.pid,
        "build": s.build,
        "protocol": s.protocol,
        "server_protocol": super::PROTOCOL,
        "needs_restart": mismatch,
        "error": s.error,
        "players": s.players,
        "streams": s.streams,
        "reconnects": s.links.saturating_sub(1),
    })
}

async fn run(server: Arc<Server>) {
    let path = server.cfg.streamer_socket();
    let link = LINK.get().unwrap();
    let mut backoff = Duration::from_millis(100);
    let mut complained = false;
    loop {
        match tokio::net::UnixStream::connect(&path).await {
            Ok(sock) => {
                backoff = Duration::from_millis(100);
                complained = false;
                let result = session(&server, sock).await;
                *link.out.lock() = None;
                link.status.lock().connected_since = None;
                match result {
                    Err(e) => {
                        tracing::warn!("streamer link lost: {e}");
                        link.status.lock().error = Some(e.to_string());
                    }
                    Ok(()) => tracing::warn!("streamer link closed"),
                }
                // A streamer of another protocol stays until it's restarted.
                if link.status.lock().protocol.is_some_and(|p| p != super::PROTOCOL) {
                    backoff = Duration::from_secs(30);
                }
            }
            Err(e) => {
                if !complained {
                    tracing::warn!("can't reach the streamer at {} ({e}); players can't connect until it runs", path.display());
                    complained = true;
                }
                link.status.lock().error = Some(format!("not running ({e})"));
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

/// Forward what the core sends one player to the streamer.
fn forwarder(conn: u64) -> mpsc::Sender<Bytes> {
    let (tx, mut rx) = mpsc::channel::<Bytes>(256);
    tokio::spawn(async move {
        while let Some(data) = rx.recv().await {
            send(ToStreamer::Send { conn, data: data.to_vec() });
        }
    });
    tx
}

/// May this player use the server? The same check as a direct connection.
fn admitted(server: &Server, conn: u64, helo: &crate::slimproto::Helo, ip: std::net::IpAddr) -> bool {
    let model = helo.cap("Model").unwrap_or("squeezebox");
    if server.ip_allowed(ip) && server.admit_player(&helo.mac, model, ip) {
        return true;
    }
    send(ToStreamer::Close { conn });
    false
}

async fn session(server: &Arc<Server>, sock: tokio::net::UnixStream) -> std::io::Result<()> {
    let link = LINK.get().unwrap();
    let (mut rd, mut wr) = sock.into_split();
    super::write_msg(&mut wr, &ToStreamer::Hello { protocol: super::PROTOCOL, build: super::build() }).await?;
    let hello: FromStreamer = tokio::time::timeout(Duration::from_secs(10), super::read_msg(&mut rd)).await
        .map_err(|_| std::io::Error::other("no hello from the streamer"))??;
    let FromStreamer::Hello { protocol, build, epoch, pid, players } = hello else {
        return Err(std::io::Error::other("the streamer didn't say hello"));
    };
    let restarted = {
        let mut s = link.status.lock();
        s.protocol = Some(protocol);
        s.build = Some(build.clone());
        s.pid.replace(pid).is_some_and(|old| old != pid)
    };
    if protocol != super::PROTOCOL {
        tracing::error!("the streamer (pid {pid}, {build}) speaks protocol {protocol}, this server {}: the streamer needs a restart", super::PROTOCOL);
        return Err(std::io::Error::other(format!("streamer protocol {protocol} differs from {}; restart trill-streamer", super::PROTOCOL)));
    }
    server.set_epoch(instant_at(epoch));
    let (tx, mut out) = mpsc::unbounded_channel::<Out>();
    let writer = tokio::spawn(async move {
        while let Some(item) = out.recv().await {
            match item {
                Out::Msg(msg) => {
                    if super::write_msg(&mut wr, &msg).await.is_err() {
                        break;
                    }
                }
                Out::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    *link.out.lock() = Some(tx);
    link.notes.lock().clear();
    {
        let mut s = link.status.lock();
        s.connected_since = Some(Instant::now());
        s.error = None;
        s.links += 1;
        s.players = players.len();
    }
    tracing::info!("linked to the streamer (pid {pid}, {build}); it has {} player(s)", players.len());

    if restarted {
        tracing::warn!("the streamer restarted (now pid {pid}): its players reconnect, and carry on where they were");
        link.conns.lock().clear();
        server.core(CoreMsg::Call(Box::new(|c| c.streamer_restarted())));
    }
    // Players this process knew through an earlier link that the streamer
    // no longer has: they left while the link was down.
    let announced: std::collections::HashSet<u64> = players.iter().map(|a| a.conn).collect();
    let gone: Vec<(u64, String)> = link.conns.lock().iter().filter(|(c, _)| !announced.contains(c)).map(|(c, m)| (*c, m.clone())).collect();
    for (conn, mac) in gone {
        link.conns.lock().remove(&conn);
        server.core(CoreMsg::Disconnect { mac, conn_id: conn, reason: "Left while the streamer link was down".into() });
    }
    let mut adopted = vec![];
    for a in players {
        let helo = crate::slimproto::parse_helo(&a.helo);
        if !admitted(server, a.conn, &helo, a.ip) {
            continue;
        }
        let missed = a.missed.iter().map(|f| (crate::slimproto::parse_client(&op4(&f.op), &f.payload), instant_at(f.at))).collect();
        link.conns.lock().insert(a.conn, helo.mac.clone());
        adopted.push((helo, a.conn, forwarder(a.conn), a.ip, Adoption { meta: a.meta, plans: a.plans, missed }));
    }
    // Group leaders first, so their members find the group as it was.
    adopted.sort_by_key(|(helo, ..)| server.state.lock().players.get(&helo.mac).is_some_and(|p| p.sync_master.is_some()));
    server.core(CoreMsg::Call(Box::new(move |c| {
        for (helo, conn, tx, ip, adopt) in adopted {
            c.on_streamer_connect(helo, conn, tx, ip, Some(adopt));
        }
    })));

    let result = loop {
        let msg: FromStreamer = match super::read_msg(&mut rd).await {
            Ok(m) => m,
            Err(e) => break Err(e),
        };
        match msg {
            FromStreamer::Connect { conn, ip, helo } => {
                let helo = crate::slimproto::parse_helo(&helo);
                if !admitted(server, conn, &helo, ip) {
                    continue;
                }
                tracing::info!("player {} connected through the streamer from {ip} ({})", helo.mac, if helo.reconnect { "reconnecting" } else { "fresh start" });
                link.conns.lock().insert(conn, helo.mac.clone());
                let tx = forwarder(conn);
                server.core(CoreMsg::Call(Box::new(move |c| c.on_streamer_connect(helo, conn, tx, ip, None))));
            }
            FromStreamer::Frame { conn, frame } => {
                let Some(mac) = link.conns.lock().get(&conn).cloned() else { continue };
                let msg = crate::slimproto::parse_client(&op4(&frame.op), &frame.payload);
                server.core(CoreMsg::Slim { mac, conn_id: conn, msg, at: instant_at(frame.at) });
            }
            FromStreamer::Disconnect { conn, reason } => {
                if let Some(mac) = link.conns.lock().remove(&conn) {
                    server.core(CoreMsg::Disconnect { mac, conn_id: conn, reason });
                }
            }
            FromStreamer::Stats { players, streams } => {
                let mut s = link.status.lock();
                s.players = players;
                s.streams = streams;
            }
            FromStreamer::Hello { .. } => {}
        }
    };
    writer.abort();
    result
}

fn op4(op: &str) -> [u8; 4] {
    let mut out = *b"    ";
    for (o, b) in out.iter_mut().zip(op.bytes()) {
        *o = b;
    }
    out
}
