//! Trill relay: lets Trill apps reach a Trill server that has no public
//! address (CGNAT, no port forwarding), through a machine that has one.
//!
//! The home server keeps one connection open to the relay ("home"), plus a
//! couple of spare connections ready for clients. When an app connects and
//! names the server, the relay joins it to a spare and asks home for another.
//! From then on the relay only copies bytes: the app and the server talk TLS
//! to each other, end to end, so the relay can't read or change anything.
//!
//! One TCP port, line-based greetings (each ends with `\n`):
//!   home:    `TRILL-HOME 1 <server> <token>`  -> `OK`, then `MORE` / `PING`
//!   spare:   `TRILL-SPARE 1 <server> <token>` -> held until a client needs it
//!   client:  `TRILL-CLIENT 1 <server>`        -> `OK` once joined, or `ERR <why>`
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
const MAX_SPARES: usize = 4;

#[derive(Default)]
struct Home {
    /// Tells the home connection to open more spares.
    more: Option<mpsc::UnboundedSender<()>>,
    spares: VecDeque<TcpStream>,
    /// Clients waiting for a spare.
    waiting: VecDeque<oneshot::Sender<TcpStream>>,
}

struct Relay {
    tokens: Mutex<HashMap<String, String>>,
    tokens_path: String,
    homes: Mutex<HashMap<String, Home>>,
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
    fn allowed(&self, server: &str, token: &str) -> bool {
        // Re-read the list when a server isn't known, so adding one needs no restart.
        let known = self.tokens.lock().unwrap().get(server).cloned();
        let expected = known.or_else(|| {
            let fresh = load_tokens(&self.tokens_path).ok()?;
            let t = fresh.get(server).cloned();
            *self.tokens.lock().unwrap() = fresh;
            t
        });
        expected.is_some_and(|t| same(&t, token))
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
    let (line, mut reader) = greeting(stream).await?;
    let words: Vec<&str> = line.split(' ').collect();
    match words.as_slice() {
        ["TRILL-HOME", "1", server, token] => {
            if !relay.allowed(server, token) {
                reader.get_mut().write_all(b"ERR unknown server\n").await?;
                log(format!("{peer}: refused home for {server}"));
                return Ok(());
            }
            home(relay, server.to_string(), reader, peer).await
        }
        ["TRILL-SPARE", "1", server, token] => {
            if !relay.allowed(server, token) {
                return Ok(());
            }
            let mut stream = reader.into_inner();
            let mut homes = relay.homes.lock().unwrap();
            let Some(h) = homes.get_mut(*server) else { return Ok(()) };
            // Hand it straight to a waiting client, else keep it.
            while let Some(client) = h.waiting.pop_front() {
                match client.send(stream) {
                    Ok(()) => {
                        if let Some(m) = &h.more { let _ = m.send(()); }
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
        ["TRILL-CLIENT", "1", server] => client(relay, server.to_string(), reader, peer).await,
        _ => Ok(()),
    }
}

/// The home server's control connection: asks for spares, checks it's alive.
async fn home(relay: Arc<Relay>, server: String, reader: BufReader<TcpStream>, peer: std::net::SocketAddr) -> std::io::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    {
        let mut homes = relay.homes.lock().unwrap();
        let h = homes.entry(server.clone()).or_default();
        h.more = Some(tx.clone());
        h.spares.clear();
    }
    log(format!("{peer}: home connected for {server}"));
    let (read, mut write) = reader.into_inner().into_split();
    write.write_all(b"OK\n").await?;
    let mut lines = BufReader::new(read).lines();
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    let mut last_seen = tokio::time::Instant::now();
    let result = loop {
        tokio::select! {
            _ = ping.tick() => {
                if last_seen.elapsed() > Duration::from_secs(80) { break Ok(()); }
                if let Err(e) = write.write_all(b"PING\n").await { break Err(e); }
            }
            Some(()) = rx.recv() => {
                if let Err(e) = write.write_all(b"MORE\n").await { break Err(e); }
            }
            line = lines.next_line() => match line {
                Ok(Some(_)) => last_seen = tokio::time::Instant::now(),
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        }
    };
    let mut homes = relay.homes.lock().unwrap();
    if let Some(h) = homes.get_mut(&server)
        && h.more.as_ref().is_some_and(|m| m.same_channel(&tx))
    {
        homes.remove(&server);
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
            Some(h) => {
                if let Some(m) = &h.more { let _ = m.send(()); }
                match h.spares.pop_front() {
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
    let (up, down) = tokio::io::copy_bidirectional(&mut stream, &mut home).await.unwrap_or((0, 0));
    let _ = peer;
    let _ = (up, down);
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
    let relay = Arc::new(Relay { tokens: Mutex::new(tokens), tokens_path: servers, homes: Mutex::new(HashMap::new()) });
    let listener = TcpListener::bind(&listen).await.unwrap_or_else(|e| {
        log(format!("can't listen on {listen}: {e}"));
        std::process::exit(1);
    });
    log(format!("trill-relay {} listening on {listen}", env!("CARGO_PKG_VERSION")));
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                let relay = relay.clone();
                tokio::spawn(async move { let _ = handle(relay, stream, peer).await; });
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
}
