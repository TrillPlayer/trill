//! Connect pairing and read-only catalogue access via Spotify's client API.

use super::catalogue::{read_body, read_json};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::process::Command;

const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const CLIENT: &str = "https://gew4-spclient.spotify.com";

#[derive(Deserialize)]
struct Credentials {
    username: String,
    auth_data: String,
}

struct Token(String, Instant);

pub struct Pairing {
    directory: PathBuf,
    status: Mutex<&'static str>,
    token: tokio::sync::Mutex<Option<Token>>,
}

impl Pairing {
    pub fn new(data: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            directory: data.join("spotify-catalogue"),
            status: Mutex::new(""),
            token: tokio::sync::Mutex::new(None),
        })
    }

    fn credentials_path(&self) -> PathBuf {
        self.directory.join("credentials.json")
    }

    pub fn configured(&self) -> bool {
        self.credentials_path().is_file()
    }

    pub fn status(&self) -> Value {
        json!({"paired": self.configured(), "pairing": *self.status.lock()})
    }

    pub fn start(self: &Arc<Self>, plugin: Arc<super::Plugin>) -> Result<Value, String> {
        let binary = std::env::var_os("TRILL_SPOTON_HELPER")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|dir| dir.join("bin/spoton")))
            .filter(|path| path.is_absolute() && path.is_file())
            .ok_or(
                "Install the SpotOn pairing helper in ~/bin/spoton or set TRILL_SPOTON_HELPER",
            )?;
        let generation = *plugin.revision.borrow();
        {
            let mut state = self.status.lock();
            if *state == "waiting" {
                return Err("Spotify pairing is already open".into());
            }
            *state = "waiting";
        }
        let this = self.clone();
        tokio::spawn(async move {
            let state = this.pair(binary, &plugin, generation).await;
            *this.status.lock() = match state {
                Ok(()) => "paired",
                Err(error) => error,
            };
        });
        Ok(self.status())
    }

    async fn pair(
        &self,
        binary: PathBuf,
        plugin: &super::Plugin,
        generation: u64,
    ) -> Result<(), &'static str> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(&self.directory)
            .map_err(|_| "Could not create the Spotify credential directory")?;
        let scratch = self
            .directory
            .join(format!("pair-{:016x}", fastrand::u64(..)));
        builder
            .create(&scratch)
            .map_err(|_| "Could not create a private Spotify pairing directory")?;
        let result = async {
            let mut changes = plugin.revision.subscribe();
            if !plugin.authorized(generation, "queue_metadata") { return Err("Spotify is disabled"); }
            let mut process = Command::new(binary)
                .args(["-n", "Trill Search Authorization", "--cache"]).arg(&scratch).arg("--discover-once")
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true)
                .spawn().map_err(|_| "Could not start the Spotify pairing helper")?;
            let status = tokio::select! {
                _ = changes.changed() => return Err("Spotify pairing cancelled"),
                status = tokio::time::timeout(Duration::from_secs(180), process.wait()) => status
                    .map_err(|_| "Spotify pairing timed out")?.map_err(|_| "Spotify pairing did not finish")?,
            };
            if !status.success() || !plugin.authorized(generation, "queue_metadata") {
                return Err("Spotify pairing did not finish");
            }
            let path = scratch.join("credentials.json");
            credentials(&path).await?;
            let mut token = self.token.lock().await;
            tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await
                .map_err(|_| "Could not protect Spotify credentials")?;
            tokio::fs::rename(path, self.credentials_path()).await.map_err(|_| "Could not save Spotify credentials")?;
            *token = None;
            Ok(())
        }.await;
        let _ = tokio::fs::remove_dir_all(scratch).await;
        result
    }

    async fn access_token(&self, client: &reqwest::Client) -> Result<String, String> {
        let mut cached = self.token.lock().await;
        if let Some(token) = cached.as_ref().filter(|t| t.1 > Instant::now()) {
            return Ok(token.0.clone());
        }
        let auth = credentials(&self.credentials_path()).await?;
        let stored = STANDARD
            .decode(auth.auth_data)
            .map_err(|_| "Invalid Spotify pairing credential")?;
        let digest = Sha256::digest(auth.username.as_bytes());
        let device: String = digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut info = Vec::new();
        field(&mut info, 1, CLIENT_ID.as_bytes());
        field(&mut info, 2, device.as_bytes());
        let mut identity = Vec::new();
        field(&mut identity, 1, auth.username.as_bytes());
        field(&mut identity, 2, &stored);
        let mut request = Vec::new();
        field(&mut request, 1, &info);
        field(&mut request, 100, &identity);
        let response = client
            .post("https://login5.spotify.com/v3/login")
            .header("Content-Type", "application/x-protobuf")
            .body(request)
            .send()
            .await
            .map_err(|_| "Spotify pairing service is unavailable")?;
        if !response.status().is_success() {
            return Err("Spotify pairing service refused the saved login".into());
        }
        let data = read_body(response, 16 * 1024).await?;
        let ok = bytes_field(&data, 1)
            .ok_or("Spotify declined the saved pairing. Pair Spotify for search again")?;
        let token = bytes_field(ok, 2)
            .and_then(|s| std::str::from_utf8(s).ok())
            .filter(|s| !s.is_empty())
            .ok_or("Spotify returned an invalid catalogue token")?
            .to_string();
        let duration = fields(ok)
            .find_map(|(field, wire, _, num)| (field == 4 && wire == 0).then_some(num))
            .unwrap_or(90)
            .saturating_sub(30)
            .clamp(15, 3600);
        *cached = Some(Token(
            token.clone(),
            Instant::now() + Duration::from_secs(duration),
        ));
        Ok(token)
    }

    pub async fn search(&self, client: &reqwest::Client, term: &str) -> Result<Vec<Value>, String> {
        let token = self.access_token(client).await?;
        let query = percent_encoding::utf8_percent_encode(term, percent_encoding::NON_ALPHANUMERIC);
        let reply = client
            .get(format!(
                "{CLIENT}/context-resolve/v1/spotify:search:{query}"
            ))
            .bearer_auth(&token)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|_| "Paired Spotify search is unavailable")?;
        if reply.status() == reqwest::StatusCode::UNAUTHORIZED {
            *self.token.lock().await = None;
        }
        if !reply.status().is_success() {
            return Err(format!(
                "Paired Spotify search returned {}",
                reply.status().as_u16()
            ));
        }
        let raw = read_json(reply, 512 * 1024).await?;
        let mut seen = std::collections::HashSet::new();
        let tracks: Vec<_> = raw["pages"][0]["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["uri"].as_str())
            .filter_map(|uri| Some((uri.to_owned(), track_hex(uri)?)))
            .filter(|(uri, _)| seen.insert(uri.clone()))
            .take(6).collect();
        let mut results = Vec::new();
        let mut requests = futures_util::stream::iter(tracks.into_iter().map(|(uri, hex)| {
            let token = token.clone();
            let client = client.clone();
            async move {
                let reply = client.get(format!("{CLIENT}/metadata/4/track/{hex}"))
                    .bearer_auth(token).header("Accept", "application/json").send().await.ok()?;
                if !reply.status().is_success() { return None; }
                let track = read_json(reply, 256 * 1024).await.ok()?;
                let artists: Vec<_> = track["artist"].as_array().into_iter().flatten().take(4)
                    .filter_map(|artist| artist["name"].as_str().filter(|s| s.len() <= 100)).collect();
                let image = track["album"]["cover_group"]["image"][0]["file_id"].as_str()
                    .filter(|s| s.len() <= 80 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(|id| format!("https://i.scdn.co/image/{id}"));
                Some(json!({"uri":uri,"title":track["name"].as_str()?.chars().take(180).collect::<String>(),
                    "artists":artists,"album":track["album"]["name"].as_str().unwrap_or("").chars().take(180).collect::<String>(),
                    "image":image,"duration_ms":track["duration"],"explicit":track["explicit"]}))
            }
        })).buffered(3);
        while let Some(item) = requests.next().await {
            results.extend(item);
        }
        Ok(results)
    }
}

use futures_util::StreamExt;

async fn credentials(path: &std::path::Path) -> Result<Credentials, &'static str> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| "Pair Spotify for search in the plugin settings")?;
    let mut bytes = Vec::new();
    file.take(16385)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "Could not read Spotify credentials")?;
    if bytes.len() > 16384 {
        return Err("Spotify pairing credential is too large");
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid Spotify pairing credential")
}

fn track_hex(uri: &str) -> Option<String> {
    let id = uri.strip_prefix("spotify:track:")?;
    if id.len() != 22 {
        return None;
    }
    let alphabet = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut value = 0u128;
    for c in id.bytes() {
        value = value
            .checked_mul(62)?
            .checked_add(alphabet.iter().position(|&b| b == c)? as u128)?;
    }
    Some(format!("{value:032x}"))
}

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n > 127 {
        out.push((n as u8 & 127) | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn field(out: &mut Vec<u8>, tag: u64, value: &[u8]) {
    varint(out, tag << 3 | 2);
    varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn take_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..=63).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        if shift == 63 && *byte > 1 {
            return None;
        }
        value |= u64::from(byte & 127) << shift;
        if *byte < 128 {
            return Some(value);
        }
    }
    None
}

fn fields(mut bytes: &[u8]) -> impl Iterator<Item = (u64, u64, &[u8], u64)> {
    std::iter::from_fn(move || {
        let tag = take_varint(&mut bytes)?;
        let wire = tag & 7;
        let size = match wire {
            0 => return Some((tag >> 3, wire, &[] as &[u8], take_varint(&mut bytes)?)),
            1 => 8,
            2 => usize::try_from(take_varint(&mut bytes)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (value, rest) = bytes.split_at_checked(size)?;
        bytes = rest;
        Some((tag >> 3, wire, value, 0))
    })
}

fn bytes_field(bytes: &[u8], tag: u64) -> Option<&[u8]> {
    fields(bytes).find_map(|(field, wire, value, _)| (field == tag && wire == 2).then_some(value))
}
