//! Who is asking? Ties each API/CLI/Cometd request to a caller so parental
//! rules can restrict *controllers* (a child's tablet, or the built-in UI of
//! a Squeezebox Touch/Radio in their room), not just players.
//!
//! Identification is by source IP and, on the local network, by MAC address
//! from the kernel ARP table (stable across DHCP renewals; phones keep a
//! fixed private MAC per Wi-Fi network by default).

use crate::server::Server;
use serde::Serialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Restriction {
    pub profile: String,
    /// Players this caller may control (those using the rule set).
    pub players: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Caller {
    pub ip: Option<IpAddr>,
    pub mac: Option<String>,
    /// May change locked settings / household rules.
    pub admin: bool,
    pub restriction: Option<Restriction>,
    /// The person signed in or associated with this controller address.
    pub user: Option<crate::users::User>,
    /// The name the Trill app gave for the device it's on.
    pub device: Option<String>,
}

impl Caller {
    pub fn may_control(&self, player: &str) -> bool {
        self.restriction.as_ref().map(|r| r.players.iter().any(|p| p == player)).unwrap_or(true)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    Web,
    JsonRpc,
    Cometd,
    Cli,
}

#[derive(Clone, Debug, Serialize)]
pub struct Seen {
    pub ip: String,
    pub mac: Option<String>,
    pub via: Via,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    pub last_seen: i64,
    pub restricted_to: Option<String>,
}

pub fn normalize_mac(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace('-', ":")
}

/// IPv4 -> MAC from the kernel ARP cache (Linux).
pub fn arp_lookup(ip: IpAddr) -> Option<String> {
    let IpAddr::V4(v4) = ip else { return None };
    let table = std::fs::read_to_string("/proc/net/arp").ok()?;
    let want = v4.to_string();
    table.lines().skip(1).find_map(|l| {
        let cols: Vec<&str> = l.split_whitespace().collect();
        (cols.first() == Some(&want.as_str()) && cols.get(3).map(|m| *m != "00:00:00:00:00:00").unwrap_or(false))
            .then(|| normalize_mac(cols[3]))
    })
}

fn matches_controller(entry: &str, ip: IpAddr, mac: Option<&str>) -> bool {
    let e = entry.trim();
    if e.is_empty() {
        return false;
    }
    if let Ok(eip) = e.parse::<IpAddr>() {
        return eip == ip;
    }
    mac.map(|m| normalize_mac(e) == m).unwrap_or(false)
}

/// Identify a caller. A browser session takes precedence over a controller's linked IP.
pub async fn identify(server: &Arc<Server>, ip: IpAddr, via: Via, session: Option<&str>, user_agent: Option<&str>) -> Caller {
    let ip = ip.to_canonical();
    let signed_in = session.and_then(|t| crate::users::session_user(&server.lib.db, t));
    let has_session = signed_in.is_some();
    let user = signed_in.or_else(|| match via {
        Via::Web => None,
        Via::JsonRpc | Via::Cometd | Via::Cli => crate::users::by_control_ip(&server.lib.db, ip),
    });
    let mac = arp_lookup(ip);
    let (profiles, assignments) = {
        let st = server.state.lock();
        let profiles: Vec<(String, Vec<String>)> = st.profiles.iter().map(|(n, p)| (n.clone(), p.controllers.clone())).collect();
        let assignments: HashMap<String, String> =
            st.players.iter().filter_map(|(id, p)| p.profile.clone().map(|pr| (id.clone(), pr))).collect();
        (profiles, assignments)
    };
    let mut profile = profiles
        .iter()
        .find(|(_, ctl)| ctl.iter().any(|c| matches_controller(c, ip, mac.as_deref())))
        .map(|(n, _)| n.clone());
    // The player's own UI (Touch/Radio/Boom): same address as a restricted player.
    if profile.is_none() && !ip.is_loopback() && !assignments.is_empty() {
        let player_ips: Vec<(String, IpAddr)> = server
            .call(|c| c.players.values().filter_map(|p| p.conn.as_ref().map(|cn| (p.id.clone(), cn.ip.to_canonical()))).collect())
            .await;
        profile = player_ips.iter().find(|(_, pip)| *pip == ip).and_then(|(id, _)| assignments.get(id).cloned());
    }
    let device_restriction = profile.map(|name| Restriction {
        players: assignments.iter().filter(|(_, p)| **p == name).map(|(id, _)| id.clone()).collect(),
        profile: name,
    });
    let (admin, restriction) = match &user {
        Some(u) if u.role == crate::users::Role::Child => {
            let own = server.state.lock().players.iter()
                .filter(|(id, p)| p.assumed_user == Some(u.id) && (has_session || device_restriction.as_ref().is_none_or(|r| r.players.contains(id))))
                .map(|(id, _)| id.clone())
                .collect();
            (false, Some(Restriction { players: own, profile: u.profile.clone().unwrap_or_default() }))
        }
        Some(u) if has_session => (u.role == crate::users::Role::Admin, None),
        Some(_) => (false, device_restriction),
        None => (device_restriction.is_none() && crate::remote::device_of(ip).is_none() && crate::users::unconfigured(&server.lib.db), device_restriction),
    };
    let seen = Seen {
        ip: ip.to_string(),
        mac: mac.clone(),
        via,
        user_agent: user_agent.filter(|s| !s.is_empty()).map(|s| s.chars().take(256).collect()),
        last_seen: chrono::Utc::now().timestamp(),
        restricted_to: restriction.as_ref().map(|r| r.profile.clone()),
    };
    let mut callers = server.callers.lock();
    callers.retain(|c| c.ip != seen.ip || c.user_agent != seen.user_agent || c.via != seen.via);
    callers.push_front(seen);
    callers.truncate(64);
    Caller { ip: Some(ip), mac, admin, restriction, user, device: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controller_matching() {
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        assert!(matches_controller("192.168.1.20", ip, None));
        assert!(!matches_controller("192.168.1.21", ip, None));
        assert!(matches_controller("AA-BB-CC-DD-EE-FF", ip, Some("aa:bb:cc:dd:ee:ff")));
        assert!(!matches_controller("", ip, Some("aa:bb:cc:dd:ee:ff")));
        let mapped: IpAddr = "::ffff:192.168.1.20".parse().unwrap();
        assert_eq!(mapped.to_canonical(), ip);
    }
}
