//! Trill relay: lets Trill apps reach a Trill server that has no public
//! address (CGNAT, no port forwarding), through a machine that has one.
//!
//! The home server keeps one connection open to the relay ("home"), plus a
//! couple of spare connections ready for clients. When an app connects and
//! names the server, the relay joins it to a spare and asks home for another.
//! From then on the relay only copies bytes: the app and the server talk TLS
//! to each other, end to end, so the relay can't read or change anything.
//!
//! The relay is also a front door: an app must prove it's a device paired
//! with that server before anything is forwarded. Each paired device has a
//! door key, which the home server gives the relay (and only the relay) over
//! its connection; the app sends an HMAC of the moment it connects under that
//! key. Anything else is dropped without a word, so strangers never reach the
//! home server, can't use up its connections, and can't tell what's here.
//! The door key opens only the relay: getting into Trill still takes the
//! device's own token, inside the TLS the relay can't read.
//!
//! One TCP port, line-based greetings (each ends with `\n`):
//!   home:    `TRILL-HOME 1 <server> <token>`  -> `OK`, then `MORE` / `PING`;
//!            home sends `KEYS <device>:<key hex>,...` whenever its devices change
//!   spare:   `TRILL-SPARE 1 <server> <token>` -> held until a client needs it
//!   client:  `TRILL-CLIENT 2 <server> <device> <unix time> <nonce> <proof>`
//!            proof = hex HMAC-SHA256(door key, "trill-relay|server|device|time|nonce")
//!            -> `OK` once joined, `ERR offline` / `ERR busy`, or silence
//!
//! Servers are listed in a file: one `<server> <token>` per line.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

const GREETING_TIMEOUT: Duration = Duration::from_secs(10);
const SPARE_WAIT: Duration = Duration::from_secs(8);
// One KEYS line can contain up to 65,535 (id, SHA-256 key) pairs.
const CONTROL_LIMIT: u64 = 5 << 20;
const MAX_WAITING: usize = 32;
const MAX_SPARES: usize = 4;

#[derive(Default)]
struct Home {
    /// Each paired device's door key.
    doors: HashMap<String, Vec<u8>>,
    /// Tells the home connection to open more spares.
    more: Option<mpsc::Sender<()>>,
    spares: VecDeque<TcpStream>,
    /// Clients waiting for a spare.
    waiting: VecDeque<oneshot::Sender<TcpStream>>,
}

impl Home {
    /// Apply an entire registration snapshot from the current control channel.
    /// A malformed update clears access rather than retaining a partial list.
    fn update(&mut self, sender: &mpsc::Sender<()>, list: &str) {
        if !self.more.as_ref().is_some_and(|m| m.same_channel(sender)) { return; }
        let doors = parse_doors(list).unwrap_or_default();
        if doors != self.doors {
            // Waiting clients proved possession against the previous key set.
            self.waiting.clear();
            self.doors = doors;
        }
    }
}

fn parse_doors(list: &str) -> Option<HashMap<String, Vec<u8>>> {
    let mut doors = HashMap::new();
    if !list.is_empty() {
        for entry in list.split(',') {
            let (device, key) = entry.split_once(':')?;
            let id = device.parse::<u16>().ok()?;
            if id == 0 || id.to_string() != device || key.len() != 64 { return None; }
            if doors.insert(device.to_owned(), unhex(key)?).is_some() { return None; }
        }
    }
    Some(doors)
}

struct Relay {
    tokens: Mutex<(std::time::Instant, HashMap<String, String>)>,
    tokens_path: String,
    homes: Mutex<HashMap<String, Home>>,
    /// Proofs seen recently, so one can't be replayed.
    seen: Mutex<HashMap<String, std::time::Instant>>,
    /// Failed attempts by address, to shut out guessing.
    failures: Mutex<HashMap<std::net::IpAddr, (u32, std::time::Instant)>>,
}

const PROOF_WINDOW: u64 = 120;
const MAX_FAILURES: u32 = 20;
const FAILURE_WINDOW: Duration = Duration::from_secs(600);

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(message).finalize();
    Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize().into()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn log(msg: impl AsRef<str>) {
    eprintln!("{}", msg.as_ref());
}

fn load_tokens(path: &str) -> std::io::Result<HashMap<String, String>> {
    Ok(std::fs::read_to_string(path)?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(char::is_whitespace).map(|(s, t)| (s.to_string(), t.trim().to_string())))
        .collect())
}

/// Compare without leaking how much matched through timing.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Relay {
    fn shut_out(&self, ip: std::net::IpAddr) -> bool {
        let mut f = self.failures.lock().unwrap();
        if f.get(&ip).is_some_and(|(_, since)| since.elapsed() >= FAILURE_WINDOW) {
            f.remove(&ip);
        }
        f.get(&ip).is_some_and(|(n, _)| *n >= MAX_FAILURES)
    }

    fn failed(&self, ip: std::net::IpAddr) {
        let mut f = self.failures.lock().unwrap();
        if f.len() >= 8192 && !f.contains_key(&ip) {
            // Evict in batches even under an IPv6 source-address flood.
            f.retain(|_, (_, since)| since.elapsed() < FAILURE_WINDOW);
            if f.len() >= 8192 { f.clear(); }
        }
        let entry = f.entry(ip).or_insert((0, std::time::Instant::now()));
        if entry.1.elapsed() >= FAILURE_WINDOW { *entry = (0, std::time::Instant::now()); }
        entry.0 = entry.0.saturating_add(1);
    }

    /// Is this a fresh proof from a device the server has paired?
    fn admit(&self, server: &str, device: &str, time: &str, nonce: &str, proof: &str) -> bool {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let Ok(at) = time.parse::<u64>() else { return false };
        if now.abs_diff(at) > PROOF_WINDOW || !(16..=64).contains(&nonce.len()) || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let Some(key) = self.homes.lock().unwrap().get(server).and_then(|h| h.doors.get(device).cloned()) else { return false };
        let Some(proof) = unhex(proof) else { return false };
        let expected = hmac_sha256(&key, format!("trill-relay|{server}|{device}|{time}|{nonce}").as_bytes());
        if proof.len() != 32 || proof.iter().zip(expected.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0 {
            return false;
        }
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|_, at| at.elapsed() < Duration::from_secs(PROOF_WINDOW * 2 + 10));
        if seen.len() >= 8192 { return false; }
        if let std::collections::hash_map::Entry::Vacant(entry) = seen.entry(format!("{server}|{device}|{nonce}")) {
            entry.insert(std::time::Instant::now());
            true
        } else {
            false
        }
    }

    fn allowed(&self, server: &str, token: &str) -> bool {
        // Bound disk reads even under a flood of unknown names. Refresh known
        // tokens too, so a removed credential stops admitting new connections.
        let mut cache = self.tokens.lock().unwrap();
        if cache.0.elapsed() >= Duration::from_secs(5) {
            *cache = (std::time::Instant::now(), load_tokens(&self.tokens_path).unwrap_or_default());
        }
        cache.1.get(server).is_some_and(|t| same(t, token))
    }
}

/// Read one greeting line (at most 512 bytes), keeping any bytes after it.
async fn greeting(stream: TcpStream) -> std::io::Result<(String, BufReader<TcpStream>)> {
    let mut reader = BufReader::with_capacity(512, stream);
    let mut line = String::new();
    let n = tokio::time::timeout(GREETING_TIMEOUT, (&mut reader).take(512).read_line(&mut line))
        .await
        .map_err(|_| std::io::Error::other("greeting timed out"))??;
    if n == 0 || !line.ends_with('\n') {
        return Err(std::io::Error::other("no greeting"));
    }
    Ok((line.trim().to_string(), reader))
}

async fn handle(relay: Arc<Relay>, stream: TcpStream, peer: std::net::SocketAddr) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let (line, reader) = greeting(stream).await?;
    let words: Vec<&str> = line.split(' ').collect();
    match words.as_slice() {
        ["TRILL-HOME", "1", server, token] => {
            if !relay.allowed(server, token) {
                relay.failed(peer.ip());
                log(format!("{peer}: refused home"));
                return Ok(());
            }
            home(relay, server.to_string(), reader, peer).await
        }
        ["TRILL-SPARE", "1", server, token] => {
            if !relay.allowed(server, token) {
                relay.failed(peer.ip());
                return Ok(());
            }
            let mut stream = reader.into_inner();
            let mut homes = relay.homes.lock().unwrap();
            let Some(h) = homes.get_mut(*server) else { return Ok(()) };
            // Hand it straight to a waiting client, else keep it.
            while let Some(client) = h.waiting.pop_front() {
                match client.send(stream) {
                    Ok(()) => {
                        if let Some(m) = &h.more { let _ = m.try_send(()); }
                        return Ok(());
                    }
                    Err(s) => stream = s,
                }
            }
            if h.spares.len() < MAX_SPARES {
                h.spares.push_back(stream);
            }
            Ok(())
        }
        // An address that keeps failing is shut out, except the home server
        // itself with its valid token: under CGNAT a neighbour shares its address.
        ["TRILL-CLIENT", "2", server, device, time, nonce, proof] => {
            if relay.shut_out(peer.ip()) || !relay.admit(server, device, time, nonce, proof) {
                // Say nothing: a stranger learns nothing about what's here.
                // Before Trill has connected since the relay started, its
                // keys aren't known yet, so its own devices can't count against it.
                if relay.homes.lock().unwrap().contains_key(*server) {
                    relay.failed(peer.ip());
                }
                return Ok(());
            }
            client(relay, server.to_string(), reader, peer).await
        }
        _ => {
            relay.failed(peer.ip());
            Ok(())
        }
    }
}

/// The home server's control connection: asks for spares, checks it's alive.
async fn home(relay: Arc<Relay>, server: String, reader: BufReader<TcpStream>, peer: std::net::SocketAddr) -> std::io::Result<()> {
    let mut stream = reader.into_inner();
    stream.write_all(b"OK\n").await?;
    let (tx, mut rx) = mpsc::channel(MAX_WAITING);
    {
        let mut homes = relay.homes.lock().unwrap();
        let h = homes.entry(server.clone()).or_default();
        h.waiting.clear();
        h.doors.clear();
        h.more = Some(tx.clone());
        h.spares.clear();
    }
    log(format!("{peer}: home connected for {server}"));
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).take(CONTROL_LIMIT).lines();
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    let mut last_seen = tokio::time::Instant::now();
    let result = loop {
        tokio::select! {
            _ = ping.tick() => {
                if !relay.homes.lock().unwrap().get(&server).and_then(|h| h.more.as_ref()).is_some_and(|m| m.same_channel(&tx)) {
                    break Ok(());
                }
                if last_seen.elapsed() > Duration::from_secs(80) { break Ok(()); }
                if let Err(e) = write.write_all(b"PING\n").await { break Err(e); }
            }
            Some(()) = rx.recv() => {
                if let Err(e) = write.write_all(b"MORE\n").await { break Err(e); }
            }
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    if lines.get_mut().limit() == 0 { break Err(std::io::Error::other("control line too long")); }
                    lines.get_mut().set_limit(CONTROL_LIMIT);
                    last_seen = tokio::time::Instant::now();
                    if let Some(list) = line.strip_prefix("KEYS ")
                        && let Some(h) = relay.homes.lock().unwrap().get_mut(&server)
                    {
                        h.update(&tx, list);
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        }
    };
    let mut homes = relay.homes.lock().unwrap();
    if let Some(h) = homes.get_mut(&server)
        && h.more.as_ref().is_some_and(|m| m.same_channel(&tx))
    {
        // Keep the door keys: a paired device knocking while Trill restarts
        // is told it's offline, not taken for a stranger (and locked out).
        h.more = None;
        h.spares.clear();
        h.waiting.clear();
    }
    log(format!("{peer}: home for {server} went away"));
    result
}

async fn client(relay: Arc<Relay>, server: String, reader: BufReader<TcpStream>, peer: std::net::SocketAddr) -> std::io::Result<()> {
    let leftover = reader.buffer().to_vec();
    let mut stream = reader.into_inner();
    let spare = {
        let mut homes = relay.homes.lock().unwrap();
        match homes.get_mut(&server) {
            None => None,
            Some(h) if h.more.is_none() => None,
            Some(h) => {
                h.waiting.retain(|w| !w.is_closed());
                if h.waiting.len() < MAX_WAITING && let Some(m) = &h.more { let _ = m.try_send(()); }
                match h.spares.pop_front() {
                    None if h.waiting.len() >= MAX_WAITING => None,
                    Some(s) => Some(Ok(s)),
                    None => {
                        let (tx, rx) = oneshot::channel();
                        h.waiting.push_back(tx);
                        Some(Err(rx))
                    }
                }
            }
        }
    };
    let mut home = match spare {
        None => {
            stream.write_all(b"ERR offline\n").await?;
            return Ok(());
        }
        Some(Ok(s)) => s,
        Some(Err(rx)) => match tokio::time::timeout(SPARE_WAIT, rx).await {
            Ok(Ok(s)) => s,
            _ => {
                stream.write_all(b"ERR busy\n").await?;
                return Ok(());
            }
        },
    };
    home.set_nodelay(true)?;
    stream.write_all(b"OK\n").await?;
    if !leftover.is_empty() {
        home.write_all(&leftover).await?;
    }
    let _ = peer;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut home).await;
    Ok(())
}

#[tokio::main]
async fn main() {
    let mut listen = "0.0.0.0:7443".to_string();
    let mut servers = "/etc/trill-relay/servers".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" | "-l" => listen = args.next().expect("--listen needs an address"),
            "--servers" | "-s" => servers = args.next().expect("--servers needs a file"),
            "--version" | "-V" => { println!("trill-relay {}", env!("CARGO_PKG_VERSION")); return; }
            _ => {
                eprintln!("usage: trill-relay [--listen 0.0.0.0:7443] [--servers /etc/trill-relay/servers]");
                std::process::exit(2);
            }
        }
    }
    let tokens = load_tokens(&servers).unwrap_or_else(|e| {
        log(format!("can't read {servers}: {e} (starting with no servers)"));
        HashMap::new()
    });
    let relay = Arc::new(Relay {
        tokens: Mutex::new((std::time::Instant::now(), tokens)), tokens_path: servers, homes: Mutex::new(HashMap::new()),
        seen: Mutex::new(HashMap::new()), failures: Mutex::new(HashMap::new()),
    });
    let listener = TcpListener::bind(&listen).await.unwrap_or_else(|e| {
        log(format!("can't listen on {listen}: {e}"));
        std::process::exit(1);
    });
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(512);
    log(format!("trill-relay {} listening on {listen}", env!("CARGO_PKG_VERSION")));
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { tokio::time::sleep(Duration::from_millis(100)).await; continue };
                let Ok(slot) = SLOTS.try_acquire() else { continue };
                let relay = relay.clone();
                tokio::spawn(async move { let _slot = slot; let _ = handle(relay, stream, peer).await; });
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_and_expired_proofs_are_refused() {
        let mut home = Home::default();
        let key = vec![7; 32];
        home.doors.insert("1".into(), key.clone());
        let relay = Relay {
            tokens: Mutex::new((std::time::Instant::now(), HashMap::new())), tokens_path: String::new(),
            homes: Mutex::new(HashMap::from([("house".into(), home)])),
            seen: Mutex::default(), failures: Mutex::default(),
        };
        let nonce = "0123456789abcdef";
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs().to_string();
        let proof = |t: &str| hmac_sha256(&key, format!("trill-relay|house|1|{t}|{nonce}").as_bytes())
            .iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert!(!relay.admit("house", "1", "0", nonce, &proof("0")));
        let valid = proof(&now);
        std::thread::scope(|scope| {
            let attempts: Vec<_> = (0..8).map(|_| scope.spawn(|| relay.admit("house", "1", &now, nonce, &valid))).collect();
            let successes = attempts.into_iter().map(|t| t.join().unwrap()).filter(|ok| *ok).count();
            assert_eq!(successes, 1);
        });
        assert!(!relay.admit("house", "1", &now, nonce, &proof(&now)));
    }

    #[test]
    fn control_replacement_and_revocation() {
        let (old, _rx) = mpsc::channel(1);
        let (current, _rx2) = mpsc::channel(1);
        let mut h = Home { more: Some(current.clone()), ..Home::default() };
        let keys = format!("1:{}", "be".repeat(32));
        h.update(&current, &keys);
        let (wait, mut pending) = oneshot::channel();
        h.waiting.push_back(wait);
        h.update(&old, "");
        assert!(h.doors.contains_key("1"));
        h.update(&current, &keys);
        assert_eq!(h.waiting.len(), 1);
        h.update(&current, "");
        assert!(matches!(pending.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
        h.update(&old, &keys);
        assert!(h.doors.is_empty());
        for bad in ["1:00", "1:", "2:é", "70000:00", &format!("{keys},{keys}"), &format!("{keys},2:garbage")] {
            h.update(&current, &keys);
            h.update(&current, bad);
            assert!(h.doors.is_empty());
        }
    }

    #[test]
    fn hmac_matches_rfc4231() {
        // RFC 4231 test case 2.
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }
}
