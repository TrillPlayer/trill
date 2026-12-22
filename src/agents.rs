//! Access for software agents (such as a coding assistant looking after the
//! server) without a person's sign-in.
//!
//! An agent token lives in `agent-tokens` next to the config file, one per
//! line as `name token`. A request to the web API from this computer
//! (loopback, not through a proxy) with `Authorization: Bearer <token>` acts
//! as an admin called "<name> (agent)", and the audit log says so. Deleting
//! the line revokes it; the file is re-read when it changes. The file must
//! be readable only by its owner, or it is ignored.

use crate::users::{Role, User};
use axum::http::{HeaderMap, header};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub const FILE: &str = "agent-tokens";

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Where the tokens are read from: next to the config file.
pub fn path(config: Option<&Path>) -> Option<PathBuf> {
    let dir = config.and_then(Path::parent).map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/trill")))?;
    Some(dir.join(FILE))
}

fn load(path: &Path) -> Vec<(String, [u8; 32])> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let Ok(file) = options.open(path) else { return Vec::new() };
    let Ok(md) = file.metadata() else { return Vec::new() };
    if !md.is_file() || md.len() > 65536 { return Vec::new(); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no arguments and only reads process credentials.
        if md.mode() & 0o077 != 0 || md.uid() != unsafe { libc::geteuid() } {
            return Vec::new();
        }
    }
    let mut text = String::new();
    if file.take(65537).read_to_string(&mut text).is_err() || text.len() > 65536 { return Vec::new(); }
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (name, token) = l.split_once(char::is_whitespace)?;
            let token = token.trim();
            if token.len() < 32 {
                tracing::warn!("agent token for {name} is too short (32 characters or more), ignored");
                return None;
            }
            Some((name.to_string(), digest(token)))
        })
        .collect()
}

/// The agent a request comes from, if it carries a valid token.
pub fn agent(config: Option<&Path>, ip: IpAddr, headers: &HeaderMap) -> Option<User> {
    let token = headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?.trim();
    if crate::remote::device_of(ip).is_some() || !ip.to_canonical().is_loopback() || headers.contains_key("x-forwarded-for") || headers.contains_key("forwarded") {
        return None;
    }
    let path = path(config)?;
    let want = digest(token);
    if INTERNAL.get().is_some_and(|(_, d)| *d == want) {
        return Some(user("Trill assistant"));
    }
    let (name, _) = load(&path).into_iter().find(|(_, d)| *d == want)?;
    Some(user(&name))
}

static INTERNAL: std::sync::OnceLock<(String, [u8; 32])> = std::sync::OnceLock::new();

/// The built-in assistant's token: made afresh at each start, held only in
/// memory, and handed to the agents Trill runs itself.
pub fn internal_token() -> &'static str {
    &INTERNAL.get_or_init(|| {
        let mut bytes = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).expect("system randomness");
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let d = digest(&token);
        (token, d)
    }).0
}

/// An agent acting as an admin.
pub fn user(name: &str) -> User {
    User {
        id: -1,
        name: format!("{name} (agent)"),
        role: Role::Admin,
        profile: None,
        book_age: None,
        pin_hash: None,
        google: None,
        announce: None,
    }
}

#[test]
fn relay_peers_cannot_use_local_credentials() {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, format!("Bearer {}", internal_token()).parse().unwrap());
    let config = Some(Path::new("/nonexistent/trill.toml"));
    assert!(agent(config, "127.0.0.1".parse().unwrap(), &headers).is_some());
    assert!(agent(config, "::ffff:127.77.0.1".parse().unwrap(), &headers).is_none());
    headers.insert("x-forwarded-for", "127.0.0.1".parse().unwrap());
    assert!(agent(config, "127.0.0.1".parse().unwrap(), &headers).is_none());
}
