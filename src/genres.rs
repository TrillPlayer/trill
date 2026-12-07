//! Genres for albums from the `genres` data providers. Tags are the truth:
//! a lookup only suggests; an admin accepts suggestions and they are written
//! into the files' GENRE tags (and noted, with their source, in the album's
//! Trill `album.nfo`).
//!
//! The batch job looks up every album with no genre and keeps what it finds
//! in `metadata.db` for review; nothing is written until it is accepted.

use crate::library::{AlbumId, Kind, Library, fold, nfo};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Serialize)]
pub struct Suggestion {
    pub album_id: AlbumId,
    pub title: String,
    pub artist: String,
    pub genres: Vec<String>,
    pub source: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub running: bool,
    pub total: usize,
    pub checked: usize,
    pub found: usize,
    pub current: String,
}

static STATUS: Mutex<Status> = Mutex::new(Status { running: false, total: 0, checked: 0, found: 0, current: String::new() });
static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn status() -> Status {
    STATUS.lock().clone()
}

pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// "synth-pop" -> "Synth-Pop"; "r&b" -> "R&B"; "hip hop" -> "Hip-Hop" when
/// the library already spells it so.
fn tidy(lib: &Library, name: &str) -> String {
    let known: Option<String> = lib.db.read(|c| {
        c.query_row("SELECT name FROM genres g WHERE fold = ?1 OR replace(fold, '-', ' ') = replace(?1, '-', ' ')
                     ORDER BY (SELECT COUNT(*) FROM track_genres WHERE genre_id = g.id) DESC LIMIT 1", [fold(name)], |r| r.get(0))
            .map(Some).or_else(|e| if e == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(e) })
    }).ok().flatten();
    if let Some(k) = known {
        return k;
    }
    let mut out = String::new();
    let mut up = true;
    for c in name.trim().chars() {
        if up {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        up = c == ' ' || c == '-' || c == '/' || c == '&';
    }
    out.replace("R&b", "R&B").replace("Uk ", "UK ").replace("Edm", "EDM").replace("Idm", "IDM")
}

/// Ask the genre providers about one album (nothing is saved).
pub async fn suggest(lib: &Arc<Library>, album: AlbumId) -> Option<Suggestion> {
    let al = lib.album(album)?;
    if al.kind != Kind::Music {
        return None;
    }
    let (source, answer) = crate::plugins::ask("genres", json!({"artist": al.artist, "album": al.title})).await?;
    let names: Vec<String> = answer["genres"].as_array()?.iter().filter_map(|g| g.as_str()).map(str::to_string).collect();
    let l2 = lib.clone();
    let mut genres: Vec<String> = tokio::task::spawn_blocking(move || names.iter().map(|n| tidy(&l2, n)).collect()).await.ok()?;
    let mut seen = std::collections::HashSet::new();
    genres.retain(|g| seen.insert(fold(g)));
    genres.truncate(3);
    (!genres.is_empty()).then(|| Suggestion { album_id: album, title: al.title, artist: al.artist, genres, source })
}

fn albums_without_genres(lib: &Library) -> Vec<(AlbumId, String)> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT al.id, al.key FROM albums al WHERE al.kind = 0 AND al.tracks > 0
               AND NOT EXISTS(SELECT 1 FROM tracks t JOIN track_genres tg ON tg.track_id = t.id WHERE t.album_id = al.id)
             ORDER BY al.sort",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }).unwrap_or_default()
}

/// Look up genres for every album that has none. False if already running.
pub fn start(lib: Arc<Library>) -> bool {
    {
        let mut st = STATUS.lock();
        if st.running {
            return false;
        }
        *st = Status { running: true, ..Default::default() };
    }
    CANCEL.store(false, Ordering::SeqCst);
    tokio::spawn(async move {
        let l2 = lib.clone();
        let albums = tokio::task::spawn_blocking(move || albums_without_genres(&l2)).await.unwrap_or_default();
        STATUS.lock().total = albums.len();
        for (id, key) in albums {
            if CANCEL.load(Ordering::SeqCst) {
                break;
            }
            // Looked up in the last month (found or not): don't ask again.
            if crate::toplists::suggestion(&key).is_some() {
                let mut st = STATUS.lock();
                st.checked += 1;
                continue;
            }
            if let Some(al) = lib.album(id) {
                STATUS.lock().current = format!("{}, {}", al.title, al.artist);
            }
            let found = suggest(&lib, id).await;
            crate::toplists::keep_suggestion(&key, found.as_ref().map(|s| json!({"genres": s.genres, "source": s.source})).as_ref());
            let mut st = STATUS.lock();
            st.checked += 1;
            st.found += found.is_some() as usize;
        }
        let mut st = STATUS.lock();
        st.running = false;
        st.current.clear();
    });
    true
}

/// Suggestions waiting for review: albums that still have no genre.
pub fn pending(lib: &Library) -> Vec<Suggestion> {
    albums_without_genres(lib).into_iter().filter_map(|(id, key)| {
        let v = crate::toplists::suggestion(&key)??;
        let al = lib.album(id)?;
        Some(Suggestion {
            album_id: id, title: al.title, artist: al.artist,
            genres: v["genres"].as_array()?.iter().filter_map(|g| g.as_str().map(str::to_string)).collect(),
            source: v["source"].as_str().unwrap_or_default().to_string(),
        })
    }).filter(|s| !s.genres.is_empty()).collect()
}

/// Write accepted genres into each album's files (and its Trill NFO).
/// Returns how many files were written.
pub fn apply(lib: &Library, picks: &[(AlbumId, String, String)]) -> Result<usize, String> {
    let mut written = 0;
    for (album, genre, source) in picks {
        let genre = genre.split(';').map(str::trim).filter(|g| !g.is_empty()).collect::<Vec<_>>().join("; ");
        if genre.is_empty() {
            continue;
        }
        let changes = crate::library::tagedit::TagChanges { genre: Some(genre.clone()), ..Default::default() };
        for t in lib.album_track_ids(*album) {
            let path = lib.track_path(t).ok_or("track missing")?;
            crate::library::tagedit::write_tags(&path, &changes)?;
            written += 1;
        }
        if let (Some(dir), Some(al)) = (crate::toplists::album_dir(lib, *album), lib.album(*album)) {
            let values: Vec<String> = genre.split("; ").map(str::to_string).collect();
            let from = if source.is_empty() { "edited by hand".to_string() } else { source.clone() };
            crate::toplists::nfo_fill(&dir.join(nfo::ALBUM), "album", &[("title", &al.title), ("artist", &al.artist)], "genre", &values,
                nfo::Source { field: "genre".into(), from, url: String::new(), fetched: nfo::now() }, false);
        }
    }
    Ok(written)
}
