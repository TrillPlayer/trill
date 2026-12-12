//! Reaching Trill from away from home, through a relay (see relay/).
//!
//! Trill keeps a connection open to the relay and a couple of spare ones
//! ready. An app away from home connects to the relay, which joins it to a
//! spare. The app and Trill then talk TLS 1.3 end to end: the app checks
//! Trill's certificate against the fingerprint it was given when it was
//! paired at home, and Trill checks the device's token. The relay only
//! copies encrypted bytes.
//!
//! Inside the tunnel the app names a port (the web/API port or the player
//! port) and Trill connects it to itself from the device's own loopback
//! address (127.77.x.y), so every existing rule that goes by address applies
//! to that device as it does at home.

use crate::server::Server;
use ring::rand::SecureRandom;
use ring::signature::KeyPair;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS remote_devices(id INTEGER PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
  door TEXT NOT NULL, created INTEGER NOT NULL, seen INTEGER NOT NULL DEFAULT 0);
INSERT OR IGNORE INTO settings(key, value)
  SELECT 'remote.last_device', COALESCE(MAX(id), 0) FROM remote_devices;
";

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct RemoteConfig {
    /// The relay, as host:port. Unset: remote access is off.
    pub relay: Option<String>,
    /// Optional home-side endpoint on a private tunnel. The apps still use relay.
    pub private_relay: Option<String>,
    /// This server's name on the relay, and the token the relay knows it by.
    pub server: String,
    pub token: String,
}

pub static CONNECTED: AtomicBool = AtomicBool::new(false);
/// Notify existing tunnels when a device credential is revoked.
static REVOKED: std::sync::LazyLock<tokio::sync::watch::Sender<()>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(()).0);
static DEVICES_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Serialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created: i64,
    pub seen: i64,
    pub address: String,
}

/// The loopback address a device's connections come from.
pub fn device_address(id: i64) -> Ipv4Addr {
    Ipv4Addr::new(127, 77, (id >> 8) as u8, (id & 0xff) as u8)
}

/// Which paired device an address belongs to, if any.
pub fn device_of(ip: IpAddr) -> Option<i64> {
    match ip.to_canonical() {
        IpAddr::V4(v4) if v4.octets()[..2] == [127, 77] => Some(((v4.octets()[2] as i64) << 8) | v4.octets()[3] as i64),
        _ => None,
    }
}

fn hash(token: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// What a device is given when it's paired (shown only then).
pub struct Paired {
    pub id: i64,
    /// Proves the device to Trill, inside the TLS.
    pub token: String,
    /// Opens the relay's door (the relay knows it; it doesn't open Trill).
    pub door: String,
}

/// Pair a device.
pub fn pair(db: &crate::library::Db, name: &str) -> Result<Paired, String> {
    let token = crate::security::random_hex(32);
    let door = crate::security::random_hex(32);
    let now = chrono::Utc::now().timestamp();
    let name: String = name.trim().chars().take(80).collect();
    let id = db.write(|c| {
        // A forgotten device's address may still be linked to a person.
        // SQLite's default rowid allocator would reuse the largest deleted id.
        let tx = c.transaction()?;
        let id = tx.query_row(
            "UPDATE settings SET value = MAX(CAST(value AS INTEGER), (SELECT COALESCE(MAX(id),0) FROM remote_devices)) + 1
             WHERE key = 'remote.last_device' RETURNING CAST(value AS INTEGER)", [], |r| r.get::<_, i64>(0))?;
        if id <= 0xffff {
            tx.execute("INSERT INTO remote_devices(id, name, token_hash, door, created) VALUES(?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![id, if name.is_empty() { "A device" } else { &name }, hash(&token), door, now])?;
            tx.commit()?;
        }
        Ok(id)
    }).map_err(|e| e.to_string())?;
    if id > 0xffff {
        return Err("Too many devices have been paired".into());
    }
    DEVICES_CHANGED.notify_one();
    Ok(Paired { id, token, door })
}

/// The relay's list of door keys: `<device>:<key>,...`.
fn doors(db: &crate::library::Db) -> String {
    db.read(|c| {
        let mut st = c.prepare("SELECT id, door FROM remote_devices ORDER BY id")?;
        st.query_map([], |r| Ok(format!("{}:{}", r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()
    }).unwrap_or_default().join(",")
}

pub fn devices(db: &crate::library::Db) -> Vec<Device> {
    db.read(|c| {
        let mut st = c.prepare("SELECT id, name, created, seen FROM remote_devices ORDER BY id")?;
        st.query_map([], |r| {
            let id: i64 = r.get(0)?;
            Ok(Device { id, name: r.get(1)?, created: r.get(2)?, seen: r.get(3)?, address: device_address(id).to_string() })
        })?.collect()
    }).unwrap_or_default()
}

pub fn forget(db: &crate::library::Db, id: i64) -> bool {
    let gone = db.write(|c| c.execute("DELETE FROM remote_devices WHERE id = ?1", [id])).unwrap_or(0) > 0;
    if gone {
        REVOKED.send_replace(());
        DEVICES_CHANGED.notify_one();
    }
    gone
}

fn device_for_token(db: &crate::library::Db, token: &str) -> Option<i64> {
    let h = hash(token);
    let id = db.read(|c| {
        use rusqlite::OptionalExtension;
        c.query_row("SELECT id FROM remote_devices WHERE token_hash = ?1", [&h], |r| r.get(0)).optional()
    }).ok().flatten()?;
    let _ = db.write(|c| c.execute("UPDATE remote_devices SET seen = ?2 WHERE id = ?1", rusqlite::params![id, chrono::Utc::now().timestamp()]));
    Some(id)
}

// ------------------------------------------------------------------ identity

/// Trill's own key and self-signed certificate, made once and kept in the
/// data folder. Apps pin the certificate's SHA-256, so no CA is involved.
pub struct Identity {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

impl Identity {
    pub fn fingerprint(&self) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(&self.cert).iter().map(|b| format!("{b:02x}")).collect()
    }
}

pub fn identity(data_dir: &std::path::Path) -> std::io::Result<Identity> {
    static IDENTITY_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = IDENTITY_LOCK.lock();
    let (cert_path, key_path) = (data_dir.join("remote-cert.der"), data_dir.join("remote-key.pk8"));
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        return Ok(Identity { cert, key });
    }
    let rng = ring::rand::SystemRandom::new();
    let alg = &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING;
    let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).map_err(|_| std::io::Error::other("key generation failed"))?;
    let pair = ring::signature::EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).map_err(|_| std::io::Error::other("bad key"))?;
    let cert = self_signed(&pair, &rng)?;
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(&key_path)?.write_all(pkcs8.as_ref())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::write(&cert_path, &cert)?;
    Ok(Identity { cert, key: pkcs8.as_ref().to_vec() })
}

fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend([0x81, n as u8]);
    } else {
        out.extend([0x82, (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(body);
    out
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    der(0x30, &parts.concat())
}

/// A minimal X.509 v3 certificate, CN=Trill, valid until 9999.
fn self_signed(pair: &ring::signature::EcdsaKeyPair, rng: &dyn SecureRandom) -> std::io::Result<Vec<u8>> {
    const ECDSA_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
    const EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const P256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    let mut serial = [0u8; 16];
    rng.fill(&mut serial).map_err(|_| std::io::Error::other("random"))?;
    serial[0] = (serial[0] & 0x7f) | 0x01;
    let name = seq(&[der(0x31, &seq(&[vec![0x06, 0x03, 0x55, 0x04, 0x03], der(0x0c, b"Trill")]))]);
    let validity = seq(&[der(0x18, b"20260101000000Z"), der(0x18, b"99991231235959Z")]);
    let mut key_bits = vec![0u8];
    key_bits.extend_from_slice(pair.public_key().as_ref());
    let spki = seq(&[seq(&[EC_PUBLIC_KEY.to_vec(), P256.to_vec()]), der(0x03, &key_bits)]);
    let alg = seq(&[ECDSA_SHA256.to_vec()]);
    let tbs = seq(&[der(0xa0, &der(0x02, &[2])), der(0x02, &serial), alg.clone(), name.clone(), validity, name, spki]);
    let sig = pair.sign(rng, &tbs).map_err(|_| std::io::Error::other("signing failed"))?;
    let mut sig_bits = vec![0u8];
    sig_bits.extend_from_slice(sig.as_ref());
    Ok(seq(&[tbs, alg, der(0x03, &sig_bits)]))
}

fn acceptor(id: &Identity) -> std::io::Result<tokio_rustls::TlsAcceptor> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(std::io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(id.cert.clone())], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key.clone())))
        .map_err(std::io::Error::other)?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

// ------------------------------------------------------------------ the connection to the relay

struct Link {
    server: Arc<Server>,
    relay: String,
    name: String,
    token: String,
    tls: tokio_rustls::TlsAcceptor,
}

pub async fn run(server: Arc<Server>) {
    let cfg = server.cfg.remote.clone();
    let Some(relay) = cfg.relay.clone().filter(|r| !r.trim().is_empty()) else { return };
    if cfg.server.is_empty() || cfg.token.is_empty() {
        tracing::warn!("remote access: [remote] needs server and token as well as relay");
        return;
    }
    let tls = match identity(&server.cfg.data_dir).and_then(|id| acceptor(&id)) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("remote access: no TLS identity: {e}");
            return;
        }
    };
    if cfg.private_relay.is_none() {
        tracing::warn!("remote access: protect the relay connection with a private tunnel before sending credentials");
    }
    let relay = cfg.private_relay.unwrap_or(relay);
    let link = Arc::new(Link { server, relay, name: cfg.server, token: cfg.token, tls });
    let mut wait = Duration::from_secs(1);
    loop {
        let started = std::time::Instant::now();
        match link.clone().session().await {
            Ok(()) => tracing::info!("remote access: the relay closed the connection"),
            Err(e) => tracing::warn!("remote access: relay {}: {e}", link.relay),
        }
        CONNECTED.store(false, Ordering::Relaxed);
        if started.elapsed() > Duration::from_secs(60) {
            wait = Duration::from_secs(1);
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(60));
    }
}

async fn dial(relay: &str) -> std::io::Result<TcpStream> {
    let s = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(relay))
        .await
        .map_err(|_| std::io::Error::other("timed out connecting"))??;
    s.set_nodelay(true)?;
    let keepalive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    let _ = socket2::SockRef::from(&s).set_tcp_keepalive(&keepalive);
    Ok(s)
}

impl Link {
    async fn session(self: Arc<Self>) -> std::io::Result<()> {
        let mut s = dial(&self.relay).await?;
        s.write_all(format!("TRILL-HOME 1 {} {}\n", self.name, self.token).as_bytes()).await?;
        let (read, mut write) = s.into_split();
        let mut lines = BufReader::new(read).take(256).lines();
        let first = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.map_err(|_| std::io::Error::other("no answer"))??;
        if first.as_deref() != Some("OK") {
            return Err(std::io::Error::other("relay refused registration"));
        }
        lines.get_mut().set_limit(256);
        tracing::info!("remote access: connected to relay {} as {}", self.relay, self.name);
        CONNECTED.store(true, Ordering::Relaxed);
        write.write_all(format!("KEYS {}\n", doors(&self.server.lib.db)).as_bytes()).await?;
        for _ in 0..2 {
            self.open_spare();
        }
        loop {
            let line = tokio::select! {
                line = tokio::time::timeout(Duration::from_secs(90), lines.next_line()) =>
                    line.map_err(|_| std::io::Error::other("relay went quiet"))??,
                _ = DEVICES_CHANGED.notified() => {
                    write.write_all(format!("KEYS {}\n", doors(&self.server.lib.db)).as_bytes()).await?;
                    continue;
                }
            };
            if lines.get_mut().limit() == 0 { return Err(std::io::Error::other("relay line too long")); }
            lines.get_mut().set_limit(256);
            match line.as_deref() {
                None => return Ok(()),
                Some("PING") => write.write_all(b"PONG\n").await?,
                Some("MORE") => { self.open_spare(); }
                Some(_) => {}
            }
        }
    }

    fn open_spare(self: &Arc<Self>) {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);
        let Ok(slot) = SLOTS.try_acquire() else { return };
        let link = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            link.spare().await;
        });
    }

    /// A connection held open at the relay for the next app to use.
    async fn spare(self: Arc<Self>) {
        let result = async {
            let mut s = dial(&self.relay).await?;
            s.write_all(format!("TRILL-SPARE 1 {} {}\n", self.name, self.token).as_bytes()).await?;
            // Nothing arrives until an app is joined to it; then its TLS handshake.
            // Waiting for an app can legitimately take days. Once the first
            // byte arrives, bound the time allowed for its TLS handshake.
            if s.peek(&mut [0]).await? == 0 { return Ok(()); }
            let tls = tokio::time::timeout(Duration::from_secs(15), self.tls.accept(s)).await
                .map_err(|_| std::io::Error::other("TLS handshake timed out"))??;
            self.serve(tls).await
        }.await;
        if let Err(e) = result {
            tracing::debug!("remote access: tunnel ended: {e}");
        }
    }

    async fn serve(&self, tls: tokio_rustls::server::TlsStream<TcpStream>) -> std::io::Result<()> {
        let mut reader = BufReader::new(tls);
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(10), (&mut reader).take(256).read_line(&mut line))
            .await
            .map_err(|_| std::io::Error::other("no request"))??;
        if !line.ends_with('\n') { return Err(std::io::Error::other("truncated request")); }
        let (token, port) = line.trim().split_once(' ').ok_or_else(|| std::io::Error::other("bad request"))?;
        let net = &self.server.cfg.network;
        let port: u16 = port.parse().map_err(|_| std::io::Error::other("bad port"))?;
        if port != net.http_port && port != net.slimproto_port {
            reader.get_mut().write_all(b"ERR port\n").await?;
            return Ok(());
        }
        let db = &self.server.lib.db;
        let mut revoked = REVOKED.subscribe();
        let Some(device) = device_for_token(db, token) else {
            reader.get_mut().write_all(b"ERR unknown device\n").await?;
            tracing::warn!("remote access: refused an unknown device");
            return Ok(());
        };
        let target: IpAddr = if net.bind.is_unspecified() { Ipv4Addr::LOCALHOST.into() } else { net.bind };
        let socket = tokio::net::TcpSocket::new_v4()?;
        // Never fall back to the host's own (possibly trusted proxy) address.
        socket.bind(SocketAddr::new(device_address(device).into(), 0))?;
        let mut local = socket.connect(SocketAddr::new(target, port)).await?;
        local.set_nodelay(true)?;
        let leftover = reader.buffer().to_vec();
        let mut tls = reader.into_inner();
        tls.write_all(b"OK\n").await?;
        if !leftover.is_empty() {
            local.write_all(&leftover).await?;
        }
        let transfer = tokio::io::copy_bidirectional(&mut tls, &mut local);
        tokio::pin!(transfer);
        loop {
            tokio::select! {
                result = &mut transfer => return result.map(|_| ()),
                _ = revoked.changed() => {
                    if device_for_token(db, token) != Some(device) { return Ok(()); }
                }
            }
        }
    }
}
