//! Find cover art for albums and audiobooks that have none, or only small
//! art. Runs as a background job started from Settings, Artwork.
//!
//! Sources, in order:
//!  1. Apple's catalogue (iTunes Search API): fast, large images, good for
//!     mainstream albums and audiobooks.
//!  2. MusicBrainz + the Cover Art Archive: broad, community-curated.
//!
//! A match needs the album title and artist to agree after normalising
//! ("(Deluxe Edition)", "- Single", punctuation and case are ignored).
//! Found art is saved as `cover.jpg` in the album's folder, where every app
//! will see it. When upgrading, the old file is kept as `cover.previous.jpg`.
//! Both services ask for gentle use, so requests are spaced out.

use crate::library::{AlbumId, Kind, Library};
use parking_lot::Mutex;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Art smaller than this (shortest side, px) can be upgraded.
pub const SMALL: u32 = 600;

#[derive(Serialize, Clone, Debug, Default)]
pub struct Outcome {
    pub album_id: AlbumId,
    pub album: String,
    pub artist: String,
    /// "added", "upgraded", "not found", "couldn't save"
    pub result: String,
    pub source: String,
    pub size: Option<(u32, u32)>,
    pub previous: Option<(u32, u32)>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Status {
    pub running: bool,
    pub mode: String,
    pub total: usize,
    pub checked: usize,
    pub added: usize,
    pub upgraded: usize,
    pub not_found: usize,
    pub current: String,
    pub started: i64,
    pub finished: i64,
    /// Most recent first.
    pub recent: Vec<Outcome>,
}

static STATUS: LazyLock<Mutex<Status>> = LazyLock::new(|| Mutex::new(Status::default()));
static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn status() -> Status {
    STATUS.lock().clone()
}

/// Albums known to have art. Checking means opening files, so it's done
/// once (after each scan, in the background); only albums still without
/// art are looked at again.
static HAS_ART: LazyLock<Mutex<std::collections::HashSet<AlbumId>>> = LazyLock::new(Default::default);

/// Albums with no cover at all (no folder image, nothing embedded):
/// (id, title, artist, kind, year). Blocking.
pub fn missing(lib: &Library) -> Vec<(AlbumId, String, String, Kind, u32)> {
    let rows: Vec<(AlbumId, Option<u32>)> = lib
        .db
        .read(|c| {
            let mut st = c.prepare("SELECT id, art_track FROM albums WHERE tracks > 0 ORDER BY kind, sort")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        })
        .unwrap_or_default();
    let known = HAS_ART.lock().clone();
    let mut out = vec![];
    for (id, art) in rows {
        if known.contains(&id) {
            continue;
        }
        if art.and_then(|t| crate::library::artwork::original(lib, t)).is_some() {
            HAS_ART.lock().insert(id);
        } else if let Some(al) = lib.album(id) {
            out.push((id, al.title, al.artist, al.kind, al.year as u32));
        }
    }
    out
}

pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
}

/// Normalise a title or name for comparison.
pub fn norm(s: &str) -> String {
    let mut s = s.to_lowercase();
    // Drop bracketed edition notes and " - Single"/" - EP" suffixes.
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let (Some(a), Some(b)) = (s.find(open), s.find(close)) {
            if b <= a {
                break;
            }
            s.replace_range(a..=b, " ");
        }
    }
    for suffix in [" - single", " - ep", " (unabridged)", " unabridged"] {
        if let Some(x) = s.strip_suffix(suffix) {
            s = x.to_string();
        }
    }
    let s = s.replace('&', " and ");
    deunicode::deunicode(&s).chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn same_artist(want: &str, got: &str) -> bool {
    let (w, g) = (norm(want), norm(got));
    !w.is_empty() && (w == g || g.contains(&w) || w.contains(&g) && g.len() > 3)
}

/// Pixel size of an image, from its header.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()
}

struct Pacer {
    last: Option<Instant>,
    gap: Duration,
}

impl Pacer {
    async fn wait(&mut self) {
        if let Some(l) = self.last {
            let e = l.elapsed();
            if e < self.gap {
                tokio::time::sleep(self.gap - e).await;
            }
        }
        self.last = Some(Instant::now());
    }
}

async fn from_apple(c: &reqwest::Client, pace: &mut Pacer, title: &str, artist: &str, book: bool) -> Option<String> {
    pace.wait().await;
    let various = artist.eq_ignore_ascii_case("various artists");
    let term = if various { title.to_string() } else { format!("{artist} {title}") };
    let (media, entity) = if book { ("audiobook", "audiobook") } else { ("music", "album") };
    let v: serde_json::Value = c
        .get("https://itunes.apple.com/search")
        .query(&[("term", term.as_str()), ("media", media), ("entity", entity), ("limit", "15")])
        .send()
        .await
        .ok()?
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    let want = norm(title);
    for r in v["results"].as_array()? {
        let name = r["collectionName"].as_str().unwrap_or("");
        let by = r["artistName"].as_str().unwrap_or("");
        // Audiobooks are often tagged with the narrator, Apple lists the
        // author: an exact, distinctive title (3+ words) is enough for books.
        let title_ok = norm(name) == want;
        let artist_ok = same_artist(artist, by) || (book && want.split_whitespace().count() >= 3);
        if !title_ok || !artist_ok {
            continue;
        }
        let small = r["artworkUrl100"].as_str()?;
        return Some(small.replace("100x100bb", "1400x1400bb"));
    }
    None
}

async fn from_musicbrainz(c: &reqwest::Client, pace: &mut Pacer, title: &str, artist: &str) -> Option<String> {
    pace.wait().await;
    let esc = |s: &str| s.replace('"', "");
    let q = if artist.is_empty() || artist.eq_ignore_ascii_case("various artists") {
        format!("releasegroup:\"{}\"", esc(title))
    } else {
        format!("releasegroup:\"{}\" AND artist:\"{}\"", esc(title), esc(artist))
    };
    let v: serde_json::Value = c
        .get("https://musicbrainz.org/ws/2/release-group/")
        .query(&[("query", q.as_str()), ("fmt", "json"), ("limit", "5")])
        .send()
        .await
        .ok()?
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    let want = norm(title);
    for g in v["release-groups"].as_array()? {
        if g["score"].as_i64().unwrap_or(0) < 90 || norm(g["title"].as_str().unwrap_or("")) != want {
            continue;
        }
        let id = g["id"].as_str()?;
        return Some(format!("https://coverartarchive.org/release-group/{id}/front-1200"));
    }
    None
}

async fn download(c: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let r = c.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    let b = r.bytes().await.ok()?.to_vec();
    dimensions(&b).map(|_| b)
}

/// Does the album's folder also hold tracks from other albums?
fn shared_folder(lib: &Library, album: AlbumId) -> bool {
    lib.db
        .read(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM tracks t JOIN albums al ON al.id = ?1 WHERE t.album_id <> al.id
                   AND t.dir_id IN (SELECT dir_id FROM tracks WHERE album_id = al.id))",
                [album],
                |r| r.get::<_, bool>(0),
            )
        })
        .unwrap_or(true)
}

/// Where an album's folder art lives.
fn album_dir(lib: &Library, album: AlbumId) -> Option<PathBuf> {
    let al = lib.album(album)?;
    if let Some(d) = al.dir_id.and_then(|d| lib.dir(d)) {
        return Some(d.path);
    }
    let t = lib.track(al.art_track?)?;
    t.path.parent().map(|p| p.to_path_buf())
}

fn save(dir: &std::path::Path, bytes: &[u8], upgrading: bool) -> std::io::Result<()> {
    let cover = dir.join("cover.jpg");
    if upgrading && cover.exists() {
        let keep = dir.join("cover.previous.jpg");
        if !keep.exists() {
            std::fs::rename(&cover, &keep)?;
        }
    }
    // Save as JPEG whatever the source format, so "cover.jpg" is honest.
    if bytes.starts_with(&[0xFF, 0xD8]) {
        std::fs::write(&cover, bytes)
    } else {
        let img = image::load_from_memory(bytes).map_err(std::io::Error::other)?;
        let mut out = std::io::Cursor::new(Vec::new());
        img.to_rgb8().write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)).map_err(std::io::Error::other)?;
        std::fs::write(&cover, out.into_inner())
    }
}

/// Start the job. `upgrade`: also replace art smaller than `SMALL` px.
/// Returns false if a job is already running.
pub fn start(lib: Arc<Library>, cache_dir: PathBuf, upgrade: bool) -> bool {
    {
        let mut st = STATUS.lock();
        if st.running {
            return false;
        }
        *st = Status { running: true, mode: if upgrade { "upgrade".into() } else { "missing".into() }, started: chrono::Utc::now().timestamp(), ..Default::default() };
    }
    CANCEL.store(false, Ordering::SeqCst);
    tokio::spawn(async move {
        run(lib, cache_dir, upgrade).await;
        let mut st = STATUS.lock();
        st.running = false;
        st.current.clear();
        st.finished = chrono::Utc::now().timestamp();
        tracing::info!("artwork: checked {}, added {}, upgraded {}, not found {}", st.checked, st.added, st.upgraded, st.not_found);
    });
    true
}

async fn run(lib: Arc<Library>, cache_dir: PathBuf, upgrade: bool) {
    let ids: Vec<AlbumId> = lib
        .db
        .read(|c| {
            let mut st = c.prepare("SELECT id FROM albums WHERE tracks > 0 ORDER BY kind, sort")?;
            st.query_map([], |r| r.get(0))?.collect()
        })
        .unwrap_or_default();
    STATUS.lock().total = ids.len();
    let c = client();
    let mut apple = Pacer { last: None, gap: Duration::from_millis(3200) };
    let mut mb = Pacer { last: None, gap: Duration::from_millis(1100) };
    for id in ids {
        if CANCEL.load(Ordering::SeqCst) {
            break;
        }
        let Some(al) = lib.album(id) else { continue };
        {
            let mut st = STATUS.lock();
            st.checked += 1;
            st.current = format!("{}, {}", al.title, al.artist);
        }
        // What does it have now?
        let l2 = lib.clone();
        let art = al.art_track;
        let have = tokio::task::spawn_blocking(move || art.and_then(|t| crate::library::artwork::original(&l2, t)).and_then(|(b, _)| dimensions(&b)))
            .await
            .ok()
            .flatten();
        let small = have.map(|(w, h)| w.min(h) < SMALL).unwrap_or(false);
        if have.is_some() && !(upgrade && small) {
            continue;
        }
        // Title-only matches are guesswork (an untagged folder called "Loose"
        // isn't Nelly Furtado's album), so an artist is required.
        if al.title.trim().is_empty() || al.artist.trim().is_empty() || al.artist == "No Artist" {
            continue;
        }
        // A folder holding several albums can't take one album's cover.jpg.
        if shared_folder(&lib, id) {
            continue;
        }
        let book = al.kind == Kind::Audiobook;
        let artist = al.artist.clone();
        let mut found: Option<(String, Vec<u8>)> = None;
        if let Some(u) = from_apple(&c, &mut apple, &al.title, &artist, book).await
            && let Some(b) = download(&c, &u).await
        {
            found = Some(("Apple".into(), b));
        }
        if found.is_none()
            && !book
            && let Some(u) = from_musicbrainz(&c, &mut mb, &al.title, &artist).await
            && let Some(b) = download(&c, &u).await
        {
            found = Some(("Cover Art Archive".into(), b));
        }
        let mut out = Outcome { album_id: id, album: al.title.clone(), artist: al.artist.clone(), previous: have, ..Default::default() };
        match found {
            None => {
                out.result = "not found".into();
                STATUS.lock().not_found += 1;
            }
            Some((source, bytes)) => {
                let size = dimensions(&bytes);
                out.source = source;
                out.size = size;
                let better = match (have, size) {
                    (None, _) => true,
                    (Some((w, h)), Some((nw, nh))) => nw.min(nh) as f32 >= w.min(h) as f32 * 1.5,
                    _ => false,
                };
                if !better {
                    out.result = "no bigger art found".into();
                    STATUS.lock().not_found += 1;
                } else {
                    let saved = album_dir(&lib, id).map(|d| save(&d, &bytes, have.is_some()));
                    match saved {
                        Some(Ok(())) => {
                            // Drop resized copies of the old art.
                            if let Ok(rd) = std::fs::read_dir(&cache_dir) {
                                let prefix = format!("{id}_");
                                for e in rd.flatten() {
                                    if e.file_name().to_string_lossy().starts_with(&prefix) {
                                        let _ = std::fs::remove_file(e.path());
                                    }
                                }
                            }
                            let mut st = STATUS.lock();
                            if have.is_some() {
                                out.result = "upgraded".into();
                                st.upgraded += 1;
                            } else {
                                out.result = "added".into();
                                st.added += 1;
                            }
                        }
                        Some(Err(e)) => {
                            tracing::warn!("artwork for {}: couldn't save: {e}", al.title);
                            out.result = "couldn't save".into();
                        }
                        None => out.result = "couldn't save".into(),
                    }
                }
            }
        }
        let mut st = STATUS.lock();
        st.recent.insert(0, out);
        st.recent.truncate(200);
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct CoverOption {
    pub source: String,
    pub title: String,
    pub artist: String,
    /// Small preview.
    pub thumb: String,
    /// The large image to save.
    pub url: String,
    pub year: Option<String>,
}

/// Candidate covers for an album from Apple and the Cover Art Archive, best
/// matches first (for picking by hand, so looser than the automatic search).
/// Covers to choose from for an album. `free`: search for these words
/// instead of the album's own title and artist (the tags stay as they are).
pub async fn options(title: &str, artist: &str, book: bool, free: Option<&str>) -> Vec<CoverOption> {
    let c = client();
    let mut out = vec![];
    let free = free.map(str::trim).filter(|q| !q.is_empty());
    let term = match free {
        Some(q) => q.to_string(),
        None if artist.is_empty() || artist.eq_ignore_ascii_case("various artists") => title.to_string(),
        None => format!("{artist} {title}"),
    };
    let (media, entity) = if book { ("audiobook", "audiobook") } else { ("music", "album") };
    let want = norm(title);
    if let Ok(r) = c.get("https://itunes.apple.com/search").query(&[("term", term.as_str()), ("media", media), ("entity", entity), ("limit", "25")]).send().await
        && let Ok(b) = r.bytes().await
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b)
    {
        let mut found: Vec<(u8, CoverOption)> = v["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let small = r["artworkUrl100"].as_str()?;
                let name = r["collectionName"].as_str().unwrap_or("").to_string();
                let by = r["artistName"].as_str().unwrap_or("").to_string();
                let score = (norm(&name) == want) as u8 * 2 + same_artist(artist, &by) as u8;
                Some((score, CoverOption {
                    source: "Apple".into(),
                    year: r["releaseDate"].as_str().map(|d| d.chars().take(4).collect()),
                    title: name,
                    artist: by,
                    thumb: small.replace("100x100bb", "300x300bb"),
                    url: small.replace("100x100bb", "1400x1400bb"),
                }))
            })
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0));
        out.extend(found.into_iter().take(8).map(|x| x.1));
    }
    if !book {
        let esc = |s: &str| s.replace('"', "");
        let q = if let Some(q) = free {
            esc(q)
        } else if artist.is_empty() {
            format!("releasegroup:\"{}\"", esc(title))
        } else {
            format!("releasegroup:\"{}\" AND artist:\"{}\"", esc(title), esc(artist))
        };
        if let Ok(r) = c.get("https://musicbrainz.org/ws/2/release-group/").query(&[("query", q.as_str()), ("fmt", "json"), ("limit", "6")]).send().await
            && let Ok(b) = r.bytes().await
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b)
        {
            for g in v["release-groups"].as_array().into_iter().flatten().take(5) {
                let Some(id) = g["id"].as_str() else { continue };
                let by = g["artist-credit"].as_array().and_then(|a| a.first()).and_then(|a| a["name"].as_str()).unwrap_or("").to_string();
                out.push(CoverOption {
                    source: "Cover Art Archive".into(),
                    title: g["title"].as_str().unwrap_or("").to_string(),
                    artist: by,
                    thumb: format!("https://coverartarchive.org/release-group/{id}/front-250"),
                    url: format!("https://coverartarchive.org/release-group/{id}/front-1200"),
                    year: g["first-release-date"].as_str().map(|d| d.chars().take(4).collect()),
                });
            }
        }
    }
    out
}

/// Download an image (for a cover picked by hand).
pub async fn fetch_image(url: &str) -> Option<Vec<u8>> {
    download(&client(), url).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalise() {
        assert_eq!(norm("Random Access Memories (Deluxe Edition)"), "random access memories");
        assert_eq!(norm("Sour - Single"), "sour");
        assert_eq!(norm("Rock & Roll"), "rock and roll");
        assert_eq!(norm("Café del Mar"), "cafe del mar");
        assert!(same_artist("Daft Punk", "Daft Punk"));
        assert!(same_artist("Beyoncé", "Beyonce"));
        assert!(!same_artist("Muse", "Elvis"));
    }
}
