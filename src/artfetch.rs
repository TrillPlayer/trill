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
use std::time::Duration;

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

/// An album may have lost its cover (a new one was given up).
pub fn look_again(id: AlbumId) {
    HAS_ART.lock().remove(&id);
}

/// Albums with no cover at all (no folder image, nothing embedded):
/// (id, title, artist, kind, year). Blocking.
pub fn missing(lib: &Library) -> Vec<(AlbumId, String, String, Kind, u32)> {
    let rows: Vec<(AlbumId, Option<u32>)> = lib
        .db
        .read(|c| {
            let mut st = c.prepare("SELECT id, art_track FROM albums WHERE tracks > 0 AND dir_id IS NOT NULL ORDER BY kind, sort")?;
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
    crate::outbound::client()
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

/// A provider's candidate that is surely this album: the same title, and
/// the same artist (books are often tagged with the narrator where the
/// catalogue lists the author, so a distinctive 3+ word title is enough).
fn sure_match(o: &serde_json::Value, title: &str, artist: &str, book: bool) -> bool {
    let want = norm(title);
    let various = artist.is_empty() || artist.eq_ignore_ascii_case("various artists");
    norm(o["title"].as_str().unwrap_or("")) == want
        && o["score"].as_i64().is_none_or(|s| s >= 90)
        && (various || same_artist(artist, o["artist"].as_str().unwrap_or("")) || (book && want.split_whitespace().count() >= 3))
}

/// The first provider (in the chosen order) with a sure cover: (provider, image URL).
async fn find_cover(title: &str, artist: &str, book: bool) -> Option<(String, String)> {
    let input = serde_json::json!({"title": title, "artist": artist, "book": book});
    for plugin in crate::plugins::providers("artwork") {
        let Ok(Some(answer)) = plugin.provide("artwork", input.clone()).await else { continue };
        let source = plugin.manifest.name.clone();
        if let Some(url) = answer["options"].as_array().into_iter().flatten().find(|o| sure_match(o, title, artist, book)).and_then(|o| o["url"].as_str()) {
            return Some((source, url.to_string()));
        }
    }
    None
}

async fn download(c: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    if !crate::plugins::media_allowed(url) {
        tracing::warn!("artwork: URL isn't from a data provider's image host");
        return None;
    }
    let r = c.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    let b = crate::outbound::bounded(r, 16 << 20).await.ok()?;
    let (w, h) = dimensions(&b)?;
    safe_size(w, h).then_some(b)
}

pub(crate) fn safe_size(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && u64::from(w) * u64::from(h) <= 24_000_000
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
    // A virtual album spans folders. Never write art to its first song's directory.
    lib.dir(al.dir_id?).map(|d| d.path)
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
        run(lib.clone(), cache_dir, upgrade).await;
        // Open pages show the new covers.
        if { let st = STATUS.lock(); st.added + st.upgraded > 0 } {
            lib.bump_generation();
        }
        // Albums that gained a cover leave the Medic's list now.
        let _ = tokio::task::spawn_blocking(move || crate::medic::recheck_covers(&lib)).await;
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
            let mut st = c.prepare("SELECT id FROM albums WHERE tracks > 0 AND dir_id IS NOT NULL ORDER BY kind, sort")?;
            st.query_map([], |r| r.get(0))?.collect()
        })
        .unwrap_or_default();
    STATUS.lock().total = ids.len();
    let c = client();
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
        if let Some((source, u)) = find_cover(&al.title, &artist, book).await
            && let Some(b) = download(&c, &u).await
        {
            found = Some((source, b));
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
                    let l2 = lib.clone();
                    let saved = tokio::task::spawn_blocking(move || {
                        let _writing = crate::library::tagqueue::writing();
                        // Someone chose a cover while this one was looked for: theirs stays.
                        let now = art.and_then(|t| crate::library::artwork::original(&l2, t)).and_then(|(b, _)| dimensions(&b));
                        if now != have {
                            return Err(());
                        }
                        Ok(album_dir(&l2, id).map(|d| save(&d, &bytes, have.is_some())))
                    })
                    .await
                    .unwrap_or(Ok(None));
                    let Ok(saved) = saved else { continue };
                    match saved {
                        Some(Ok(())) => {
                            // Drop resized copies of the old art.
                            crate::library::artwork::forget(&cache_dir, id);
                            crate::library::coverqueue::changed(&lib);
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
    let free = free.map(str::trim).filter(|q| !q.is_empty());
    let input = serde_json::json!({"title": title, "artist": artist, "book": book, "query": free.unwrap_or("")});
    let want = norm(title);
    let mut out = vec![];
    for (source, answer) in crate::plugins::ask_all("artwork", input).await {
        let mut found: Vec<(u8, CoverOption)> = answer["options"].as_array().into_iter().flatten().filter_map(|o| {
            let name = o["title"].as_str().unwrap_or("").to_string();
            let by = o["artist"].as_str().unwrap_or("").to_string();
            let score = (norm(&name) == want) as u8 * 2 + same_artist(artist, &by) as u8;
            Some((score, CoverOption {
                source: source.clone(),
                year: o["year"].as_str().map(str::to_string),
                title: name,
                artist: by,
                thumb: o["thumb"].as_str()?.to_string(),
                url: o["url"].as_str()?.to_string(),
            }))
        }).collect();
        found.sort_by(|a, b| b.0.cmp(&a.0));
        out.extend(found.into_iter().take(8).map(|x| x.1));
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
