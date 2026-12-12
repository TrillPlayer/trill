//! Network and player security.
//!
//! The network rules come from `[network]` in the config file; player
//! approval and blocking are household settings kept in the database.
//!
//! * **Networks**: only addresses on allowed networks may use the web UI/API,
//!   the CLI, the player port or discovery. The default, `home`, means
//!   private (RFC 1918), loopback, link-local and IPv6 unique-local addresses,
//!   so a port accidentally forwarded from the internet is refused.
//! * **Host names** (DNS-rebinding protection): browser requests must use an
//!   IP address, `localhost`, this machine's name, or a name you list.
//! * **Cross-site requests**: a web page on another site can't send commands
//!   (CSRF); origins you list are allowed, with CORS headers.
//! * **Players**: optionally, new players must be approved before they can
//!   join; blocked players are always refused.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Security {
    /// New players must be approved before they can join.
    pub player_approval: bool,
    pub approved_players: Vec<String>,
    pub blocked_players: Vec<String>,
    /// Players that tried to join while approval was required.
    pub pending_players: BTreeMap<String, Pending>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Pending {
    pub model: String,
    pub ip: String,
    pub seen: i64,
}

impl Default for Security {
    fn default() -> Self {
        Security {
            player_approval: false,
            approved_players: vec![],
            blocked_players: vec![],
            pending_players: BTreeMap::new(),
        }
    }
}

pub fn random_hex(n: usize) -> String {
    use ring::rand::SecureRandom;
    let mut bytes = vec![0; n];
    ring::rand::SystemRandom::new().fill(&mut bytes).expect("system randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_home(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// Does `ip` fall in `net` ("home", "10.0.0.0/8", "192.168.1.20", "fd00::/8")?
pub fn net_contains(net: &str, ip: IpAddr) -> bool {
    let net = net.trim();
    let ip = ip.to_canonical();
    if net.eq_ignore_ascii_case("home") || net.eq_ignore_ascii_case("private") {
        return is_home(ip);
    }
    if net == "*" || net.eq_ignore_ascii_case("any") {
        return true;
    }
    let (addr, bits) = match net.split_once('/') {
        Some((a, b)) => {
            if !valid_network(net) { return false; }
            (a, b.parse::<u32>().ok())
        }
        None => (net, None),
    };
    let Ok(base) = addr.parse::<IpAddr>() else { return false };
    match (base.to_canonical(), ip) {
        (IpAddr::V4(b), IpAddr::V4(i)) => {
            let bits = bits.unwrap_or(32).min(32);
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            u32::from(b) & mask == u32::from(i) & mask
        }
        (IpAddr::V6(b), IpAddr::V6(i)) => {
            let bits = bits.unwrap_or(128).min(128);
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
            u128::from(b) & mask == u128::from(i) & mask
        }
        _ => false,
    }
}

/// Is this a usable `allowed_networks` entry?
pub fn valid_network(n: &str) -> bool {
    let n = n.trim();
    ["home", "private", "any", "*"].iter().any(|k| n.eq_ignore_ascii_case(k))
        || match n.split_once('/') {
            Some((a, b)) => a.parse::<IpAddr>().is_ok_and(|ip| {
                b.parse::<u8>().is_ok_and(|bits| bits <= if ip.to_canonical().is_ipv4() { 32 } else { 128 })
            }),
            None => n.parse::<IpAddr>().is_ok(),
        }
}

impl crate::config::NetworkConfig {
    pub fn trusted_proxy(&self, ip: IpAddr) -> bool {
        crate::remote::device_of(ip).is_none() && self.trusted_proxies.iter().any(|n| net_contains(n, ip))
    }

    /// Who is really asking: behind a trusted proxy, the nearest address in
    /// X-Forwarded-For that isn't itself a trusted proxy.
    pub fn client_ip(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr {
        if !self.trusted_proxy(peer) {
            return peer;
        }
        let Some(xff) = forwarded_for else { return peer };
        let mut real = peer;
        for hop in xff.rsplit(',') {
            let Ok(ip) = hop.trim().parse::<IpAddr>() else { break };
            real = ip.to_canonical();
            if !self.trusted_proxy(real) {
                break;
            }
        }
        real
    }

    pub fn ip_allowed(&self, ip: IpAddr) -> bool {
        self.allowed_networks.is_empty() || self.allowed_networks.iter().any(|n| net_contains(n, ip))
    }

    /// Host header check (DNS-rebinding protection). `None` = no Host header.
    pub fn host_allowed(&self, host: Option<&str>, machine: &str) -> bool {
        let Some(host) = host else { return true };
        let name = host.trim().trim_end_matches('.');
        let name = if name.starts_with('[') {
            let Some((ip, tail)) = name[1..].split_once(']') else { return false };
            return ip.parse::<std::net::Ipv6Addr>().is_ok()
                && (tail.is_empty() || tail.strip_prefix(':').is_some_and(|p| p.parse::<u16>().is_ok()));
        } else {
            name.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map(|(h, _)| h).unwrap_or(name)
        };
        if name.parse::<IpAddr>().is_ok() || name.eq_ignore_ascii_case("localhost") {
            return true;
        }
        let lower = name.to_ascii_lowercase();
        let machine = machine.to_ascii_lowercase();
        if !machine.is_empty() && (lower == machine || lower == format!("{machine}.lan") || lower == format!("{machine}.local")) {
            return true;
        }
        self.allowed_hosts.iter().any(|h| h.trim().eq_ignore_ascii_case(&lower))
    }

    pub fn origin_allowed(&self, origin: &str) -> bool {
        self.allowed_origins.iter().any(|o| o.trim().trim_end_matches('/').eq_ignore_ascii_case(origin.trim_end_matches('/')))
    }
}

impl Security {
    /// May this player join? Records it as pending when approval is needed.
    pub fn admit_player(&mut self, mac: &str, model: &str, ip: IpAddr, known: bool) -> bool {
        if self.blocked_players.iter().any(|m| m == mac) {
            return false;
        }
        if !self.player_approval || known || self.approved_players.iter().any(|m| m == mac) {
            return true;
        }
        if self.pending_players.len() >= 256 && !self.pending_players.contains_key(mac) { return false; }
        self.pending_players.insert(
            mac.to_string(),
            Pending { model: model.chars().take(100).collect(), ip: ip.to_string(), seen: chrono::Utc::now().timestamp() },
        );
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forwarded_for_only_from_trusted_proxies() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let mut n = crate::config::NetworkConfig::default();
        let relay = crate::config::NetworkConfig { trusted_proxies: vec!["home".into()], ..Default::default() };
        assert_eq!(relay.client_ip(ip("127.77.0.1"), Some("127.0.0.1")), ip("127.77.0.1"));
        // No proxies trusted: the header is ignored.
        assert_eq!(n.client_ip(ip("192.168.50.2"), Some("8.8.8.8")), ip("192.168.50.2"));
        n.trusted_proxies = vec!["192.168.50.2".into(), "127.0.0.1".into()];
        assert_eq!(n.client_ip(ip("192.168.50.2"), Some("192.168.50.57")), ip("192.168.50.57"));
        // A client can't forge its way past: the nearest untrusted hop counts.
        assert_eq!(n.client_ip(ip("192.168.50.2"), Some("192.168.50.9, 203.0.113.5")), ip("203.0.113.5"));
        assert_eq!(n.client_ip(ip("127.0.0.1"), Some("203.0.113.5, 192.168.50.2")), ip("203.0.113.5"));
        // Not from a proxy: the header means nothing.
        assert_eq!(n.client_ip(ip("192.168.50.57"), Some("192.168.50.9")), ip("192.168.50.57"));
        assert_eq!(n.client_ip(ip("192.168.50.2"), None), ip("192.168.50.2"));
    }

    #[test]
    fn networks() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(net_contains("home", ip("192.168.50.21")));
        assert!(net_contains("home", ip("192.168.1.5")));
        assert!(net_contains("home", ip("::1")));
        assert!(net_contains("home", ip("fd12::1")));
        assert!(!net_contains("home", ip("8.8.8.8")));
        assert!(net_contains("192.168.50.0/24", ip("192.168.50.200")));
        assert!(!net_contains("192.168.50.0/24", ip("192.168.51.2")));
        assert!(net_contains("203.0.113.7", ip("203.0.113.7")));
        assert!(net_contains("10.0.0.0/8", ip("::ffff:10.1.2.3")));
        assert!(valid_network("home") && valid_network("10.0.0.0/8") && valid_network("fd00::1"));
        assert!(!net_contains("10.0.0.1/33", ip("10.0.0.1")));
        assert!(!net_contains("10.0.0.1/x", ip("10.0.0.1")));
        assert!(!valid_network("10.0.0.0/x") && !valid_network("my house"));
    }
    #[test]
    fn hosts() {
        let s = crate::config::NetworkConfig { allowed_hosts: vec!["music.example.net".into()], ..Default::default() };
        assert!(s.host_allowed(Some("192.168.50.2:9000"), "music-server"));
        assert!(s.host_allowed(Some("music-server:9000"), "music-server"));
        assert!(s.host_allowed(Some("music-server.lan"), "music-server"));
        assert!(s.host_allowed(Some("[::1]:9000"), "music-server"));
        assert!(s.host_allowed(Some("music.example.net"), "music-server"));
        assert!(!s.host_allowed(Some("evil.example.com:9000"), "music-server"));
        assert!(!s.host_allowed(Some("music-server.attacker.example:9000"), "music-server"));
        assert!(s.host_allowed(None, "music-server"));
    }
    #[test]
    fn approval() {
        let mut s = Security { player_approval: true, ..Default::default() };
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        assert!(!s.admit_player("aa:bb", "squeezelite", ip, false));
        assert!(s.pending_players.contains_key("aa:bb"));
        assert!(s.admit_player("cc:dd", "squeezelite", ip, true));
        s.blocked_players.push("cc:dd".into());
        assert!(!s.admit_player("cc:dd", "squeezelite", ip, true));
    }
}
