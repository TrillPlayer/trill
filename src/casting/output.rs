//! One bridge per discovery identity. The core supplies the same PCM plans as
//! the browser player. Backpressure from the sender paces the decoder.
use super::*;
use crate::{
    core::CoreMsg,
    slimproto::{ClientMsg, Helo, Stat},
};
use bytes::BytesMut;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    time::Instant,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Device {
    pub addr: SocketAddr,
    pub kind: &'static str,
    pub encrypted: bool,
    pub name: String,
    pub mac: String,
}

fn identity(kind: &str, id: &str) -> String {
    let h = Sha256::digest(format!("{kind}:{id}"));
    format!("02:ac:{:02x}:{:02x}:{:02x}:{:02x}", h[0], h[1], h[2], h[3])
}

pub(super) async fn discover(server: Arc<Server>, own: OwnIds) {
    let Ok(daemon) = ServiceDaemon::new() else {
        tracing::warn!("Casting discovery unavailable");
        return;
    };
    let cfg = &server.cfg.cast;
    let (tx, mut rx) = mpsc::channel(64);
    for kind in [AIR, RAOP, ARIA] {
        if !(if kind == ARIA { cfg.ariacast_players } else { cfg.airplay_players }) {
            continue;
        }
        let Ok(events) = daemon.browse(kind) else { continue };
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Ok(event) = events.recv_async().await {
                if tx.send((kind, event)).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut found = HashMap::<String, Device>::new();
    let mut running = HashMap::<String, (Device, tokio::task::JoinHandle<()>)>::new();
    while let Some((kind, ev)) = rx.recv().await {
        match ev {
            ServiceEvent::ServiceResolved(info) => {
                let full = info.get_fullname();
                let Some(ip) = info.get_addresses_v4().into_iter().find(|v| v.is_private() || v.is_link_local()) else {
                    continue;
                };
                let addr = SocketAddr::new(ip.into(), info.get_port());
                if !server.ip_allowed(addr.ip())
                    || addr.port() < 1024
                    || (found.len() >= 128 && !found.contains_key(full))
                {
                    continue;
                }
                let name = full.strip_suffix(kind).unwrap_or(full).trim_end_matches('.');
                let (id, name) = match kind {
                    RAOP => name.split_once('@').unwrap_or((name, name)),
                    AIR => (info.get_property_val_str("deviceid").unwrap_or(name), name),
                    _ => (info.get_property_val_str("device_id").unwrap_or(name), name),
                };
                let id = id.replace(':', "").to_lowercase();
                if own.lock().contains(&id) || id.is_empty() {
                    continue;
                }
                let mac = identity(if kind == ARIA { ARIA } else { AIR }, &id);
                let encrypted = info.get_property_val_str("et").is_some_and(|s| s.split(',').any(|n| n == "1"));
                found.insert(full.to_string(), Device { addr, kind, encrypted, name: name.to_string(), mac });
            }
            ServiceEvent::ServiceRemoved(_, full) => {
                found.remove(&full);
            }
            _ => continue,
        }
        // AP2 receivers usually advertise both records. Never create two players.
        let mut best = HashMap::new();
        for dev in found.values() {
            if dev.kind == AIR || !best.contains_key(&dev.mac) {
                best.insert(dev.mac.clone(), dev);
            }
        }
        running.retain(|id, (dev, task)| {
            if best.get(id).is_some_and(|d| *d == dev) && !task.is_finished() {
                true
            } else {
                task.abort();
                false
            }
        });
        for (mac, dev) in best {
            running.entry(mac).or_insert_with(|| (dev.clone(), tokio::spawn(run(server.clone(), dev.clone()))));
        }
    }
}

struct Bridge {
    server: Arc<Server>,
    mac: String,
    conn_id: u64,
    epoch: Instant,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.server.core(CoreMsg::Disconnect {
            mac: self.mac.clone(),
            conn_id: self.conn_id,
            reason: "Casting speaker left".into(),
        });
    }
}
impl Bridge {
    fn emit(&self, msg: ClientMsg) {
        self.server.core(CoreMsg::Slim { mac: self.mac.clone(), conn_id: self.conn_id, msg, at: Instant::now() });
    }
    fn stat(&self, event: &[u8; 4], timestamp: u32, elapsed_ms: u32) {
        self.emit(ClientMsg::Stat(Stat {
            event: *event,
            jiffies: self.epoch.elapsed().as_millis() as u32,
            server_timestamp: timestamp,
            elapsed_ms,
            elapsed_seconds: elapsed_ms / 1000,
            ..Default::default()
        }));
    }
}

pub(super) struct Playback {
    pub seq: u32,
    pub gain: AtomicU32,
    pub paused: std::sync::atomic::AtomicBool,
    pub frames: AtomicU64,
}
impl Playback {
    pub fn advance(&self, n: usize) {
        self.frames.fetch_add(n as u64, Relaxed);
    }
    fn elapsed(&self) -> u32 {
        (self.frames.load(Relaxed) * 1000 / u64::from(RATE)) as u32
    }
}

pub(super) async fn run(server: Arc<Server>, dev: Device) {
    static IDS: AtomicU64 = AtomicU64::new(1 << 60);
    let mac = dev.mac.clone();
    let model = if dev.kind == ARIA { "ariacast" } else { "airplay" };
    if !server.admit_player(&mac, model, dev.addr.ip()) {
        return;
    }
    let conn_id = IDS.fetch_add(1, Relaxed);
    let (tx, mut rx) = mpsc::channel::<Bytes>(128);
    let helo = Helo {
        device_id: 12,
        mac: mac.clone(),
        caps: vec!["pcm".into()],
        caps_kv: vec![
            ("Model".into(), model.into()),
            ("ModelName".into(), if dev.kind == ARIA { "AriaCast" } else { "AirPlay" }.into()),
            ("MaxSampleRate".into(), if dev.kind == ARIA { "48000" } else { "44100" }.into()),
        ],
        ..Default::default()
    };
    server.core(CoreMsg::Connect { helo, conn_id, tx, ip: dev.addr.ip() });
    let b = Bridge { server, mac, conn_id, epoch: Instant::now() };
    b.emit(ClientMsg::Setd { id: 0, data: dev.name.as_bytes().to_vec() });
    let mut gain = 0;
    let mut play = None::<Arc<Playback>>;
    let (events, mut reports) = mpsc::channel(8);
    // Dropping the future also drops the stream when discovery removes a player.
    let mut workers = tokio::task::JoinSet::new();
    loop {
        let frame = tokio::select! {
            Some(_)=workers.join_next(),if !workers.is_empty()=>continue,
            report=reports.recv()=>{
                let Some((session,ev))=report else {break};
                if play.as_ref().is_some_and(|p|Arc::ptr_eq(p,&session)){
                    let ms=session.elapsed();
                    match ev {
                        Event::Started=>b.stat(b"STMs",0,0),
                        Event::Done=>{b.stat(b"STMd",0,ms);b.stat(b"STMu",0,ms);play=None;}
                        Event::Failed=>{
                            let id=b.mac.clone();
                            let seq=session.seq;
                            b.server.call(move|c| {
                                if c.players.get(&id).and_then(|p|p.cur.as_ref()).is_some_and(|cur|cur.seq==seq){
                                    c.stop_group(&id);
                                }
                            }).await;
                            play=None;
                        }
                    }
                }
                continue
            }
            frame=rx.recv()=>match frame {Some(f) if f.len()>=6=>f,Some(_)=>continue,None=>break}
        };
        let p = &frame[6..];
        let elapsed = play.as_ref().map_or(0, |s| s.elapsed());
        let stop = match &frame[2..6] {
            b"audg" if p.len() >= 18 => {
                gain = u32::from_be_bytes(p[10..14].try_into().unwrap());
                if let Some(s) = &play {
                    s.gain.store(gain, Relaxed);
                }
                false
            }
            b"aude" => p.first() == Some(&0),
            b"strm" if p.len() >= 24 => {
                let param = u32::from_be_bytes(p[14..18].try_into().unwrap());
                match p[0] {
                    b's' => {
                        let Some(seq) = std::str::from_utf8(&p[24..])
                            .ok()
                            .and_then(|s| s.split_once("seq="))
                            .and_then(|(_, q)| q.split([' ', '&']).next()?.parse::<u32>().ok())
                        else {
                            continue;
                        };
                        workers.abort_all();
                        let session = Arc::new(Playback {
                            seq,
                            gain: gain.into(),
                            paused: (p[1] == b'0').into(),
                            frames: 0.into(),
                        });
                        play = Some(session.clone());
                        let (server, dev, events) = (b.server.clone(), dev.clone(), events.clone());
                        workers.spawn(async move {
                            let ev = match stream(server, &dev, seq, session.clone(), &events).await {
                                Ok(()) => Event::Done,
                                Err(e) => {
                                    tracing::warn!("{} playback failed: {e}", dev.name);
                                    Event::Failed
                                }
                            };
                            let _ = events.send((session, ev)).await;
                        });
                    }
                    b'p' | b'u' => {
                        let pause = p[0] == b'p';
                        if let Some(s) = &play {
                            s.paused.store(pause, Relaxed);
                        }
                        b.stat(if pause { b"STMp" } else { b"STMr" }, 0, elapsed);
                    }
                    b't' => b.stat(b"STMt", param, elapsed),
                    _ => (),
                }
                p[0] == b'q'
            }
            _ => false,
        };
        if stop {
            workers.abort_all();
            play = None;
            b.stat(b"STMf", 0, 0);
        }
    }
}

enum Event {
    Started,
    Done,
    Failed,
}
async fn stream(
    server: Arc<Server>,
    dev: &Device,
    seq: u32,
    play: Arc<Playback>,
    events: &mpsc::Sender<(Arc<Playback>, Event)>,
) -> Result<()> {
    let mac = dev.mac.clone();
    let (plan, meta) = server.call(move |c| (c.plan_for(&mac, seq), c.cast_metadata(&mac, seq))).await;
    let plan = plan.ok_or("missing stream")?;
    let Some((rate, 16, 2)) = crate::stream::pcm_format(&plan) else { return Err("expected PCM".into()) };
    if rate != RATE && !(dev.kind == ARIA && rate == 48000) {
        return Err("expected stereo PCM".into());
    }
    let (_, _, mut src) = crate::stream::open(plan).await?;
    let (tx, rx) = mpsc::channel(4);
    let size = if dev.kind == ARIA { rate as usize / 50 * 4 } else { 352 * 4 };
    let decode = async move {
        let mut buf = BytesMut::new();
        while let Some(b) = src.recv().await {
            buf.extend_from_slice(&b?);
            while buf.len() >= size {
                tx.send(buf.split_to(size).freeze()).await?;
            }
        }
        if !buf.is_empty() {
            buf.resize(size, 0);
            tx.send(buf.freeze()).await?;
        }
        // AirPlay queues audio ahead of playout. Keep sending silence at
        // normal packet cadence before TEARDOWN so the end isn't cut off.
        // Stop/skip cancels this future, including the pending drain.
        let latency = match dev.kind {
            RAOP => 99_225usize,
            AIR => 11_025,
            _ => 0,
        };
        for _ in 0..latency.div_ceil(352) {
            tx.send(Bytes::new()).await?;
        }
        drop(tx);
        Ok::<_, crate::audio::source::Error>(())
    };
    let send = async {
        if dev.kind == ARIA {
            aria::send(dev.addr, rx, play.clone(), meta, rate).await
        } else {
            let dev = dev.clone();
            let play = play.clone();
            tokio::task::spawn_blocking(move || send::play(dev, rx, play)).await?
        }
    };
    let report = async {
        while play.frames.load(Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = events.send((play.clone(), Event::Started)).await;
        std::future::pending::<()>().await;
    };
    tokio::select! {
        res=async{tokio::try_join!(decode,send)}=>{res?;},
        _=report=>unreachable!()
    }
    Ok(())
}
