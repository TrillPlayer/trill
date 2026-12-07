//! Songs a plugin plays on demand (`plugin:<id>:track:<key>`), such as a top
//! track the library doesn't have. The plugin finds the song in an action;
//! Trill keeps its details so the queue can show it. When the song is about
//! to play, the plugin's `fetch` operation says where its audio is, Trill
//! downloads it whole in ranged pieces into a cache in the data folder, and
//! it plays from there like a file (seeking, synced groups and every player
//! work as they do for the library).

use super::{Plugin, runtime};
use crate::library::Db;
use crate::library::Format;
use crate::stream::SourceInfo;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PIECE: u64 = 8 << 20;
const MAX_SIZE: u64 = 300 << 20;
const FORMATS: &[&str] = &["m4a", "webm", "mp3", "ogg", "opus", "flac"];

pub fn prefix(plugin: &str) -> String {
    format!("plugin:{plugin}:track:")
}

pub fn is_track(source: &str) -> bool {
    source.strip_prefix("plugin:").is_some_and(|rest| rest.split_once(':').is_some_and(|(_, r)| r.starts_with("track:")))
}

/// What the queue shows for one.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: Option<String>,
    pub duration_ms: u32,
}

impl Meta {
    /// From a plugin's answer, trimmed to sensible lengths.
    pub fn from_value(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().unwrap_or_default().chars().take(300).collect::<String>();
        let title = text("title");
        if title.is_empty() {
            return None;
        }
        Some(Meta {
            title,
            artist: text("artist"),
            album: text("album"),
            art: v["art"].as_str().filter(|a| a.starts_with("https://")).map(|a| a.chars().take(1000).collect()),
            duration_ms: v["duration_ms"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32,
        })
    }

    pub fn json(&self) -> Value {
        json!({"title": self.title, "artist": self.artist, "album": self.album, "artwork_url": self.art,
            "duration": self.duration_ms as f64 / 1000.0})
    }
}

fn ensure(db: &Db) {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        let _ = db.write(|c| c.execute_batch(
            "CREATE TABLE IF NOT EXISTS plugin_tracks(source TEXT PRIMARY KEY, title TEXT NOT NULL, artist TEXT NOT NULL,
               album TEXT NOT NULL, art TEXT, duration_ms INTEGER NOT NULL, added INTEGER NOT NULL)",
        ));
    });
}

pub fn remember(db: &Db, source: &str, meta: &Meta) {
    ensure(db);
    let _ = db.write(|c| c.execute(
        "INSERT OR REPLACE INTO plugin_tracks(source, title, artist, album, art, duration_ms, added) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![source, meta.title, meta.artist, meta.album, meta.art, meta.duration_ms, chrono::Utc::now().timestamp()],
    ));
}

pub fn meta(db: &Db, source: &str) -> Option<Meta> {
    if !is_track(source) {
        return None;
    }
    ensure(db);
    db.read(|c| c.query_row(
        "SELECT title, artist, album, art, duration_ms FROM plugin_tracks WHERE source = ?1", [source],
        |r| Ok(Meta { title: r.get(0)?, artist: r.get(1)?, album: r.get(2)?, art: r.get(3)?, duration_ms: r.get(4)? }),
    ).optional()).ok().flatten()
}

/// How the cached file's audio is described to the stream planner.
pub fn source_info(path: &Path) -> SourceInfo {
    match path.extension().and_then(|e| e.to_str()).unwrap_or_default() {
        "webm" | "opus" => SourceInfo { format: Format::Opus, sample_rate: 48000, bits: 16, channels: 2 },
        "ogg" => SourceInfo { format: Format::Vorbis, sample_rate: 44100, bits: 16, channels: 2 },
        "mp3" => SourceInfo { format: Format::Mp3, sample_rate: 44100, bits: 16, channels: 2 },
        "flac" => SourceInfo { format: Format::Flac, sample_rate: 44100, bits: 16, channels: 2 },
        _ => SourceInfo { format: Format::Aac, sample_rate: 44100, bits: 16, channels: 2 },
    }
}

fn file_stem(key: &str) -> String {
    if !key.is_empty() && key.len() <= 64 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return key.to_string();
    }
    use sha2::{Digest, Sha256};
    Sha256::digest(key.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// The song's audio as a local file, fetched now if it isn't cached.
pub async fn fetch(plugin: &Arc<Plugin>, source: &str, data_dir: &Path, cache_mb: u64) -> Result<PathBuf, String> {
    let id = &plugin.manifest.id;
    let key = source.strip_prefix(&prefix(id)).ok_or("Not one of this plugin's songs")?;
    let dir = data_dir.join("cache").join("plugin-tracks").join(id);
    let stem = file_stem(key);
    for ext in FORMATS {
        let path = dir.join(format!("{stem}.{ext}"));
        if let Ok(file) = std::fs::File::options().append(true).open(&path) {
            // Most recently played is kept longest.
            let _ = file.set_modified(std::time::SystemTime::now());
            return Ok(path);
        }
    }
    let _busy = crate::activity::begin("lookup", "Fetching a song", &plugin.manifest.name);
    let found = plugin.call(json!({"operation": "fetch", "id": key, "settings": plugin.values()})).await?;
    let url = runtime::allowed_url(found["url"].as_str().unwrap_or_default(), &plugin.manifest.stream_hosts)
        .ok_or_else(|| format!("{} gave an address it isn't allowed to fetch from", plugin.manifest.name))?;
    let ext = found["ext"].as_str().filter(|e| FORMATS.contains(e)).ok_or("Unknown audio format")?;
    let client = plugin.stream_client()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{stem}.{ext}"));
    let part = dir.join(format!("{stem}.{ext}.part"));
    let mut out = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
    let mut total = found["size"].as_u64();
    let mut at = 0u64;
    let result: Result<(), String> = async {
        use tokio::io::AsyncWriteExt;
        loop {
            let end = at + PIECE - 1;
            let reply = client.get(url.clone()).header(reqwest::header::RANGE, format!("bytes={at}-{end}"))
                .timeout(std::time::Duration::from_secs(60)).send().await.map_err(|e| e.to_string())?;
            if !reply.status().is_success() {
                return Err(format!("the audio server said {}", reply.status()));
            }
            if total.is_none() {
                total = reply.headers().get(reqwest::header::CONTENT_RANGE).and_then(|v| v.to_str().ok())
                    .and_then(|v| v.rsplit('/').next()?.parse().ok());
            }
            let whole = reply.status() == reqwest::StatusCode::OK;
            let bytes = reply.bytes().await.map_err(|e| e.to_string())?;
            out.write_all(&bytes).await.map_err(|e| e.to_string())?;
            at += bytes.len() as u64;
            if at > MAX_SIZE {
                return Err("the song is too large".into());
            }
            if whole || bytes.is_empty() || total.is_some_and(|t| at >= t) || (total.is_none() && (bytes.len() as u64) < PIECE) {
                break;
            }
        }
        out.flush().await.map_err(|e| e.to_string())
    }.await;
    drop(out);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Couldn't fetch the song: {e}"));
    }
    std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
    tracing::info!("{}: fetched {source} ({} KB)", plugin.manifest.id, at / 1024);
    prune(&data_dir.join("cache").join("plugin-tracks"), cache_mb << 20);
    Ok(path)
}

/// Keep the cache under its size, dropping the songs played longest ago.
fn prune(root: &Path, limit: u64) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = std::fs::read_dir(root).into_iter().flatten().flatten()
        .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
        .filter_map(|f| {
            let m = f.metadata().ok().filter(|m| m.is_file())?;
            Some((m.modified().ok()?, m.len(), f.path()))
        })
        .collect();
    let mut size: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, path) in files {
        if size <= limit {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            size -= len;
        }
    }
}
