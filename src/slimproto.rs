//! SlimProto: the Squeezebox control protocol (TCP 3483) and UDP discovery.

use crate::core::CoreMsg;
use crate::server::Server;
use bytes::{BufMut, Bytes, BytesMut};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;

// ---------------------------------------------------------------- client -> server

#[derive(Debug, Clone, Default)]
pub struct Helo {
    pub device_id: u8,
    pub revision: u8,
    pub mac: String,
    pub uuid: Option<String>,
    pub bytes_received: u64,
    /// The player was already connected to a server (it lost the connection
    /// rather than booting): its outputs are still as they were.
    pub reconnect: bool,
    pub caps: Vec<String>,
    pub caps_kv: Vec<(String, String)>,
}

impl Helo {
    pub fn cap(&self, key: &str) -> Option<&str> {
        self.caps_kv.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Stat {
    pub event: [u8; 4],
    pub stream_buffer_size: u32,
    pub stream_buffer_fullness: u32,
    pub bytes_received: u64,
    pub signal_strength: u16,
    pub jiffies: u32,
    pub output_buffer_size: u32,
    pub output_buffer_fullness: u32,
    pub elapsed_seconds: u32,
    pub elapsed_ms: u32,
    pub server_timestamp: u32,
    pub error_code: u16,
}

impl Stat {
    pub fn event_str(&self) -> &str {
        std::str::from_utf8(&self.event).unwrap_or("????")
    }
}

/// Fields are kept for protocol completeness even where not yet acted on.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum ClientMsg {
    Helo(Helo),
    Stat(Stat),
    NativeStat { serial: u32, stat: Stat },
    NativeNetwork { buffered_ms: u32, target_ms: u32, throughput_kbps: u32, limit_kbps: u32, flags: u8 },
    NativeSync { seq: u32, jiffies: u32, position_ms: u32, output_ms: u32, flags: u8 },
    NativeEnd,
    /// The player is playing stream `seq` from its own copy of the file.
    NativeLocal { seq: u32 },
    Bye,
    Ir { code: u32 },
    Butn { button: u32 },
    Knob { position: i32 },
    Resp(String),
    Meta(Vec<u8>),
    Dsco(u8),
    Setd { id: u8, data: Vec<u8> },
    Unknown(String),
}

fn be32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).unwrap_or(0)
}
fn be16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map(|s| u16::from_be_bytes([s[0], s[1]])).unwrap_or(0)
}

pub fn fmt_mac(m: &[u8]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

pub fn parse_helo(p: &[u8]) -> Helo {
    let mut h = Helo { device_id: p.first().copied().unwrap_or(0), revision: p.get(1).copied().unwrap_or(0), ..Default::default() };
    h.mac = fmt_mac(p.get(2..8).unwrap_or(&[0; 6]));
    
    let caps_start = if p.len() >= 36 {
        let uuid = &p[8..24];
        if uuid.iter().any(|b| *b != 0) {
            h.uuid = Some(uuid.iter().map(|b| format!("{b:02x}")).collect());
        }
        h.reconnect = u16::from_be_bytes([p[24], p[25]]) & 0x4000 != 0;
        h.bytes_received = ((be32(p, 26) as u64) << 32) | be32(p, 30) as u64;
        36
    } else if p.len() >= 20 {
        h.reconnect = u16::from_be_bytes([p[8], p[9]]) & 0x4000 != 0;
        h.bytes_received = ((be32(p, 10) as u64) << 32) | be32(p, 14) as u64;
        20
    } else {
        p.len()
    };
    let caps = String::from_utf8_lossy(&p[caps_start.min(p.len())..]).to_string();
    for c in caps.split(',').map(|c| c.trim()).filter(|c| !c.is_empty()) {
        match c.split_once('=') {
            Some((k, v)) => h.caps_kv.push((k.to_string(), v.to_string())),
            None => h.caps.push(c.to_ascii_lowercase()),
        }
    }
    h
}

pub fn parse_stat(p: &[u8]) -> Stat {
    let mut s = Stat::default();
    if p.len() >= 4 {
        s.event.copy_from_slice(&p[0..4]);
    }
    s.stream_buffer_size = be32(p, 7);
    s.stream_buffer_fullness = be32(p, 11);
    s.bytes_received = ((be32(p, 15) as u64) << 32) | be32(p, 19) as u64;
    s.signal_strength = be16(p, 23);
    s.jiffies = be32(p, 25);
    s.output_buffer_size = be32(p, 29);
    s.output_buffer_fullness = be32(p, 33);
    s.elapsed_seconds = be32(p, 37);
    s.elapsed_ms = if p.len() >= 47 { be32(p, 43) } else { s.elapsed_seconds.saturating_mul(1000) };
    s.server_timestamp = be32(p, 47);
    s.error_code = be16(p, 51);
    s
}

pub fn parse_client(op: &[u8; 4], p: &[u8]) -> ClientMsg {
    match op {
        b"HELO" => ClientMsg::Helo(parse_helo(p)),
        b"STAT" => ClientMsg::Stat(parse_stat(p)),
        b"NSTA" if p.len() == 57 => ClientMsg::NativeStat { serial: be32(p, 0), stat: parse_stat(&p[4..]) },
        b"NETW" if p.len() == 17 => ClientMsg::NativeNetwork {
            buffered_ms: be32(p, 0), target_ms: be32(p, 4),
            throughput_kbps: be32(p, 8), limit_kbps: be32(p, 12), flags: p[16],
        },
        b"NSYN" if p.len() == 17 => ClientMsg::NativeSync {
            seq: be32(p, 0), jiffies: be32(p, 4), position_ms: be32(p, 8), output_ms: be32(p, 12), flags: p[16],
        },
        b"NEND" => ClientMsg::NativeEnd,
        b"NLOC" if p.len() == 4 => ClientMsg::NativeLocal { seq: be32(p, 0) },
        b"BYE!" => ClientMsg::Bye,
        b"IR  " => ClientMsg::Ir { code: be32(p, 6) },
        b"BUTN" => ClientMsg::Butn { button: be32(p, 4) },
        b"KNOB" => {
            let raw = be32(p, 4);
            let magnitude = (raw & 0x7fff_ffff) as i32;
            ClientMsg::Knob { position: if raw >> 31 == 0 { magnitude } else { -magnitude } }
        }
        b"RESP" => ClientMsg::Resp(String::from_utf8_lossy(p).to_string()),
        b"META" => ClientMsg::Meta(p.to_vec()),
        b"DSCO" => ClientMsg::Dsco(p.first().copied().unwrap_or(0)),
        b"SETD" => ClientMsg::Setd { id: p.first().copied().unwrap_or(0), data: p.get(1..).unwrap_or(&[]).to_vec() },
        _ => ClientMsg::Unknown(String::from_utf8_lossy(op).to_string()),
    }
}

// ---------------------------------------------------------------- server -> client

pub fn frame(op: &[u8; 4], payload: &[u8]) -> Bytes {
    let mut b = BytesMut::with_capacity(6 + payload.len());
    b.put_u16((4 + payload.len()) as u16);
    b.put_slice(op);
    b.put_slice(payload);
    b.freeze()
}

/// Audio format parameters of a `strm s` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StrmFormat {
    pub format: u8,
    pub sample_size: u8,
    pub sample_rate: u8,
    pub channels: u8,
    pub endian: u8,
}

impl StrmFormat {
    pub const fn auto(format: u8) -> Self {
        StrmFormat { format, sample_size: b'?', sample_rate: b'?', channels: b'?', endian: b'?' }
    }
    pub fn pcm(rate: u32, bits: u8, channels: u8) -> Self {
        StrmFormat {
            format: b'p',
            sample_size: match bits {
                8 => b'0',
                16 => b'1',
                24 => b'2',
                _ => b'3',
            },
            sample_rate: pcm_rate_code(rate),
            channels: if channels == 1 { b'1' } else { b'2' },
            endian: b'1',
        }
    }
}

pub fn pcm_rate_code(rate: u32) -> u8 {
    match rate {
        11025 => b'0',
        22050 => b'1',
        32000 => b'2',
        44100 => b'3',
        48000 => b'4',
        8000 => b'5',
        12000 => b'6',
        16000 => b'7',
        24000 => b'8',
        96000 => b'9',
        88200 => b':',
        176400 => b';',
        192000 => b'<',
        352800 => b'=',
        384000 => b'>',
        _ => b'?',
    }
}

#[derive(Debug, Clone)]
pub struct Strm {
    pub command: u8,
    pub autostart: u8,
    pub fmt: StrmFormat,
    pub threshold_kb: u8,
    pub spdif: u8,
    pub trans_period: u8,
    pub trans_type: u8,
    pub flags: u8,
    pub output_threshold: u8,
    /// replay gain (16.16) for `s`; interval/jiffies for `p`/`a`/`u`/`t`.
    pub param: u32,
    pub port: u16,
    pub ip: u32,
    pub request: String,
}

impl Strm {
    pub fn simple(command: u8, param: u32) -> Self {
        Strm {
            command,
            autostart: b'0',
            fmt: StrmFormat::auto(b'm'),
            threshold_kb: 0,
            spdif: b'0',
            trans_period: 0,
            trans_type: b'0',
            flags: 0,
            output_threshold: 0,
            param,
            port: 0,
            ip: 0,
            request: String::new(),
        }
    }
    pub fn encode(&self) -> Bytes {
        let mut b = BytesMut::with_capacity(24 + self.request.len());
        b.put_u8(self.command);
        b.put_u8(self.autostart);
        b.put_u8(self.fmt.format);
        b.put_u8(self.fmt.sample_size);
        b.put_u8(self.fmt.sample_rate);
        b.put_u8(self.fmt.channels);
        b.put_u8(self.fmt.endian);
        b.put_u8(self.threshold_kb);
        b.put_u8(self.spdif);
        b.put_u8(self.trans_period);
        b.put_u8(self.trans_type);
        b.put_u8(self.flags);
        b.put_u8(self.output_threshold);
        b.put_u8(0);
        b.put_u32(self.param);
        b.put_u16(self.port);
        b.put_u32(self.ip);
        b.put_slice(self.request.as_bytes());
        frame(b"strm", &b)
    }
}

/// Convert a 0..100 volume to a 16.16 fixed gain using the LMS dB curve
/// (-50 dB .. 0 dB linear in dB, 0 = mute).
pub fn volume_to_gain(vol: u8) -> u32 {
    if vol == 0 {
        return 0;
    }
    let db = (50.0 / 101.0) * (vol as f64 - 100.0);
    let mult = 10f64.powf(db / 20.0);
    if (-30.0..=0.0).contains(&db) {
        ((mult * 256.0 + 0.5) as u32) << 8
    } else {
        (mult * 65536.0 + 0.5) as u32
    }
}

/// Volume, the same gain on both channels. A balance is applied in Trill's
/// own DSP: a squeezelite on a mono or joined hardware mixer writes both
/// gains to one control, so separate left and right gains can't be trusted.
pub fn audg(vol: u8, digital_volume: bool) -> Bytes {
    let g = volume_to_gain(vol);
    let old = (vol as u32 * 128) / 100;
    let mut b = BytesMut::with_capacity(18);
    b.put_u32(old);
    b.put_u32(old);
    b.put_u8(digital_volume as u8);
    b.put_u8(255);
    b.put_u32(g);
    b.put_u32(g);
    frame(b"audg", &b)
}

/// A sound for a player that can play one over its music (`TrillSounds=1`),
/// sent whole. `slimproto-player/src/sound.rs` describes it. The samples are
/// framed apart, as they're the same for every player.
pub fn sound_head(rate: u32, samples: usize, volume: u8, duck: f32, lead_ms: u16) -> Bytes {
    let mut b = BytesMut::with_capacity(19);
    b.put_u8(b's');
    b.put_u32(rate);
    b.put_u32(samples as u32);
    b.put_u32(volume_to_gain(volume));
    b.put_u32((duck * 65_536.0) as u32);
    b.put_u16(lead_ms);
    frame(b"trls", &b)
}

pub fn sound_data(samples: &[f32]) -> Vec<Bytes> {
    samples.chunks(30_000).map(|part| {
        let mut b = Vec::with_capacity(1 + part.len() * 2);
        b.push(b'd');
        b.extend(part.iter().flat_map(|s| ((s * 32_767.0) as i16).to_be_bytes()));
        frame(b"trls", &b)
    }).collect()
}

pub fn sound_stop() -> Bytes {
    frame(b"trls", b"q")
}

pub fn aude(enable: bool) -> Bytes {
    frame(b"aude", &[enable as u8, enable as u8])
}

pub fn setd_query(id: u8) -> Bytes {
    frame(b"setd", &[id])
}

pub fn setd_name(name: &str) -> Bytes {
    let mut v = vec![0u8];
    v.extend_from_slice(name.as_bytes());
    v.push(0);
    frame(b"setd", &v)
}

pub fn vers(v: &str) -> Bytes {
    frame(b"vers", v.as_bytes())
}

// ---------------------------------------------------------------- networking

pub async fn run_tcp(server: Arc<Server>, port: u16) -> std::io::Result<()> {
    let listener = TcpListener::bind((server.cfg.network.bind, port)).await?;
    tracing::info!("slimproto listening on {}", listener.local_addr()?);
    let mut next_conn: u64 = 1;
    loop {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);
        let (sock, peer) = listener.accept().await?;
        let Ok(slot) = SLOTS.try_acquire() else { continue };
        if !server.ip_allowed(peer.ip()) {
            tracing::info!("refused player connection from {peer}: network not allowed");
            continue;
        }
        let _ = sock.set_nodelay(true);
        let conn_id = next_conn;
        next_conn += 1;
        let server = server.clone();
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(e) = handle_conn(server, sock, peer, conn_id).await {
                tracing::debug!("slimproto conn {peer} ended: {e}");
            }
        });
    }
}

async fn handle_conn(server: Arc<Server>, sock: tokio::net::TcpStream, peer: SocketAddr, conn_id: u64) -> std::io::Result<()> {
    let (mut rd, mut wr) = sock.into_split();
    let (tx, mut rx) = mpsc::channel::<Bytes>(256);
    let writer = tokio::spawn(async move {
        while let Some(b) = rx.recv().await {
            if wr.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let mut mac: Option<String> = None;
    let mut hdr = [0u8; 8];
    let result: std::io::Result<()> = async {
        loop {
            let read = tokio::time::timeout(std::time::Duration::from_secs(60), rd.read_exact(&mut hdr)).await;
            match read {
                Err(_) => return Err(std::io::Error::other("idle timeout")),
                Ok(r) => {
                    r?;
                }
            }
            let at = Instant::now();
            let op: [u8; 4] = hdr[0..4].try_into().unwrap();
            let len = u32::from_be_bytes(hdr[4..8].try_into().unwrap()) as usize;
            if len > 1 << 20 {
                return Err(std::io::Error::other("frame too large"));
            }
            let mut payload = vec![0u8; len];
            if &op == b"HELO" && (mac.is_some() || !(8..=16384).contains(&len)) {
                return Err(std::io::Error::other("invalid player greeting"));
            }
            tokio::time::timeout(std::time::Duration::from_secs(30), rd.read_exact(&mut payload)).await
                .map_err(|_| std::io::Error::other("payload timeout"))??;
            let msg = parse_client(&op, &payload);
            match (&msg, &mac) {
                (ClientMsg::Helo(h), _) => {
                    let model = h.cap("Model").unwrap_or("squeezebox").to_string();
                    if !server.admit_player(&h.mac, &model, peer.ip()) {
                        return Err(std::io::Error::other("player not approved"));
                    }
                    mac = Some(h.mac.clone());
                    tracing::info!("player {} connected from {peer} (device {}, rev {}, {}, caps {})", h.mac, h.device_id, h.revision, if h.reconnect { "reconnecting" } else { "fresh start" }, h.caps.join(","));
                    server.core(CoreMsg::Connect { helo: h.clone(), conn_id, tx: tx.clone(), ip: peer.ip() });
                }
                (ClientMsg::Bye, _) => break,
                (_, Some(m)) => server.core(CoreMsg::Slim { mac: m.clone(), conn_id, msg, at }),
                (_, None) => tracing::debug!("message before HELO from {peer}"),
            }
        }
        Ok(())
    }
    .await;
    if let Some(m) = mac {
        let reason = match &result {
            Ok(()) => "Player sent BYE".into(),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => "Player closed the connection".into(),
            Err(error) => error.to_string(),
        };
        server.core(CoreMsg::Disconnect { mac: m, conn_id, reason });
    }
    writer.abort();
    result
}

pub fn local_ip_for(peer: SocketAddr) -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(peer).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

fn shared_udp(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let s = socket2::Socket::new(socket2::Domain::for_address(addr), socket2::Type::DGRAM, None)?;
    s.set_reuse_address(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    UdpSocket::from_std(s.into())
}

pub async fn run_discovery(server: Arc<Server>, port: u16) -> std::io::Result<()> {
    let sock = Arc::new(shared_udp(SocketAddr::new(server.cfg.network.bind, port))?);
    tracing::info!("discovery listening on udp {}", sock.local_addr()?);
    // With an advertised address, replies go out from it (players connect to
    // whatever address answered), and requests sent to it arrive there.
    let adv = match server.cfg.network.advertise {
        Some(ip) if server.cfg.network.bind.is_unspecified() => match shared_udp(SocketAddr::new(ip, port)) {
            Ok(s) => {
                tracing::info!("discovery replies come from {ip}");
                Some(Arc::new(s))
            }
            Err(e) => {
                tracing::warn!("can't use the advertised address {ip} for discovery ({e}); is it on this computer?");
                None
            }
        },
        _ => None,
    };
    if let Some(a) = adv.clone() {
        let (server, reply) = (server.clone(), a.clone());
        tokio::spawn(async move {
            let _ = discovery_loop(server, a, reply).await;
        });
    }
    let reply = adv.unwrap_or_else(|| sock.clone());
    discovery_loop(server, sock, reply).await
}

async fn discovery_loop(server: Arc<Server>, sock: Arc<UdpSocket>, reply: Arc<UdpSocket>) -> std::io::Result<()> {
    let mut buf = [0u8; 1500];
    loop {
        let (n, peer) = sock.recv_from(&mut buf).await?;
        let req = &buf[..n];
        if !server.ip_allowed(peer.ip()) {
            continue;
        }
        let resp = discovery_response(&server, req, peer);
        tracing::debug!(target: "wire", "{peer} discovery {:?} -> {:?}", String::from_utf8_lossy(req), resp.as_ref().map(|r| String::from_utf8_lossy(r).to_string()));
        if let Some(resp) = resp {
            let _ = reply.send_to(&resp, peer).await;
        }
    }
}

/// The tags a TLV discovery request asks for. The last one may come without
/// its length byte (Home Assistant ends with a bare `VERS`); LMS answers it.
pub(crate) fn discovery_tags(body: &[u8]) -> Vec<[u8; 4]> {
    let mut tags = Vec::new();
    let mut i = 0;
    while let Some(tag) = body.get(i..i + 4) {
        tags.push(tag.try_into().unwrap());
        i += 5 + body.get(i + 4).copied().unwrap_or(0) as usize;
    }
    tags
}

pub fn discovery_response(server: &Server, req: &[u8], peer: SocketAddr) -> Option<Vec<u8>> {
    match req.first()? {
        b'e' => {
            let mut out = vec![b'E'];
            for tag in discovery_tags(&req[1..]) {
                let val: Option<String> = match &tag {
                    b"NAME" => Some(server.cfg.name.clone()),
                    b"JSON" => Some(server.cfg.network.http_port.to_string()),
                    b"VERS" => Some(crate::LMS_VERSION.to_string()),
                    b"UUID" => Some(server.uuid.clone()),
                    b"IPAD" => server.cfg.network.advertise.or_else(|| local_ip_for(peer)).map(|ip| ip.to_string()),
                    _ => None,
                };
                if let Some(v) = val {
                    let v = &v.as_bytes()[..v.len().min(255)];
                    out.extend_from_slice(&tag);
                    out.push(v.len() as u8);
                    out.extend_from_slice(v);
                }
            }
            Some(out)
        }
        b'd' => {
            let mut out = vec![b'D'];
            let mut name = server.cfg.name.as_bytes().to_vec();
            name.resize(17, 0);
            out.extend_from_slice(&name);
            Some(out)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helo_squeezelite() {
        let mut p = vec![12u8, 0, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        p.extend_from_slice(&[0u8; 16]);
        p.extend_from_slice(&[0, 0]);
        p.extend_from_slice(&[0u8; 8]);
        p.extend_from_slice(b"en");
        p.extend_from_slice(b"Model=squeezelite,ModelName=SqueezeLite,MaxSampleRate=192000,flc,pcm,mp3");
        let h = parse_helo(&p);
        assert_eq!(h.mac, "aa:bb:cc:dd:ee:ff");
        assert_eq!(h.cap("MaxSampleRate"), Some("192000"));
        assert_eq!(h.caps, vec!["flc", "pcm", "mp3"]);
    }
    #[test]
    fn discovery_request_tags() {
        // Home Assistant's request: the last tag has no length byte.
        assert_eq!(discovery_tags(b"IPAD\0NAME\0JSON\0UUID\0VERS"), [*b"IPAD", *b"NAME", *b"JSON", *b"UUID", *b"VERS"]);
        // A SqueezePlay request, with a value on one tag.
        assert_eq!(discovery_tags(b"IPAD\0JVID\x06abcdefNAME\0"), [*b"IPAD", *b"JVID", *b"NAME"]);
        assert!(discovery_tags(b"").is_empty());
    }
    #[test]
    fn strm_len() {
        let s = Strm::simple(b't', 1234).encode();
        assert_eq!(s.len(), 2 + 4 + 24);
        assert_eq!(&s[2..6], b"strm");
    }
    #[test]
    fn gain() {
        assert_eq!(volume_to_gain(100), 65536);
        assert_eq!(volume_to_gain(0), 0);
        assert!(volume_to_gain(50) < 65536 / 4);
    }
}
