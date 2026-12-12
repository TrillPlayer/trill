//! HTTP clients for untrusted internet media. Check numeric addresses here
//! because hyper can connect to them without invoking the DNS resolver.
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{net::IpAddr, sync::Arc, time::Duration};

/// Resolves only to public addresses, except for the plugin's declared
/// `lan_hosts`, which may also be on the home network.
#[derive(Default)]
pub(crate) struct PublicDns {
    pub(crate) lan: Vec<String>,
}

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        let lan = self.lan.iter().any(|h| h == name.as_str());
        Box::pin(async move {
            let addrs: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| public_ip(address.ip()) || lan && lan_ip(address.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(std::io::Error::other("destination has no public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// A home-network address (never loopback: that's this machine).
fn lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.segments()[0] & 0xfe00 == 0xfc00,
    }
}

pub(crate) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || a == 192 && b == 0 && ip.octets()[2] == 0
                || a == 0
                || a >= 240
                || a == 100 && (64..128).contains(&b)
                || a == 198 && (18..20).contains(&b))
        }
        IpAddr::V6(ip) => {
            ip.octets()[0] & 0xe0 == 0x20
                && ip.segments()[..2] != [0x2001, 0x0db8]
                && ip.segments()[0] != 0x2002
        }
    }
}

static PRIVATE_MEDIA: std::sync::OnceLock<Vec<std::net::SocketAddr>> = std::sync::OnceLock::new();

pub fn configure(addresses: &[std::net::SocketAddr]) {
    let _ = PRIVATE_MEDIA.set(addresses.to_vec());
}

fn permitted(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => {
            public_ip(ip)
                || url.port_or_known_default().is_some_and(|port| {
                    PRIVATE_MEDIA.get().is_some_and(|addresses| {
                        addresses.contains(&std::net::SocketAddr::new(ip, port))
                    })
                })
        }
        Err(_) => {
            !host.starts_with('[') && !host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        }
    }
}

pub fn url(value: &str) -> Result<reqwest::Url, String> {
    reqwest::Url::parse(value)
        .ok()
        .filter(permitted)
        .ok_or_else(|| "Invalid or private media address".into())
}

pub fn client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .no_proxy()
        .dns_resolver(Arc::new(PublicDns::default()))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 || !permitted(a.url()) {
                a.error("Blocked media redirect")
            } else {
                a.follow()
            }
        }))
}

pub async fn bounded(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err("Response too large".into());
    }
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - bytes.len() {
            return Err("Response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_normalized_urls_and_ip_literals() {
        for bad in [
            "file:///local.m3u8",
            "http://127.1",
            "http://2130706433",
            "http://0x7f000001/",
            "http://localhost.",
            "http://[::ffff:127.0.0.1]",
            "https://169.254.169.254/",
            "https://[fc00::2]",
            "https://10.1.2.3",
            "http://user@public.example",
        ] {
            assert!(url(bad).is_err(), "{bad}");
        }
        assert!(url("https://example.org/feed").is_ok());
    }

    #[tokio::test]
    async fn caps_unknown_length_bodies() {
        let response = || {
            reqwest::Response::from(axum::http::Response::new(reqwest::Body::wrap_stream(
                futures_util::stream::iter([Ok::<_, std::io::Error>("abcd"), Ok("ef")]),
            )))
        };
        assert!(bounded(response(), 5).await.is_err());
        assert_eq!(bounded(response(), 6).await.unwrap(), b"abcdef");
    }
}
