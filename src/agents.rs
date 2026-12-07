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
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const FILE: &str = "agent-tokens";

struct Loaded {
    path: PathBuf,
    modified: Option<SystemTime>,
    /// (name, SHA-256 of the token)
    tokens: Vec<(String, [u8; 32])>,
}

static TOKENS: Mutex<Option<Loaded>> = Mutex::new(None);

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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(md) = std::fs::metadata(path)
            && md.permissions().mode() & 0o077 != 0
        {
            tracing::warn!("ignoring {}: other users can read it (chmod 600 it)", path.display());
            return Vec::new();
        }
    }
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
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
    if !ip.to_canonical().is_loopback() || headers.contains_key("x-forwarded-for") || headers.contains_key("forwarded") {
        return None;
    }
    let path = path(config)?;
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut guard = TOKENS.lock();
    if guard.as_ref().is_none_or(|l| l.path != path || l.modified != modified) {
        *guard = Some(Loaded { tokens: if modified.is_some() { load(&path) } else { Vec::new() }, path, modified });
    }
    let want = digest(token);
    if INTERNAL.get().is_some_and(|(_, d)| *d == want) {
        return Some(user("Trill assistant"));
    }
    let (name, _) = guard.as_ref()?.tokens.iter().find(|(_, d)| *d == want)?;
    Some(user(name))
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
    }
}
