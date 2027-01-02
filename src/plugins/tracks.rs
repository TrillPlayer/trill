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
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let client = plugin.stream_client()?;
    let mut retry = false;
    let (path, bytes) = loop {
        let mut request = json!({"operation": "fetch", "id": key, "settings": plugin.values()});
        if retry {
            request["retry"] = json!(true);
        }
        let found = plugin.call(request).await?;
        let url = runtime::allowed_url(found["url"].as_str().unwrap_or_default(), &plugin.manifest.stream_hosts)
            .ok_or_else(|| format!("{} gave an address it isn't allowed to fetch from", plugin.manifest.name))?;
        let ext = found["ext"].as_str().filter(|e| FORMATS.contains(e)).ok_or("Unknown audio format")?;
        let path = dir.join(format!("{stem}.{ext}"));
        let retry_on_403 = !retry && found["retry_on_403"] == true;
        if let Some(bytes) = download(client, url, &path, found["size"].as_u64(), retry_on_403).await
            .map_err(|e| format!("Couldn't fetch the song: {e}"))? {
            break (path, bytes);
        }
        tracing::debug!("{id}: audio server refused {source}, asking for an alternative");
        retry = true;
    };
    tracing::info!("{id}: fetched {source} ({} KB)", bytes / 1024);
    prune(&data_dir.join("cache").join("plugin-tracks"), cache_mb << 20);
    Ok(path)
}

/// Return None only when the plugin can offer another stream. Discard
/// every piece of the rejected stream before starting again at byte zero.
async fn download(
    client: &reqwest::Client,
    url: reqwest::Url,
    path: &Path,
    mut total: Option<u64>,
    retry_on_403: bool,
) -> Result<Option<u64>, String> {
    use tokio::io::AsyncWriteExt;
    let part = path.with_added_extension(format!("{}.part", crate::security::random_hex(12)));
    let mut out = tokio::fs::File::create_new(&part).await.map_err(|e| e.to_string())?;
    let part = Temporary(part);
    let mut at = 0u64;
    loop {
        let end = at + PIECE - 1;
        let reply = client.get(url.clone()).header(reqwest::header::RANGE, format!("bytes={at}-{end}"))
            .timeout(std::time::Duration::from_secs(60)).send().await.map_err(|e| e.to_string())?;
        if retry_on_403 && reply.status() == reqwest::StatusCode::FORBIDDEN {
            return Ok(None);
        }
        if !reply.status().is_success() {
            return Err(format!("the audio server said {}", reply.status()));
        }
        if total.is_none() {
            total = reply.headers().get(reqwest::header::CONTENT_RANGE).and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next()?.parse().ok());
        }
        let whole = reply.status() == reqwest::StatusCode::OK;
        let mut reply = reply;
        let start = at;
        while let Some(chunk) = reply.chunk().await.map_err(|e| e.to_string())? {
            at += chunk.len() as u64;
            if at > MAX_SIZE || (!whole && at - start > PIECE) {
                return Err("the song is too large".into());
            }
            out.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        if whole || at == start || total.is_some_and(|t| at >= t) || (total.is_none() && at - start < PIECE) {
            break;
        }
    }
    // A song cut short would sit in the cache and be played and kept that way.
    if let Some(total) = total.filter(|&t| at < t) {
        return Err(format!("only {at} of {total} bytes arrived"));
    }
    out.flush().await.map_err(|e| e.to_string())?;
    drop(out);
    std::fs::rename(&part.0, path).map_err(|e| e.to_string())?;
    Ok(Some(at))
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

/// Suggested tags for keeping a song in the library: the plugin's
/// `details` (the song's album), else what Trill knows about it.
pub async fn details(plugin: &Arc<Plugin>, db: &Db, source: &str) -> Result<Value, String> {
    let key = source.strip_prefix(&prefix(&plugin.manifest.id)).ok_or("Not one of this plugin's songs")?;
    let meta = meta(db, source).ok_or("Trill doesn't know this song")?;
    let known = json!({"title": meta.title, "artist": meta.artist, "album": meta.album, "art": meta.art});
    let mut found = plugin.call(json!({"operation": "details", "id": key, "known": known})).await
        .unwrap_or_else(|e| { tracing::info!("{}: no details for {source}: {e}", plugin.manifest.id); known.clone() });
    for k in ["title", "artist", "album"] {
        if found[k].as_str().is_none_or(str::is_empty) {
            found[k] = known[k].clone();
        }
    }
    if found["album_artist"].as_str().is_none_or(str::is_empty) {
        found["album_artist"] = known["artist"].clone();
    }
    if found["art"].as_str().is_none() {
        found["art"] = known["art"].clone();
    }
    Ok(found)
}

/// The tags a kept song is written with.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct Keep {
    pub title: String,
    pub artist: String,
    pub album: String,
    #[serde(default)]
    pub album_artist: String,
    #[serde(default)]
    pub year: Option<u16>,
    #[serde(default)]
    pub track: Option<u32>,
    #[serde(default)]
    pub art: Option<String>,
}

/// A folder or file name from a tag.
fn component(s: &str) -> String {
    let clean: String = s.chars().map(|c| if c == '/' || c == '\\' || c.is_control() { ' ' } else { c }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = clean.trim_matches(|c: char| c == '.' || c.is_whitespace());
    clean.chars().take(120).collect()
}

/// Unlink only a file we created ourselves, including on cancellation.
struct Temporary(PathBuf);
impl Temporary {
    fn create(path: PathBuf, contents: &[u8]) -> Result<Self, String> {
        use std::io::Write;
        let mut f = std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
        let guard = Self(path);
        f.write_all(contents).map_err(|e| e.to_string())?;
        Ok(guard)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}

/// Folders made for a song, removed again (if still empty) unless it's kept.
struct NewFolders(Vec<PathBuf>);
impl NewFolders {
    fn create(folders: [&Path; 2]) -> Result<Self, String> {
        let mut made = Self(vec![]);
        for dir in folders {
            match std::fs::create_dir(dir) {
                Ok(()) => made.0.push(dir.to_path_buf()),
                Err(_) if dir.is_dir() => {}
                Err(e) => return Err(format!("Couldn't make {}: {e}", dir.display())),
            }
        }
        Ok(made)
    }
}
impl Drop for NewFolders {
    fn drop(&mut self) {
        for dir in self.0.iter().rev() { let _ = std::fs::remove_dir(dir); }
    }
}

fn write_tags(path: &Path, tags: &Keep, cover: Option<Vec<u8>>) -> Result<(), lofty::error::LoftyError> {
    use lofty::config::WriteOptions;
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::{Accessor, ItemKey, Tag};
    // By content: the temporary file's name doesn't say what it holds.
    let mut file = lofty::probe::Probe::open(path)?.guess_file_type()?.read()?;
    let mut tag = Tag::new(file.primary_tag_type());
    let set = |tag: &mut Tag, key: ItemKey, v: &str| {
        if !v.trim().is_empty() {
            tag.insert_text(key, v.trim().to_string());
        }
    };
    tag.set_title(tags.title.trim().to_string());
    tag.set_artist(tags.artist.trim().to_string());
    tag.set_album(tags.album.trim().to_string());
    set(&mut tag, ItemKey::AlbumArtist, if tags.album_artist.trim().is_empty() { &tags.artist } else { &tags.album_artist });
    if let Some(year) = tags.year {
        set(&mut tag, ItemKey::RecordingDate, &year.to_string());
    }
    if let Some(n) = tags.track.filter(|&n| n > 0) {
        tag.set_track(n);
    }
    if let Some(bytes) = cover {
        tag.push_picture(lofty::picture::Picture::new_unchecked(
            lofty::picture::PictureType::CoverFront,
            Some(lofty::picture::MimeType::Jpeg),
            None,
            bytes,
        ));
    }
    file.clear();
    file.insert_tag(tag);
    file.save_to_path(path, WriteOptions::default())?;
    Ok(())
}

/// The cached audio in a clean container, and whether it's Opus.
async fn rewrap(cached: &Path) -> Result<(Vec<u8>, bool), String> {
    use crate::audio::job::{Input, Job, Output, run_to_end};
    let ext = cached.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
    let opus = matches!(ext.as_str(), "webm" | "opus");
    let job = Job {
        input: Input::File { ext },
        output: if opus { Output::OggOpus } else { Output::Mp4 },
        seek_ms: 0,
        sound: None,
        strict: false,
    };
    let input = cached.to_path_buf();
    let work = tokio::task::spawn_blocking(move || run_to_end(&job, &input, 600 << 20));
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(180), work)
        .await
        .map_err(|_| "it took too long")?
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok((bytes, opus))
}

/// Keep a song in the music library: the cached audio, without
/// re-encoding, with the given tags and its cover written into the file, as
/// `<music folder>/<album artist>/<album>/<NN> <title>.m4a`. The library
/// picks it up like any new file.
pub async fn keep(plugin: &Arc<Plugin>, source: &str, tags: &Keep, cfg: &crate::config::Config) -> Result<PathBuf, String> {
    let root = cfg.library.music_dirs.first().ok_or("There's no music folder to keep it in")?.clone();
    let (title, album) = (component(&tags.title), component(&tags.album));
    let artist = component(if tags.album_artist.trim().is_empty() { &tags.artist } else { &tags.album_artist });
    if title.is_empty() || album.is_empty() || artist.is_empty() || tags.artist.trim().is_empty() {
        return Err("A kept song needs a title, artist and album".into());
    }
    let mut cached = fetch(plugin, source, &cfg.data_dir, cfg.plugins.track_cache_mb).await?;
    // Re-wrap the audio in the sandboxed worker (the cache file came from
    // the internet). A cached copy it can't read is fetched once more.
    let (bytes, opus) = match rewrap(&cached).await {
        Ok(done) => done,
        Err(e) => {
            tracing::warn!("couldn't read the cached copy of {source} ({e}), fetching it again");
            std::fs::remove_file(&cached).map_err(|e| e.to_string())?;
            cached = fetch(plugin, source, &cfg.data_dir, cfg.plugins.track_cache_mb).await?;
            rewrap(&cached).await.map_err(|e| format!("Couldn't save this song: {e}"))?
        }
    };
    let ext = if opus { "opus" } else { "m4a" };
    let dir = root.join(&artist).join(&album);
    for component in [root.join(&artist), dir.clone()] {
        if component.is_symlink() { return Err("Refusing to keep a song through a symbolic link".into()); }
    }
    let name = match tags.track.filter(|&n| n > 0) {
        Some(n) => format!("{n:02} {title}.{ext}"),
        None => format!("{title}.{ext}"),
    };
    let dest = dir.join(&name);
    if dest.exists() {
        return Err(format!("{} is already in the library", dest.display()));
    }
    let new_folder = std::fs::read_dir(&dir).map_or(true, |mut files| files.next().is_none());
    let _folders = NewFolders::create([&root.join(&artist), &dir])?;
    // The cover, from the plugin's image hosts only.
    let cover = match tags.art.as_deref().filter(|a| a.starts_with("https://")) {
        Some(url) => crate::artfetch::fetch_image(url).await,
        None => None,
    };
    let nonce = crate::security::random_hex(12);
    let part = Temporary::create(dir.join(format!(".{nonce}.keeping")), &bytes)?;
    let (path, tags, art) = (part.0.clone(), tags.clone(), cover.clone().filter(|_| !opus));
    tokio::task::spawn_blocking(move || write_tags(&path, &tags, art))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Couldn't tag this song: {e}"))?;
    crate::intake::rename_exclusive(&part.0, &dest).map_err(|e| e.to_string())?;
    if new_folder && let Some(bytes) = cover
        && let Ok(mut file) = std::fs::File::create_new(dir.join("cover.jpg")) {
        use std::io::Write;
        let _ = file.write_all(&bytes);
    }
    tracing::info!("kept {source} as {}", dest.display());
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::get};

    #[tokio::test]
    async fn rejected_piece_discards_partial_audio_before_retry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = reqwest::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let app = Router::new()
            .route("/first", get(|headers: axum::http::HeaderMap| async move {
                if headers["range"].to_str().unwrap().starts_with("bytes=0-") {
                    (StatusCode::PARTIAL_CONTENT, "old")
                } else {
                    (StatusCode::FORBIDDEN, "")
                }
            }))
            .route("/next", get(|| async { "new audio" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = std::env::temp_dir().join(crate::security::random_hex(12));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("song.m4a");
        let client = crate::http_client().no_proxy().build().unwrap();
        let first = base.join("first").unwrap();
        assert_eq!(download(&client, first.clone(), &path, Some(10), true).await.unwrap(), None);
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        assert!(download(&client, first, &path, Some(10), false).await.unwrap_err().contains("403"));
        assert_eq!(download(&client, base.join("next").unwrap(), &path, None, false).await.unwrap(), Some(9));
        assert_eq!(std::fs::read(&path).unwrap(), b"new audio");
        std::fs::remove_file(&path).unwrap();
        // Fewer bytes than the song has aren't a song.
        assert!(download(&client, base.join("next").unwrap(), &path, Some(10), false).await.unwrap_err().contains("only 9 of 10"));
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        std::fs::remove_dir(dir).unwrap();
        server.abort();
    }

    #[test]
    fn tags_a_file_whose_name_does_not_say_its_format() {
        use crate::audio::mux::{Mp4Audio, Ogg};
        use lofty::file::TaggedFileExt;
        use lofty::tag::Accessor;
        let mp4 = Mp4Audio { asc: vec![0x12, 0x10], timescale: 44100, channels: 2, rate: 44100,
            packets: vec![(vec![0x21, 0x10, 4, 0x60, 0x8c, 0x1c], 1024); 20], edit: None }.write().unwrap();
        let mut head = b"OpusHead\x01\x02\x38\x01".to_vec();
        head.extend_from_slice(&48000u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let opus = Ogg::opus(&head, &vec![vec![0xfc, 0xff, 0xfe]; 20], 0).unwrap();
        let tags = Keep { title: "Song".into(), artist: "Someone".into(), album: "Record".into(), album_artist: String::new(),
            year: Some(2011), track: Some(3), art: None };
        let dir = std::env::temp_dir().join(crate::security::random_hex(12));
        std::fs::create_dir(&dir).unwrap();
        for (bytes, ext) in [(mp4, "m4a"), (opus, "opus")] {
            let part = Temporary::create(dir.join(".abc.keeping"), &bytes).unwrap();
            // A cover makes the tag much bigger than any room left for it.
            write_tags(&part.0, &tags, Some(vec![0x55; 50_000])).unwrap();
            let kept = dir.join(format!("song.{ext}"));
            std::fs::rename(&part.0, &kept).unwrap();
            let file = lofty::read_from_path(&kept).unwrap();
            let tag = file.primary_tag().unwrap();
            assert_eq!((tag.title().as_deref(), tag.artist().as_deref(), tag.track()), (Some("Song"), Some("Someone"), Some(3)));
            if ext == "m4a" {
                // The index still points at the sound, not into the cover.
                let bytes = std::fs::read(&kept).unwrap();
                let find = |kind: &[u8]| bytes.windows(4).rposition(|w| w == kind).unwrap();
                let stco = find(b"stco");
                let offset = u32::from_be_bytes(bytes[stco + 12..stco + 16].try_into().unwrap());
                assert_eq!(offset as usize, find(b"mdat") + 4);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folders_go_again_unless_a_song_is_kept() {
        let root = std::env::temp_dir().join(crate::security::random_hex(12));
        std::fs::create_dir(&root).unwrap();
        let (artist, album) = (root.join("a"), root.join("a/b"));
        drop(NewFolders::create([&artist, &album]).unwrap());
        assert!(!artist.exists());
        let made = NewFolders::create([&artist, &album]).unwrap();
        std::fs::write(album.join("song"), b"x").unwrap();
        drop(made);
        assert!(album.join("song").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
