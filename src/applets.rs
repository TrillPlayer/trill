//! The Squeezebox Radio applet Trill offers in the Radio's own Applet
//! Installer, which asks `jiveapplets` for a list and fetches a zip.

use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::sync::LazyLock;

/// The installer names the folder after this, and expects `<name>Meta.lua`.
const NAME: &str = "TrillBattery";
/// Raise it when a file below changes: Radios offer an update when it differs.
const VERSION: &str = "1.0";
pub const PATH: &str = "/applets/TrillBattery.zip";

const FILES: [(&str, &[u8]); 3] = [
    ("TrillBatteryMeta.lua", include_bytes!("../squeezebox-applet/TrillBattery/TrillBatteryMeta.lua")),
    ("TrillBatteryApplet.lua", include_bytes!("../squeezebox-applet/TrillBattery/TrillBatteryApplet.lua")),
    ("strings.txt", include_bytes!("../squeezebox-applet/TrillBattery/strings.txt")),
];

pub static ZIP: LazyLock<Vec<u8>> = LazyLock::new(|| zip(&FILES));

/// A zip of stored files at the top level, always the same bytes. The
/// installer unpacks as it downloads and fails if the last entry is a folder.
fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    const VERSION_NEEDED: u16 = 10;
    const DATE: u16 = (1 << 5) | 1; // 1 January 1980
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        // The fields both headers share, from the version needed to the
        // extra field's length.
        let mut common = Vec::new();
        for n in [VERSION_NEEDED, 0, 0, 0, DATE] {
            common.extend(n.to_le_bytes());
        }
        for n in [crc.sum(), data.len() as u32, data.len() as u32] {
            common.extend(n.to_le_bytes());
        }
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());

        let offset = out.len() as u32;
        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(*data);

        directory.extend(b"PK\x01\x02");
        directory.extend(VERSION_NEEDED.to_le_bytes());
        directory.extend(&common);
        directory.extend([0; 10]); // comment, disk and attributes
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, files.len() as u16);
    out.extend(&directory);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// `jiveapplets target:baby version:9.0.1.17000 optstr:none`. Only the Radio
/// ("baby") takes a battery.
pub fn list(target: Option<&str>) -> Value {
    if target != Some("baby") {
        return json!({"count": 0, "item_loop": []});
    }
    let sha: String = Sha1::digest(&*ZIP).iter().map(|b| format!("{b:02x}")).collect();
    json!({"count": 1, "item_loop": [{
        "name": NAME, "title": "Trill battery reporting", "version": VERSION,
        "desc": "Shows this Radio's battery level in Trill.",
        "relurl": PATH, "sha": sha,
    }]})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Server;

    /// Read a zip front to back, as the Radio's zipfilter does.
    fn unzip(mut zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut files = Vec::new();
        while let Some(rest) = zip.strip_prefix(b"PK\x03\x04") {
            let short = |at: usize| u16::from_le_bytes([rest[at], rest[at + 1]]) as usize;
            assert_eq!((short(2), short(4)), (0, 0), "no flags, stored");
            let size = u32::from_le_bytes(rest[14..18].try_into().unwrap()) as usize;
            let data = 26 + short(22) + short(24);
            files.push((String::from_utf8(rest[26..26 + short(22)].to_vec()).unwrap(), rest[data..data + size].to_vec()));
            zip = &rest[data + size..];
        }
        assert!(zip.starts_with(b"PK\x01\x02"));
        files
    }

    #[tokio::test]
    async fn a_radio_can_install_the_battery_applet() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-applets-{}", crate::security::random_hex(8)));
        let (server, rx) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), rx));
        let ask = |target: &str, opt: &str| {
            let cmd: Vec<String> = ["jiveapplets", target, "version:9.0.1.17000", opt].map(String::from).into();
            let server = server.clone();
            async move { crate::commands::execute(&server, &Default::default(), None, &cmd).await.unwrap() }
        };
        for opt in ["optstr:none", "optstr:other|user"] {
            let offer = ask("target:baby", opt).await;
            assert_eq!(offer["count"], 1);
            let item = &offer["item_loop"][0];
            assert_eq!(item["name"], NAME);

            // Fetched as the Radio does, without signing in.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = crate::http::router(server.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
            let web = tokio::spawn(async move { axum::serve(listener, app).await });
            let reply = reqwest::get(format!("http://{address}{}", item["relurl"].as_str().unwrap())).await.unwrap();
            assert_eq!(reply.status(), 200);
            let zip = reply.bytes().await.unwrap();
            web.abort();

            let sha: String = Sha1::digest(&zip).iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(item["sha"], sha);
            let expected: Vec<_> = FILES.iter().map(|(n, d)| (n.to_string(), d.to_vec())).collect();
            assert_eq!(unzip(&zip), expected);
        }
        assert_eq!(ask("target:fab4", "optstr:none").await["count"], 0);
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}
