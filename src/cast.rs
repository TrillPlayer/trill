//! Chromecast / Google Cast devices as first-class players.
//!
//! Each Cast device found on the network (mDNS `_googlecast._tcp`) gets a
//! small bridge that presents it to the core as an ordinary player: it is
//! fed the same SlimProto commands (`strm`, `audg`, `aude`) and answers with
//! the same status reports (`STMs`, `STMd`, `STMu`, `STMt`). So queues,
//! parental rules, bedtime, volume limits and every app work unchanged. The
//! device plays our HTTP streams through Google's Default Media Receiver.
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

const APP_ID: &str = "CC1AD845"; // Google's Default Media Receiver
const NS_CONN: &str = "urn:x-cast:com.google.cast.tp.connection";
const NS_HEART: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const NS_RECV: &str = "urn:x-cast:com.google.cast.receiver";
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
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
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
    loop {
        match session(&server, &dev).await {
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
    launching: bool,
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
        let Some(t) = self.transport.clone() else {
            self.pending = Some(l);
            if !self.launching {
                self.launching = true;
                self.send("receiver-0", NS_RECV, json!({"type": "LAUNCH", "appId": APP_ID}));
            }
            return;
        };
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
                        self.pending = None;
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
                    // switched off: close the app on the device
                    if let Some(sid) = self.session.clone() {
                        self.send("receiver-0", NS_RECV, json!({"type": "STOP", "sessionId": sid}));
                    }
                    self.loaded = None;
                    self.next = None;
                }
            }
            _ => {}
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
                    self.transport = None;
                    self.session = None;
                }
            }
            (NS_RECV, "RECEIVER_STATUS") => {
                let app = m.payload["status"]["applications"].as_array().and_then(|a| a.iter().find(|x| x["appId"] == APP_ID)).cloned();
                match app {
                    Some(app) => {
                        let tid = app["transportId"].as_str().map(|s| s.to_string());
                        if tid != self.transport {
                            self.session = app["sessionId"].as_str().map(|s| s.to_string());
                            self.transport = tid.clone();
                            if let Some(t) = tid {
                                let _ = self.out.try_send(encode(&t, NS_CONN, &json!({"type": "CONNECT"})));
                            }
                        }
                        self.launching = false;
                        if let Some(l) = self.pending.take() {
                            self.load(server, l).await;
                        }
                    }
                    None => {
                        if self.transport.is_some() {
                            // Someone else took over the device, or it was stopped.
                            self.transport = None;
                            self.session = None;
                            if self.loaded.take().is_some() {
                                self.state = "IDLE".into();
                                self.stat(server, b"STMu", 0);
                            }
                        }
                    }
                }
            }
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
                tracing::warn!("cast: device couldn't play the stream: {}", m.payload);
                self.loaded = None;
                self.stat(server, b"STMn", 0);
            }
            _ => {}
        }
    }
}

async fn session(server: &Arc<Server>, dev: &Device) -> Result<(), String> {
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

    let mac = mac_for(&dev.id);
    let conn_id = CONN_IDS.fetch_add(1, Ordering::Relaxed);
    let (slim_tx, mut slim_rx) = mpsc::channel::<Bytes>(256);
    let mut b = Bridge {
        mac: mac.clone(),
        conn_id,
        epoch: Instant::now(),
        base: format!("http://{}:{}", local_ip, server.cfg.network.http_port),
        out: out_tx,
        req: 0,
        session: None,
        transport: None,
        launching: false,
        media_session: None,
        state: "IDLE".into(),
        current_time: 0.0,
        status_at: Instant::now(),
        loaded: None,
        started: false,
        next: None,
        pending: None,
    };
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
    if !server.admit_player(&mac, "chromecast", dev.addr.ip()) {
        reader.abort();
        writer.abort();
        return Err("not approved".into());
    }
    server.core(CoreMsg::Connect { helo, conn_id, tx: slim_tx, ip: dev.addr.ip() });
    server.core(CoreMsg::Slim { mac: mac.clone(), conn_id, msg: ClientMsg::Setd { id: 0, data: dev.name.as_bytes().to_vec() }, at: Instant::now() });
    tracing::info!("Cast device \"{}\" connected as player {mac}", dev.name);

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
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
            _ = heartbeat.tick() => {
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
