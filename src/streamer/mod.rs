//! The streaming daemon: a small, long-lived process (`trill --streamer`)
//! that holds the players' connections and serves their audio, so the main
//! server can restart (a deploy, a crash) without anyone hearing it.
//!
//! The streamer owns the SlimProto port. Each player's frames go to the main
//! server over a private Unix socket, stamped with when they arrived; what
//! the main server sends a player goes back the same way. Audio comes from
//! the streamer's own HTTP port: the main server registers each stream's
//! plan with it before telling the player to fetch it, so the decoding and
//! encoding workers are the streamer's children.
//!
//! While the main server is away, the streamer keeps the players going: it
//! answers them so they don't give up, remembers what they report, and when
//! the server comes back announces every player with the server's last
//! notes on it (`meta`) and what happened since, so the server carries on
//! with the stream that is playing instead of starting it again.
//!
//! Live inputs and shared internet buffers live in the main server's memory,
//! so those streams still come from the main server and stop with it.

pub mod daemon;
pub mod link;

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Bumped whenever the messages below change. A server and streamer of
/// different versions don't talk; `deploy.sh` restarts the streamer.
pub const PROTOCOL: u32 = 1;

/// This build, for the status page.
pub fn build() -> String {
    format!("{} ({})", env!("CARGO_PKG_VERSION"), PROTOCOL)
}

/// Biggest message accepted on the link.
const MAX_MESSAGE: usize = 16 << 20;

/// Nanoseconds on the monotonic clock (`CLOCK_MONOTONIC`, which `Instant`
/// uses on Linux): the same in both processes on one host.
pub fn mono_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// An `Instant` from a monotonic timestamp taken by either process.
pub fn instant_at(ns: u64) -> Instant {
    let now_ns = mono_ns();
    let now = Instant::now();
    if ns <= now_ns {
        now.checked_sub(Duration::from_nanos(now_ns - ns)).unwrap_or(now)
    } else {
        now + Duration::from_nanos(ns - now_ns)
    }
}

/// Bytes as hex in JSON.
mod hex {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        let mut out = String::with_capacity(b.len() * 2);
        for byte in b {
            out.push_str(&format!("{byte:02x}"));
        }
        s.serialize_str(&out)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        if !s.len().is_multiple_of(2) {
            return Err(serde::de::Error::custom("odd hex"));
        }
        (0..s.len()).step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(serde::de::Error::custom))
            .collect()
    }
}

/// A frame a player sent, as it arrived.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Frame {
    pub op: String,
    #[serde(with = "hex")]
    pub payload: Vec<u8>,
    /// When it arrived ([`mono_ns`]).
    pub at: u64,
}

/// A connected player, as the streamer announces it to a (re)connecting
/// main server.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Announce {
    pub conn: u64,
    pub ip: std::net::IpAddr,
    #[serde(with = "hex")]
    pub helo: Vec<u8>,
    /// The main server's last notes on this player (see [`ToStreamer::Meta`]).
    pub meta: Option<String>,
    /// The streams registered for it, oldest first.
    pub plans: Vec<(u32, crate::stream::Plan)>,
    /// What it reported while no main server was connected, oldest first.
    pub missed: Vec<Frame>,
}

/// Streamer to main server.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum FromStreamer {
    Hello {
        protocol: u32,
        build: String,
        /// The players' clock zero ([`mono_ns`]); see `Server::set_epoch`.
        epoch: u64,
        pid: u32,
        players: Vec<Announce>,
    },
    Connect { conn: u64, ip: std::net::IpAddr, #[serde(with = "hex")] helo: Vec<u8> },
    Frame { conn: u64, frame: Frame },
    Disconnect { conn: u64, reason: String },
    /// How busy the streamer is, now and then.
    Stats { players: usize, streams: usize },
}

/// Main server to streamer.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum ToStreamer {
    Hello { protocol: u32, build: String },
    /// Bytes for a player (whole SlimProto frames).
    Send { conn: u64, #[serde(with = "hex")] data: Vec<u8> },
    /// Drop a player's connection (refused, or kicked).
    Close { conn: u64 },
    /// A stream the player will ask for as `/stream.mp3?player=&seq=`.
    /// `native`: the session a native Trill player must name.
    Register { player: String, seq: u32, plan: crate::stream::Plan, native: Option<String> },
    /// The main server's notes on a player, handed back when it reconnects.
    Meta { player: String, meta: String },
}

pub async fn write_msg<W: AsyncWriteExt + Unpin, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    let mut buf = Vec::with_capacity(body.len() + 4);
    buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf).await
}

pub async fn read_msg<R: AsyncReadExt + Unpin, T: for<'de> Deserialize<'de>>(r: &mut R) -> std::io::Result<T> {
    let len = r.read_u32().await? as usize;
    if len > MAX_MESSAGE {
        return Err(std::io::Error::other("streamer message too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(std::io::Error::other)
}

/// While no main server is connected, which of a player's reports to keep
/// for it: everything that says something happened, and only the latest
/// routine status.
pub fn keep_missed(missed: &mut Vec<Frame>, frame: Frame) {
    const LIMIT: usize = 64;
    let routine = |f: &Frame| match f.op.as_str() {
        "STAT" => f.payload.get(..4) == Some(b"STMt"),
        "NSTA" => f.payload.get(4..8) == Some(b"STMt"),
        "NETW" | "NSYN" => true,
        _ => false,
    };
    // Button presses and the like mean nothing minutes later.
    if matches!(frame.op.as_str(), "IR  " | "BUTN" | "KNOB") {
        return;
    }
    if routine(&frame) {
        missed.retain(|f| !(f.op == frame.op && routine(f)));
    }
    missed.push(frame);
    if missed.len() > LIMIT {
        // Keep the first reports (what happened first) and the latest.
        missed.remove(LIMIT / 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(event: &[u8; 4], at: u64) -> Frame {
        let mut payload = event.to_vec();
        payload.resize(53, 0);
        Frame { op: "STAT".into(), payload, at }
    }

    #[tokio::test]
    async fn messages_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        let plan = crate::stream::Plan::FlacFrom { path: "/m/a.flac".into(), header_end: 42, offset: 9000 };
        write_msg(&mut a, &ToStreamer::Register { player: "aa:bb".into(), seq: 7, plan, native: None }).await.unwrap();
        write_msg(&mut a, &FromStreamer::Frame { conn: 3, frame: stat(b"STMs", 5) }).await.unwrap();
        match read_msg::<_, ToStreamer>(&mut b).await.unwrap() {
            ToStreamer::Register { player, seq: 7, plan: crate::stream::Plan::FlacFrom { offset: 9000, .. }, .. } => assert_eq!(player, "aa:bb"),
            other => panic!("{other:?}"),
        }
        match read_msg::<_, FromStreamer>(&mut b).await.unwrap() {
            FromStreamer::Frame { conn: 3, frame } => assert_eq!(frame, stat(b"STMs", 5)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn direct_plans_keep_their_type() {
        let plan = crate::stream::Plan::Direct { path: "/m/a.mp3".into(), mime: "audio/mpeg".into() };
        let back: crate::stream::Plan = serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert!(matches!(back, crate::stream::Plan::Direct { ref mime, .. } if mime == "audio/mpeg"));
        let pcm = crate::stream::Plan::Pcm { path: "/m/a.ape".into(), seek_ms: 1, out_rate: 44100, bits: 16, channels: 2, sound: None, flac: true };
        assert!(serde_json::to_string(&pcm).is_ok());
    }

    #[test]
    fn missed_reports_keep_events_and_the_latest_status() {
        let mut missed = vec![];
        keep_missed(&mut missed, stat(b"STMt", 1));
        keep_missed(&mut missed, stat(b"STMd", 2));
        keep_missed(&mut missed, stat(b"STMt", 3));
        keep_missed(&mut missed, stat(b"STMs", 4));
        keep_missed(&mut missed, stat(b"STMt", 5));
        keep_missed(&mut missed, Frame { op: "IR  ".into(), payload: vec![0; 10], at: 6 });
        let seen: Vec<(String, u64)> = missed.iter().map(|f| (String::from_utf8_lossy(&f.payload[..4]).into_owned(), f.at)).collect();
        assert_eq!(seen, [("STMd".into(), 2), ("STMs".into(), 4), ("STMt".into(), 5)]);
        for i in 0..200 {
            keep_missed(&mut missed, stat(b"STMd", 10 + i));
        }
        assert!(missed.len() <= 64);
        assert_eq!(missed[0].at, 2);
        assert_eq!(missed.last().unwrap().at, 209);
    }

    #[test]
    fn instants_cross_processes() {
        let ns = mono_ns();
        let at = instant_at(ns);
        assert!(at.elapsed() < Duration::from_millis(50));
        assert!(instant_at(ns.saturating_sub(2_000_000_000)).elapsed() >= Duration::from_millis(1990));
    }
}
