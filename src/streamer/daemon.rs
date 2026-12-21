//! The streamer process itself (`trill --streamer`). Deliberately small: it
//! knows nothing about libraries, queues or people, only connections,
//! registered streams and the link to the main server.

use super::{Announce, Frame, FromStreamer, ToStreamer, mono_ns};
use crate::config::Config;
use crate::stream::Plan;
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::{Notify, mpsc};

/// Streams remembered per player (the playing one, the next, a few spare).
const PLANS_KEPT: usize = 8;
/// How often a player hears from the streamer while the server is away.
/// Squeezelite gives up on a server it hasn't heard from in about 35 s.
const HEARTBEAT: Duration = Duration::from_secs(5);

struct Player {
    mac: String,
    ip: IpAddr,
    helo: Vec<u8>,
    tx: mpsc::Sender<Bytes>,
    close: Arc<Notify>,
    /// Reports kept while no main server was connected.
    missed: Vec<Frame>,
}

struct Registered {
    seq: u32,
    plan: Plan,
    native: Option<String>,
}

#[derive(Default)]
struct State {
    players: HashMap<u64, Player>,
    meta: HashMap<String, String>,
    plans: HashMap<String, VecDeque<Registered>>,
    /// The connected main server: (link number, its outbox).
    main: Option<(u64, mpsc::UnboundedSender<FromStreamer>)>,
}

impl State {
    fn to_main(&self, msg: FromStreamer) -> bool {
        self.main.as_ref().is_some_and(|(_, tx)| tx.send(msg).is_ok())
    }
}

pub struct Streamer {
    cfg: Config,
    state: Mutex<State>,
    epoch: u64,
    links: AtomicU64,
    streams: AtomicUsize,
}

impl Streamer {
    fn server_ms(&self) -> u32 {
        ((mono_ns().saturating_sub(self.epoch)) / 1_000_000) as u32
    }
}

/// Run the streamer; never returns.
pub fn main(cfg: Config, log: &str) -> ! {
    let filter = tracing_subscriber::EnvFilter::try_new(log).unwrap_or_else(|_| "info".into());
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_target(false);
    let path = cfg.streamer_log();
    match crate::logfile::LogFile::open(&path, u64::from(cfg.log.max_size_mb) * 1024 * 1024) {
        Ok(file) => builder.with_ansi(false).with_writer(move || file.clone()).init(),
        Err(e) => {
            eprintln!("can't open the streamer log {}: {e}", path.display());
            builder.init();
        }
    }
    if let Err(e) = crate::media_worker::pin_exe(&cfg.data_dir.join("worker")) {
        tracing::warn!("couldn't keep a copy of the streamer for media workers: {e}");
    }
    if let Err(e) = crate::media_worker::configure_workers(cfg.require_media_sandbox) {
        tracing::error!("{e}");
        std::process::exit(1);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .thread_stack_size(512 * 1024)
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(run(cfg));
    std::process::exit(0)
}

async fn run(cfg: Config) {
    tracing::info!("{} streamer {} starting (protocol {})", crate::PRODUCT_NAME, env!("CARGO_PKG_VERSION"), super::PROTOCOL);
    let s = Arc::new(Streamer { cfg, state: Mutex::default(), epoch: mono_ns(), links: AtomicU64::new(0), streams: AtomicUsize::new(0) });
    let socket = s.cfg.streamer_socket();
    let link = match bind_socket(&socket) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("can't listen on {}: {e}", socket.display());
            std::process::exit(2);
        }
    };
    tracing::info!("waiting for the server on {}", socket.display());
    let http = loop {
        match tokio::net::TcpListener::bind((s.cfg.network.bind, s.cfg.streamer.port)).await {
            Ok(l) => break l,
            Err(e) => {
                tracing::error!("can't listen for audio requests on port {}: {e}", s.cfg.streamer.port);
                std::process::exit(2);
            }
        }
    };
    tracing::info!("audio on http://{}", http.local_addr().map(|a| a.to_string()).unwrap_or_default());
    tokio::spawn(accept_main(s.clone(), link));
    tokio::spawn(serve_audio(s.clone(), http));
    tokio::spawn(heartbeat(s.clone()));
    sd_notify("READY=1");
    tokio::spawn(watchdog());
    tokio::spawn(accept_players(s.clone()));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    tracing::info!("streamer stopping");
    let _ = std::fs::remove_file(&socket);
}

fn bind_socket(path: &std::path::Path) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    // Created private, then bound: nobody else may ever open it.
    let old = unsafe { libc::umask(0o077) };
    let listener = tokio::net::UnixListener::bind(path);
    unsafe { libc::umask(old) };
    let listener = listener?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

// ---------------------------------------------------------------- systemd

fn sd_notify(state: &str) {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let sock = match std::os::unix::net::UnixDatagram::unbound() {
        Ok(s) => s,
        Err(_) => return,
    };
    let bytes = path.as_encoded_bytes();
    let result = if bytes.first() == Some(&b'@') {
        use std::os::linux::net::SocketAddrExt;
        std::os::unix::net::SocketAddr::from_abstract_name(&bytes[1..]).and_then(|a| sock.send_to_addr(state.as_bytes(), &a))
    } else {
        sock.send_to(state.as_bytes(), &path)
    };
    if let Err(e) = result {
        tracing::debug!("sd_notify: {e}");
    }
}

/// Tell systemd the streamer is alive, from the runtime itself, so a stuck
/// streamer is restarted.
async fn watchdog() {
    let Some(usec) = std::env::var("WATCHDOG_USEC").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
    let mut every = tokio::time::interval(Duration::from_micros(usec / 2).max(Duration::from_secs(1)));
    loop {
        every.tick().await;
        sd_notify("WATCHDOG=1");
    }
}

// ---------------------------------------------------------------- players

async fn accept_players(s: Arc<Streamer>) {
    let port = s.cfg.network.slimproto_port;
    let mut waited = 0u32;
    // The main server may still hold the port while the switch to the
    // streamer happens: keep trying.
    let listener = loop {
        match tokio::net::TcpListener::bind((s.cfg.network.bind, port)).await {
            Ok(l) => break l,
            Err(e) => {
                if waited.is_multiple_of(30) {
                    tracing::warn!("waiting for the player port {port}: {e}");
                }
                waited += 1;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    };
    tracing::info!("players connect on {}", listener.local_addr().map(|a| a.to_string()).unwrap_or_default());
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);
    // Distinct from any connection number a main server hands out itself.
    let mut next_conn: u64 = (1 << 48) | (mono_ns() / 1_000_000 % (1 << 32)) << 12;
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("player accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(slot) = SLOTS.try_acquire() else { continue };
        if !s.cfg.network.ip_allowed(peer.ip()) {
            tracing::info!("refused player connection from {peer}: network not allowed");
            continue;
        }
        let _ = sock.set_nodelay(true);
        next_conn += 1;
        let (s, conn) = (s.clone(), next_conn);
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(e) = player_conn(&s, sock, peer, conn).await {
                tracing::debug!("player {peer} ended: {e}");
            }
        });
    }
}

async fn player_conn(s: &Arc<Streamer>, sock: tokio::net::TcpStream, peer: SocketAddr, conn: u64) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let (mut rd, mut wr) = sock.into_split();
    let (tx, mut rx) = mpsc::channel::<Bytes>(256);
    let writer = tokio::spawn(async move {
        while let Some(b) = rx.recv().await {
            if wr.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let close = Arc::new(Notify::new());
    let mut mac: Option<String> = None;
    let result: std::io::Result<()> = async {
        let mut hdr = [0u8; 8];
        loop {
            tokio::select! {
                read = tokio::time::timeout(Duration::from_secs(60), rd.read_exact(&mut hdr)) => {
                    read.map_err(|_| std::io::Error::other("idle timeout"))??;
                }
                _ = close.notified() => return Err(std::io::Error::other("closed by the server")),
            }
            let at = mono_ns();
            let op: [u8; 4] = hdr[0..4].try_into().unwrap();
            let len = u32::from_be_bytes(hdr[4..8].try_into().unwrap()) as usize;
            if len > 1 << 20 {
                return Err(std::io::Error::other("frame too large"));
            }
            if &op == b"HELO" && (mac.is_some() || !(8..=16384).contains(&len)) {
                return Err(std::io::Error::other("invalid player greeting"));
            }
            let mut payload = vec![0u8; len];
            tokio::time::timeout(Duration::from_secs(30), rd.read_exact(&mut payload)).await
                .map_err(|_| std::io::Error::other("payload timeout"))??;
            if &op == b"HELO" {
                let helo = crate::slimproto::parse_helo(&payload);
                tracing::info!("player {} connected from {peer} ({})", helo.mac, if helo.reconnect { "reconnecting" } else { "fresh start" });
                mac = Some(helo.mac.clone());
                let mut st = s.state.lock();
                let told = st.to_main(FromStreamer::Connect { conn, ip: peer.ip(), helo: payload.clone() });
                if !told {
                    tracing::info!("{}: held until the server is back", helo.mac);
                }
                st.players.insert(conn, Player { mac: helo.mac, ip: peer.ip(), helo: payload, tx: tx.clone(), close: close.clone(), missed: vec![] });
                continue;
            }
            if &op == b"BYE!" {
                return Ok(());
            }
            if mac.is_none() {
                continue;
            }
            let op_str = String::from_utf8_lossy(&op).into_owned();
            let frame = Frame { op: op_str, payload, at };
            let mut st = s.state.lock();
            if st.main.is_some() {
                st.to_main(FromStreamer::Frame { conn, frame });
                continue;
            }
            // A native player wants each report acknowledged.
            if &op == b"NSTA" && frame.payload.len() >= 4 {
                let _ = tx.try_send(crate::slimproto::frame(b"nack", &frame.payload[..4]));
            }
            if let Some(p) = st.players.get_mut(&conn) {
                super::keep_missed(&mut p.missed, frame);
            }
        }
    }
    .await;
    let reason = match &result {
        Ok(()) => "Player sent BYE".to_string(),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => "Player closed the connection".to_string(),
        Err(e) => e.to_string(),
    };
    {
        let mut st = s.state.lock();
        if st.players.remove(&conn).is_some() {
            tracing::info!("player {} disconnected: {reason}", mac.as_deref().unwrap_or("?"));
            st.to_main(FromStreamer::Disconnect { conn, reason });
        }
    }
    writer.abort();
    result
}

/// Keep players from giving up on a silent server.
async fn heartbeat(s: Arc<Streamer>) {
    let mut every = tokio::time::interval(HEARTBEAT);
    let mut n = 0u64;
    loop {
        every.tick().await;
        n += 1;
        let st = s.state.lock();
        if st.main.is_none() {
            let t = crate::slimproto::Strm::simple(b't', s.server_ms()).encode();
            for p in st.players.values() {
                let _ = p.tx.try_send(t.clone());
            }
        } else if n.is_multiple_of(6) {
            st.to_main(FromStreamer::Stats { players: st.players.len(), streams: s.streams.load(Ordering::Relaxed) });
        }
    }
}

// ---------------------------------------------------------------- main server

async fn accept_main(s: Arc<Streamer>, listener: tokio::net::UnixListener) {
    loop {
        let sock = match listener.accept().await {
            Ok((sock, _)) => sock,
            Err(e) => {
                tracing::warn!("server link accept: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        // Only this account may drive the streamer.
        match sock.peer_cred() {
            Ok(cred) if cred.uid() == unsafe { libc::geteuid() } => {}
            _ => {
                tracing::warn!("refused a link from another account");
                continue;
            }
        }
        let s = s.clone();
        tokio::spawn(async move {
            if let Err(e) = main_link(&s, sock).await {
                tracing::info!("server link ended: {e}");
            }
        });
    }
}

async fn main_link(s: &Arc<Streamer>, sock: tokio::net::UnixStream) -> std::io::Result<()> {
    let (mut rd, mut wr) = sock.into_split();
    let hello: ToStreamer = tokio::time::timeout(Duration::from_secs(10), super::read_msg(&mut rd)).await
        .map_err(|_| std::io::Error::other("no hello"))??;
    let ToStreamer::Hello { protocol, build } = hello else {
        return Err(std::io::Error::other("expected hello"));
    };
    let id = s.links.fetch_add(1, Ordering::Relaxed) + 1;
    let (tx, mut out) = mpsc::unbounded_channel::<FromStreamer>();
    {
        // Under the lock, so no report slips between the announcement and
        // the switch to passing reports on.
        let mut st = s.state.lock();
        let players: Vec<Announce> = if protocol == super::PROTOCOL {
            let st = &mut *st;
            st.players.iter_mut().map(|(conn, p)| Announce {
                conn: *conn,
                ip: p.ip,
                helo: p.helo.clone(),
                meta: st.meta.get(&p.mac).cloned(),
                plans: st.plans.get(&p.mac).map(|l| l.iter().map(|r| (r.seq, r.plan.clone())).collect()).unwrap_or_default(),
                missed: std::mem::take(&mut p.missed),
            }).collect()
        } else {
            vec![]
        };
        let _ = tx.send(FromStreamer::Hello { protocol: super::PROTOCOL, build: super::build(), epoch: s.epoch, pid: std::process::id(), players });
        if protocol != super::PROTOCOL {
            tracing::warn!("server {build} speaks protocol {protocol}, this streamer {}: restart the streamer", super::PROTOCOL);
        } else {
            if st.main.is_some() {
                tracing::info!("a new server link replaces the old one");
            }
            tracing::info!("server {build} connected (link {id}); {} player(s) handed over", st.players.len());
            st.main = Some((id, tx));
        }
    }
    let writer = tokio::spawn(async move {
        while let Some(msg) = out.recv().await {
            if super::write_msg(&mut wr, &msg).await.is_err() {
                break;
            }
        }
    });
    if protocol != super::PROTOCOL {
        // Let the hello go out, then hang up.
        tokio::time::sleep(Duration::from_millis(200)).await;
        writer.abort();
        return Err(std::io::Error::other("protocol mismatch"));
    }
    let result = loop {
        let msg: ToStreamer = match super::read_msg(&mut rd).await {
            Ok(m) => m,
            Err(e) => break Err(e),
        };
        let mut st = s.state.lock();
        match msg {
            ToStreamer::Send { conn, data } => {
                if let Some(p) = st.players.get(&conn) {
                    let _ = p.tx.try_send(Bytes::from(data));
                }
            }
            ToStreamer::Close { conn } => {
                if let Some(p) = st.players.get(&conn) {
                    p.close.notify_one();
                }
            }
            ToStreamer::Register { player, seq, plan, native } => {
                let list = st.plans.entry(player).or_default();
                list.retain(|r| r.seq != seq);
                list.push_back(Registered { seq, plan, native });
                while list.len() > PLANS_KEPT {
                    list.pop_front();
                }
            }
            ToStreamer::Meta { player, meta } => {
                st.meta.insert(player, meta);
            }
            ToStreamer::Hello { .. } => {}
        }
    };
    let mut st = s.state.lock();
    if st.main.as_ref().is_some_and(|(link, _)| *link == id) {
        st.main = None;
        tracing::info!("the server went away; keeping {} player(s) going", st.players.len());
    }
    writer.abort();
    result
}

// ---------------------------------------------------------------- audio

#[derive(serde::Deserialize)]
struct StreamQ {
    player: String,
    seq: u32,
    wav: Option<u8>,
    native: Option<String>,
    offset: Option<u64>,
}

async fn serve_audio(s: Arc<Streamer>, listener: tokio::net::TcpListener) {
    use axum::routing::get;
    let app = axum::Router::new().route("/stream.mp3", get(stream)).with_state(s.clone());
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("audio accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !s.cfg.network.ip_allowed(peer.ip()) {
            continue;
        }
        let _ = sock.set_nodelay(true);
        let svc = app.clone().layer(axum::Extension(axum::extract::ConnectInfo(peer)));
        tokio::spawn(async move {
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .title_case_headers(true)
                .serve_connection(hyper_util::rt::TokioIo::new(sock), hyper_util::service::TowerToHyperService::new(svc));
            if let Err(e) = conn.await {
                tracing::trace!("audio connection {peer}: {e}");
            }
        });
    }
}

/// Counts the streams being served.
struct Serving(Arc<Streamer>);
impl Drop for Serving {
    fn drop(&mut self) {
        self.0.streams.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn stream(
    axum::extract::State(s): axum::extract::State<Arc<Streamer>>,
    axum::extract::Query(q): axum::extract::Query<StreamQ>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let player = q.player.to_ascii_lowercase();
    let plan = {
        let st = s.state.lock();
        st.plans.get(&player).and_then(|l| l.iter().find(|r| r.seq == q.seq))
            .filter(|r| q.native.is_none() || r.native.is_some() && r.native == q.native)
            .map(|r| r.plan.clone())
    };
    let Some(plan) = plan else {
        tracing::info!("{player}: no stream {}", q.seq);
        return (axum::http::StatusCode::NOT_FOUND, "no such stream").into_response();
    };
    tracing::debug!("{player}: serving stream {} {:?}", q.seq, plan);
    s.streams.fetch_add(1, Ordering::Relaxed);
    let guard = Serving(s.clone());
    let response = crate::stream::respond(plan, q.native.is_some(), q.offset.unwrap_or(0), q.wav == Some(1), false).await;
    // Count the stream until its body is done.
    let (parts, body) = response.into_parts();
    use futures_util::StreamExt;
    let body = axum::body::Body::from_stream(body.into_data_stream().map(move |chunk| {
        let _ = &guard;
        chunk
    }));
    axum::response::Response::from_parts(parts, body)
}
