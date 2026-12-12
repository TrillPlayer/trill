//! Browser players: "Play here" in the web UI.
//!
//! A browser tab can't speak SlimProto, so each browser gets a small bridge
//! that presents it to the core as an ordinary player (like the Chromecast
//! bridge does). The core sends it streams one track at a time, as it would
//! a Squeezebox; the bridge joins decoded PCM into one
//! continuous MP3 stream (`/webplayer/<id>/stream.mp3`), paced to real time
//! with a couple of seconds' lead. So the tab plays a single endless
//! `<audio>` stream and track changes are gapless.
//!
//! What the tab has buffered would make pause and skip lag, so the tab is
//! told directly (a small event stream) to pause, resume, or drop its buffer
//! and reconnect when the queue jumps.
//!
//! One browser is one player, however many tabs: the tab that last pressed
//! "Play here" holds it and the others are told to let go. Browser players
//! are never synced with other players.

use crate::core::CoreMsg;
use crate::server::Server;
use crate::slimproto::{ClientMsg, Helo, Stat};
use bytes::Bytes;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};

pub const MODEL: &str = "webplayer";
const RATE: u64 = 44100;
const BYTES_PER_MS: f64 = (RATE * 4) as f64 / 1000.0; // s16le stereo
/// How far ahead of what is being heard the stream runs (the tab's buffer).
const LEAD_MS: f64 = 2500.0;
/// Before the tab starts playing: browsers wait for a few seconds of audio.
const START_LEAD_MS: f64 = 6000.0;
/// With nobody listening while "playing", pause the player after this long.
const ORPHAN_PAUSE: Duration = Duration::from_secs(20);
/// With nobody listening at all, the player goes away after this long.
const IDLE_EXIT: Duration = Duration::from_secs(30 * 60);
const MAX_PENDING: usize = 2 << 20;

static CONN_IDS: AtomicU64 = AtomicU64::new(3 << 61);

pub struct Handle {
    pub mac: String,
    pub token: String,
    tab: Mutex<String>,
    cmd: mpsc::UnboundedSender<Cmd>,
    /// Messages for the tab(s): pause/play/start/stop/volume/claimed.
    pub control: broadcast::Sender<Value>,
    volume: Mutex<f64>,
}

enum Cmd {
    Listen(mpsc::Sender<Bytes>),
    Rename(String),
    /// The tab's audio is actually playing (true) or has stalled/stopped.
    Audible(bool),
}

static REG: LazyLock<Mutex<HashMap<String, Arc<Handle>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn mac_for(device: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("webplayer:{device}").as_bytes());
    format!("02:eb:{:02x}:{:02x}:{:02x}:{:02x}", h[0], h[1], h[2], h[3])
}

pub fn get(mac: &str) -> Option<Arc<Handle>> {
    REG.lock().get(mac).filter(|h| !h.cmd.is_closed()).cloned()
}

impl Handle {
    pub fn tab(&self) -> String {
        self.tab.lock().clone()
    }
    pub fn volume(&self) -> f64 {
        *self.volume.lock()
    }
    /// What the tab's audio is doing: "playing", or "waiting"/"paused".
    pub fn audible(&self, tab: &str, playing: bool) {
        if self.tab() == tab {
            let _ = self.cmd.send(Cmd::Audible(playing));
        }
    }
    /// Start sending the stream to a new connection (replacing any other).
    pub fn listen(&self) -> mpsc::Receiver<Bytes> {
        let (tx, rx) = mpsc::channel(256);
        let _ = self.cmd.send(Cmd::Listen(tx));
        rx
    }
}

/// "Play here": the browser's player (created if need be), now held by `tab`.
pub fn claim(server: &Arc<Server>, device: &str, tab: &str, name: &str) -> Result<Arc<Handle>, String> {
    if device.len() < 8 || device.len() > 100 || tab.is_empty() || tab.len() > 100 {
        return Err("bad device".into());
    }
    if server.ffmpeg().is_none() && !std::path::Path::new(crate::media_worker::LAME).is_file() {
        return Err("Browser playback needs standalone LAME or FFmpeg".into());
    }
    let mac = mac_for(device);
    if server.state.lock().security.blocked_players.iter().any(|m| *m == mac) {
        return Err("This browser's player is blocked (Settings, Security)".into());
    }
    let name: String = name.trim().chars().take(60).collect();
    let name = if name.is_empty() { "Web browser".to_string() } else { name };
    let mut reg = REG.lock();
    let h = match reg.get(&mac).cloned() {
        Some(h) => {
            let _ = h.cmd.send(Cmd::Rename(name));
            h
        }
        None => {
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let (control, _) = broadcast::channel(64);
            let token = crate::security::random_hex(16);
            let h = Arc::new(Handle { mac: mac.clone(), token, tab: Mutex::new(String::new()), cmd: cmd_tx, control, volume: Mutex::new(1.0) });
            if reg.len() >= 64 { return Err("Too many active browser players".into()); }
            reg.insert(mac.clone(), h.clone());
            tokio::spawn(run(server.clone(), h.clone(), cmd_rx, name));
            h
        }
    };
    *h.tab.lock() = tab.to_string();
    let _ = h.control.send(json!({"op": "claimed", "tab": tab}));
    Ok(h)
}

/// "Stop playing here": the tab lets go (the player pauses).
pub async fn release(server: &Arc<Server>, mac: &str, tab: &str) {
    let Some(h) = get(mac) else { return };
    if h.tab() != tab {
        return;
    }
    h.tab.lock().clear();
    let _ = h.control.send(json!({"op": "claimed", "tab": ""}));
    pause_player(server, mac).await;
}

async fn pause_player(server: &Arc<Server>, mac: &str) {
    let caller = crate::access::Caller::default();
    let _ = crate::commands::execute(server, &caller, Some(mac), &["pause".into(), "1".into()]).await;
}

// ------------------------------------------------------------ the bridge

struct Seg {
    seq: u32,
    start_ms: f64,
    announced: bool,
}

struct Output {
    listener: Option<mpsc::Sender<Bytes>>,
    pending: VecDeque<Bytes>,
    pending_len: usize,
}

impl Output {
    fn push(&mut self, b: Bytes) {
        if let Some(l) = &self.listener {
            if l.try_send(b.clone()).is_ok() {
                return;
            }
            self.listener = None;
        }
        self.pending_len += b.len();
        self.pending.push_back(b);
        while self.pending_len > MAX_PENDING {
            let Some(x) = self.pending.pop_front() else { break };
            self.pending_len -= x.len();
        }
    }
    fn clear(&mut self) {
        self.listener = None;
        self.pending.clear();
        self.pending_len = 0;
    }
}

struct Encoder {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.reader.abort();
        let _ = self.child.start_kill();
    }
}

struct Decoder {
    rx: mpsc::Receiver<Bytes>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Bridge {
    server: Arc<Server>,
    h: Arc<Handle>,
    conn_id: u64,
    epoch: Instant,
    base: String,
    out: Arc<Mutex<Output>>,
    enc: Option<Encoder>,
    dec: Option<Decoder>,
    /// The next stream (seq, url), waiting for the current one to finish.
    next: Option<(u32, String)>,
    segs: Vec<Seg>,
    /// Audio written to the encoder, and how much of it has been heard (ms).
    out_ms: f64,
    heard_ms: f64,
    last_tick: Instant,
    paused: bool,
    listening: bool,
    /// The tab says its audio is playing (the clock only runs then: the
    /// browser buffers a few seconds before it starts).
    audible: bool,
    unheard_since: Option<Instant>,
    alone_since: Instant,
}

impl Bridge {
    fn jiffies(&self) -> u32 {
        self.epoch.elapsed().as_millis() as u32
    }

    fn current(&self) -> Option<&Seg> {
        self.segs.iter().rev().find(|s| s.announced)
    }

    fn elapsed_ms(&self) -> u32 {
        self.current().map(|s| (self.heard_ms - s.start_ms).max(0.0) as u32).unwrap_or(0)
    }

    fn stat(&self, ev: &[u8; 4], server_ts: u32, elapsed_ms: u32) {
        let playing = !self.paused && !self.segs.is_empty();
        let s = Stat {
            event: *ev,
            jiffies: self.jiffies(),
            elapsed_ms,
            elapsed_seconds: elapsed_ms / 1000,
            server_timestamp: server_ts,
            output_buffer_size: 1,
            output_buffer_fullness: playing as u32,
            ..Default::default()
        };
        self.server.core(CoreMsg::Slim { mac: self.h.mac.clone(), conn_id: self.conn_id, msg: ClientMsg::Stat(s), at: Instant::now() });
    }

    fn tell(&self, v: Value) {
        let _ = self.h.control.send(v);
    }

    /// Advance the "heard" clock: it runs while a tab listens, unpaused, and
    /// there is audio it hasn't heard yet.
    fn tick_clock(&mut self) {
        let dt = self.last_tick.elapsed().as_secs_f64() * 1000.0;
        self.last_tick = Instant::now();
        if self.listening && self.audible && !self.paused && self.enc.is_some() {
            self.heard_ms = (self.heard_ms + dt).min(self.out_ms);
        }
    }

    fn start_encoder(&mut self) -> Result<(), String> {
        let mut cmd = if let Some(bin) = self.server.ffmpeg() {
            let mut cmd = crate::media_worker::files(&bin, &[]).map_err(|e| e.to_string())?;
            cmd.args(["-hide_banner", "-loglevel", "error", "-protocol_whitelist", "pipe", "-f", "s16le", "-ar", "44100", "-ac", "2", "-i", "pipe:0"])
                .args(["-c:a", "libmp3lame", "-b:a", "256k", "-write_xing", "0", "-id3v2_version", "0", "-flush_packets", "1", "-f", "mp3", "pipe:1"]);
            cmd
        } else {
            let mut cmd = crate::media_worker::pipe(std::path::Path::new(crate::media_worker::LAME)).map_err(|e| e.to_string())?;
            cmd.args(["--silent", "--flush", "-r", "-s", "44.1", "--bitwidth", "16", "--signed",
                "--little-endian", "-m", "j", "-b", "256", "-t", "-", "-"]);
            cmd
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let mut stdout = child.stdout.take().ok_or("no stdout")?;
        let out = self.out.clone();
        let reader = tokio::spawn(async move {
            let mut buf = vec![0u8; 16384];
            loop {
                match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out.lock().push(Bytes::copy_from_slice(&buf[..n])),
                }
            }
        });
        self.enc = Some(Encoder { child, stdin, reader });
        self.out_ms = 0.0;
        self.heard_ms = 0.0;
        self.last_tick = Instant::now();
        // The tab connects afresh (anything it had buffered is gone).
        self.tell(json!({"op": "start"}));
        Ok(())
    }

    fn start_decoder(&mut self, seq: u32, url: String) {
        let ffmpeg = self.server.ffmpeg();
        let (tx, rx) = mpsc::channel::<Bytes>(4);
        let task = tokio::spawn(async move {
            // Fetch Trill's own stream here. FFmpeg gets a pipe, no URL or network.
            let Ok(client) = reqwest::Client::builder().no_proxy()
                .redirect(reqwest::redirect::Policy::none()).build() else { return };
            let Ok(mut response) = client.get(url).send().await else { return };
            if !response.status().is_success() { return; }
            let Some(bin) = ffmpeg else {
                // The native path negotiates exactly the encoder's raw PCM format.
                if response.headers().get("content-type").and_then(|v| v.to_str().ok()) != Some("audio/L16;rate=44100;channels=2") {
                    tracing::warn!("unexpected native browser audio format");
                    return;
                }
                while let Ok(Some(bytes)) = response.chunk().await {
                    for piece in bytes.chunks(17640) {
                        if tx.send(Bytes::copy_from_slice(piece)).await.is_err() { return; }
                    }
                }
                return;
            };
            let Ok(mut cmd) = crate::media_worker::files(&bin, &[]) else { return };
            let child = cmd
                .args(["-hide_banner", "-loglevel", "error", "-protocol_whitelist", "pipe", "-i", "pipe:0", "-vn", "-f", "s16le", "-ar", "44100", "-ac", "2", "pipe:1"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn();
            let Ok(mut child) = child else { return };
            let Some(mut stdout) = child.stdout.take() else { return };
            let Some(mut stdin) = child.stdin.take() else { return };
            let feed = async move {
                while let Ok(Some(chunk)) = response.chunk().await {
                    if stdin.write_all(&chunk).await.is_err() { break; }
                }
            };
            tokio::pin!(feed);
            let mut feeding = true;
            // ~100 ms of audio per chunk.
            let mut buf = vec![0u8; 17640];
            loop {
                let read = tokio::select! {
                    _ = &mut feed, if feeding => { feeding = false; continue; }
                    result = stdout.read(&mut buf) => result,
                    _ = tx.closed() => return,
                };
                match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(Bytes::copy_from_slice(&buf[..n])).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = child.kill().await;
        });
        self.dec = Some(Decoder { rx, task });
        self.segs.push(Seg { seq, start_ms: self.out_ms, announced: false });
        // Keep just the playing track and what follows it.
        if self.segs.len() > 3 {
            self.segs.remove(0);
        }
    }

    /// Stop everything: the queue jumped or playback stopped.
    fn flush(&mut self) {
        self.dec = None;
        self.next = None;
        self.segs.clear();
        self.enc = None;
        self.out.lock().clear();
        self.listening = false;
        self.audible = false;
        self.out_ms = 0.0;
        self.heard_ms = 0.0;
        self.paused = false;
        self.unheard_since = None;
    }

    async fn on_slim(&mut self, frame: &[u8]) {
        if frame.len() < 6 {
            return;
        }
        let (op, p) = (&frame[2..6], &frame[6..]);
        match op {
            b"strm" if p.len() >= 24 => {
                let cmd = p[0];
                let fmt = p[2];
                let param = u32::from_be_bytes([p[14], p[15], p[16], p[17]]);
                match cmd {
                    b's' => {
                        let req = String::from_utf8_lossy(&p[24..]).to_string();
                        let Some(path) = req.split_whitespace().nth(1) else { return };
                        if !path.starts_with('/') { return; }
                        let seq: u32 = path.split("seq=").nth(1).and_then(|s| s.split('&').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
                        // Raw PCM has no header: ask for WAV so ffmpeg knows the format.
                        let extra = if fmt == b'p' && self.server.cfg.ffmpeg.is_some() { "&wav=1" } else { "" };
                        let url = format!("{}{path}{extra}", self.base);
                        if self.enc.is_none() {
                            if let Err(e) = self.start_encoder() {
                                tracing::warn!("browser player {}: can't start the encoder: {e}", self.h.mac);
                                self.stat(b"STMn", 0, 0);
                                return;
                            }
                        }
                        if self.dec.is_some() {
                            self.next = Some((seq, url));
                        } else {
                            self.start_decoder(seq, url);
                        }
                    }
                    b'q' => {
                        let had = !self.segs.is_empty();
                        self.flush();
                        if had {
                            self.tell(json!({"op": "stop"}));
                        }
                        self.stat(b"STMf", 0, 0);
                    }
                    b'p' if param == 0 => {
                        self.tick_clock();
                        self.paused = true;
                        self.tell(json!({"op": "pause"}));
                        self.stat(b"STMp", 0, self.elapsed_ms());
                    }
                    b'u' => {
                        self.tick_clock();
                        self.paused = false;
                        self.unheard_since = None;
                        self.tell(json!({"op": "play"}));
                        self.stat(b"STMr", 0, self.elapsed_ms());
                    }
                    b't' => {
                        self.tick_clock();
                        self.stat(b"STMt", param, self.elapsed_ms());
                    }
                    _ => {}
                }
            }
            b"audg" if p.len() >= 18 => {
                let old = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
                let v = (old as f64 * 100.0 / 128.0).round().clamp(0.0, 100.0) / 100.0;
                *self.h.volume.lock() = v;
                self.tell(json!({"op": "volume", "volume": v}));
            }
            b"aude" if !p.is_empty() && p[0] == 0 => {
                self.flush();
                self.tell(json!({"op": "stop"}));
            }
            _ => {}
        }
    }

    /// Track boundaries and the end of the queue, as the clock passes them.
    fn on_tick(&mut self) {
        self.tick_clock();
        let heard = self.heard_ms;
        let mut started = None;
        for s in self.segs.iter_mut() {
            if !s.announced && (heard > s.start_ms || (heard >= s.start_ms && s.start_ms > 0.0)) {
                s.announced = true;
                started = Some(s.seq);
            }
        }
        if started.is_some() {
            self.stat(b"STMs", 0, self.elapsed_ms());
        }
        // Everything played and nothing more to come: the queue ended.
        if self.dec.is_none() && self.next.is_none() && !self.segs.is_empty() && self.segs.iter().all(|s| s.announced) && heard + 50.0 >= self.out_ms && self.listening {
            self.segs.clear();
            self.stat(b"STMu", 0, 0);
        }
        // Listening tab gone?
        if self.listening && self.out.lock().listener.as_ref().map(|l| l.is_closed()).unwrap_or(true) {
            self.listening = false;
            self.out.lock().listener = None;
        }
        if !self.listening && !self.paused && !self.segs.is_empty() {
            let since = *self.unheard_since.get_or_insert_with(Instant::now);
            if since.elapsed() > ORPHAN_PAUSE {
                self.unheard_since = None;
                let (server, mac) = (self.server.clone(), self.h.mac.clone());
                tracing::info!("browser player {mac}: nobody is listening; pausing");
                tokio::spawn(async move { pause_player(&server, &mac).await });
                self.paused = true;
            }
        } else if self.listening {
            self.unheard_since = None;
        }
        if self.listening || self.h.control.receiver_count() > 0 {
            self.alone_since = Instant::now();
        }
    }
}

async fn run(server: Arc<Server>, h: Arc<Handle>, mut cmd_rx: mpsc::UnboundedReceiver<Cmd>, name: String) {
    let conn_id = CONN_IDS.fetch_add(1, Ordering::Relaxed);
    let (slim_tx, mut slim_rx) = mpsc::channel::<Bytes>(256);
    let ip: std::net::IpAddr = [127, 0, 0, 1].into();
    let helo = Helo {
        device_id: 12,
        revision: 0,
        mac: h.mac.clone(),
        uuid: None,
        bytes_received: 0,
        reconnect: false,
        // ffmpeg decodes anything; take files as they are where possible.
        caps: ["flc", "mp3", "ogg", "ops", "pcm"].iter().map(|s| s.to_string()).collect(),
        caps_kv: vec![("Model".into(), MODEL.into()), ("ModelName".into(), "Web browser".into()), ("MaxSampleRate".into(), "192000".into())],
    };
    server.core(CoreMsg::Connect { helo, conn_id, tx: slim_tx, ip });
    let setd = |name: &str| CoreMsg::Slim { mac: h.mac.clone(), conn_id, msg: ClientMsg::Setd { id: 0, data: name.as_bytes().to_vec() }, at: Instant::now() };
    server.core(setd(&name));
    tracing::info!("browser player \"{name}\" connected as {}", h.mac);

    let mut b = Bridge {
        server: server.clone(),
        h: h.clone(),
        conn_id,
        epoch: Instant::now(),
        base: format!("http://127.0.0.1:{}", server.cfg.network.http_port),
        out: Arc::new(Mutex::new(Output { listener: None, pending: VecDeque::new(), pending_len: 0 })),
        enc: None,
        dec: None,
        next: None,
        segs: vec![],
        out_ms: 0.0,
        heard_ms: 0.0,
        last_tick: Instant::now(),
        paused: false,
        listening: false,
        audible: false,
        unheard_since: None,
        alone_since: Instant::now(),
    };
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    loop {
        let lead = if b.audible { LEAD_MS } else { START_LEAD_MS };
        let want_audio = b.dec.is_some() && b.out_ms < b.heard_ms + lead;
        tokio::select! {
            f = slim_rx.recv() => {
                let Some(f) = f else { break };
                b.on_slim(&f).await;
            }
            c = cmd_rx.recv() => match c {
                Some(Cmd::Listen(tx)) => {
                    let mut out = b.out.lock();
                    if out.pending_len > 0 {
                        let mut pending = Vec::with_capacity(out.pending_len);
                        for chunk in out.pending.drain(..) { pending.extend_from_slice(&chunk); }
                        let _ = tx.try_send(pending.into());
                    }
                    out.pending_len = 0;
                    out.listener = Some(tx);
                    drop(out);
                    b.tick_clock();
                    b.listening = true;
                    b.audible = false;
                    b.unheard_since = None;
                }
                Some(Cmd::Rename(n)) => server.core(setd(&n)),
                Some(Cmd::Audible(on)) => {
                    b.tick_clock();
                    b.audible = on;
                }
                None => break,
            },
            chunk = async { b.dec.as_mut().unwrap().rx.recv().await }, if want_audio => match chunk {
                Some(bytes) => {
                    let ok = match b.enc.as_mut() {
                        Some(e) => e.stdin.write_all(&bytes).await.is_ok(),
                        None => false,
                    };
                    if ok {
                        b.out_ms += bytes.len() as f64 / BYTES_PER_MS;
                    } else {
                        tracing::warn!("browser player {}: the encoder stopped", h.mac);
                        b.flush();
                        b.stat(b"STMn", 0, 0);
                    }
                }
                None => {
                    // This track is fully decoded: ask for the next one.
                    b.dec = None;
                    if let Some((seq, url)) = b.next.take() {
                        b.start_decoder(seq, url);
                    }
                    b.stat(b"STMd", 0, b.elapsed_ms());
                }
            },
            _ = tick.tick() => {
                b.on_tick();
                if b.alone_since.elapsed() > IDLE_EXIT {
                    tracing::info!("browser player {}: unused; disconnecting", h.mac);
                    break;
                }
            }
        }
    }
    b.flush();
    REG.lock().remove(&h.mac);
    let reason = if b.alone_since.elapsed() > IDLE_EXIT { "Browser player unused" } else { "Browser player released" };
    server.core(CoreMsg::Disconnect { mac: h.mac.clone(), conn_id, reason: reason.into() });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids_are_stable_and_distinct() {
        assert_eq!(mac_for("abcdefgh12"), mac_for("abcdefgh12"));
        assert_ne!(mac_for("abcdefgh12"), mac_for("abcdefgh13"));
        assert!(mac_for("x").starts_with("02:eb:"));
    }
}
