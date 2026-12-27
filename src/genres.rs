//! Genres for albums from the `genres` data providers. Tags are the truth:
//! a lookup only suggests; an admin accepts suggestions and they are written
//! into the files' GENRE tags (and noted, with their source, in the album's
//! Trill `album.nfo`).
//!
//! The batch job looks up every album with no genre and keeps each answer in
//! `metadata.db` as it comes, for review; nothing is written until it is
//! accepted. A job that a restart interrupts carries on afterwards, skipping
//! albums already looked up.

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

/// Stop the lookup (what it has found so far is kept).
pub fn cancel(lib: &Library) {
    lib.db.set_setting(RUNNING, None);
    CANCEL.store(true, Ordering::SeqCst);
}

const RUNNING: &str = "genre_lookup_running";

/// Carry on with a lookup a restart interrupted.
pub fn resume(lib: Arc<Library>) {
    if lib.db.get_setting(RUNNING).is_some() {
        tracing::info!("carrying on looking up genres");
        start(lib);
    }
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
    named(lib, album, al.title, al.artist, source, answer).await
}

/// For the batch job: the providers in order, but a provider that fails
/// (busy, offline) stops the lookup with an error, so the album is tried
/// again later rather than settling for a lesser answer or none.
async fn suggest_patiently(lib: &Arc<Library>, album: AlbumId) -> Result<Option<Suggestion>, String> {
    let Some(al) = lib.album(album) else { return Ok(None) };
    if al.kind != Kind::Music {
        return Ok(None);
    }
    for provider in crate::plugins::providers("genres") {
        if let Some(answer) = provider.provide("genres", json!({"artist": al.artist, "album": al.title})).await? {
            let found = named(lib, album, al.title.clone(), al.artist.clone(), provider.manifest.name.clone(), answer).await;
            if found.is_some() {
                return Ok(found);
            }
        }
    }
    Ok(None)
}

async fn named(lib: &Arc<Library>, album: AlbumId, title: String, artist: String, source: String, answer: serde_json::Value) -> Option<Suggestion> {
    let names: Vec<String> = answer["genres"].as_array()?.iter().filter_map(|g| g.as_str()).map(str::to_string).collect();
    let l2 = lib.clone();
    let mut genres: Vec<String> = tokio::task::spawn_blocking(move || names.iter().map(|n| tidy(&l2, n)).collect()).await.ok()?;
    let mut seen = std::collections::HashSet::new();
    genres.retain(|g| seen.insert(fold(g)));
    genres.truncate(3);
    (!genres.is_empty()).then(|| Suggestion { album_id: album, title, artist, genres, source })
}

pub fn albums_without_genres(lib: &Library) -> Vec<(AlbumId, String)> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT al.id, al.key FROM albums al LEFT JOIN artists ar ON ar.id = al.artist_id WHERE al.kind = 0 AND al.tracks > 0 AND al.dir_id IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM tracks t JOIN track_genres tg ON tg.track_id = t.id WHERE t.album_id = al.id)
             ORDER BY ar.sort, al.sort",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }).unwrap_or_else(|e| {
        tracing::warn!("couldn't list albums without genres: {e}");
        Vec::new()
    })
}

/// Look up genres for every album that has none. False if already running.
pub fn start(lib: Arc<Library>) -> bool {
    lib.db.set_setting(RUNNING, Some("1"));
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
        // Albums a provider failed on get two more tries, after a rest.
        let mut todo = albums;
        for round in 0..3 {
            if round > 0 && !todo.is_empty() && !CANCEL.load(Ordering::SeqCst) {
                STATUS.lock().current = format!("waiting to retry {} albums the services were too busy for", todo.len());
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
            let mut again = Vec::new();
            for (id, key) in todo {
                if CANCEL.load(Ordering::SeqCst) {
                    break;
                }
                // Looked up in the last month (found or not): don't ask again.
                if crate::toplists::suggestion(&key).is_some() {
                    STATUS.lock().checked += 1;
                    continue;
                }
                if let Some(al) = lib.album(id) {
                    STATUS.lock().current = format!("{}, {}", al.title, al.artist);
                }
                match suggest_patiently(&lib, id).await {
                    Ok(found) => {
                        crate::toplists::keep_suggestion(&key, found.as_ref().map(|s| json!({"genres": s.genres, "source": s.source})).as_ref());
                        let mut st = STATUS.lock();
                        st.checked += 1;
                        st.found += found.is_some() as usize;
                    }
                    Err(error) => {
                        tracing::debug!("genres for album {id} later: {error}");
                        again.push((id, key));
                    }
                }
            }
            todo = again;
        }
        if !CANCEL.load(Ordering::SeqCst) {
            lib.db.set_setting(RUNNING, None);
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

#[derive(Debug, Default, Serialize)]
pub struct Written {
    pub files: usize,
    pub albums: usize,
    /// Albums with files that couldn't be changed, and why.
    pub failed: Vec<Failure>,
    /// Files actually rewritten (the rest already had the genre), for the
    /// library to re-read.
    #[serde(skip)]
    pub paths: Vec<std::path::PathBuf>,
}

#[derive(Debug, Serialize)]
pub struct Failure {
    pub album_id: AlbumId,
    pub title: String,
    pub reason: String,
}

/// One write at a time (two clicks mustn't race over the same files).
static WRITING: Mutex<()> = Mutex::new(());

/// How far a write has got, for the page to follow.
#[derive(Clone, Debug, Default, Serialize)]
pub struct WriteProgress {
    pub running: bool,
    /// "writing", then "rescanning" while the library catches up.
    pub phase: &'static str,
    pub albums: usize,
    pub album: Option<AlbumId>,
    pub files_done: usize,
    pub files_total: usize,
    /// Albums written (or given up on) so far.
    pub finished: Vec<AlbumId>,
}

static PROGRESS: Mutex<WriteProgress> = Mutex::new(WriteProgress { running: false, phase: "", albums: 0, album: None, files_done: 0, files_total: 0, finished: Vec::new() });

pub fn write_progress() -> WriteProgress {
    PROGRESS.lock().clone()
}

/// The write is over (after the library has caught up).
pub fn write_finished() {
    let mut p = PROGRESS.lock();
    p.running = false;
    p.album = None;
}

pub fn write_rescanning() {
    let mut p = PROGRESS.lock();
    p.phase = "rescanning";
    p.album = None;
}

/// Write accepted genres into each album's files (and its Trill NFO). An
/// album whose files can't all be written is reported, and the rest carry on.
pub fn apply(lib: &Library, picks: &[(AlbumId, String, String)]) -> Written {
    let _one = WRITING.lock();
    *PROGRESS.lock() = WriteProgress { running: true, phase: "writing", albums: picks.len(), ..Default::default() };
    let mut out = Written::default();
    for (album, genre, source) in picks {
        let tracks = lib.album_track_ids(*album);
        {
            let mut p = PROGRESS.lock();
            p.album = Some(*album);
            p.files_done = 0;
            p.files_total = tracks.len();
        }
        let genre = genre.split(';').map(str::trim).filter(|g| !g.is_empty()).collect::<Vec<_>>().join("; ");
        if genre.is_empty() {
            continue;
        }
        let changes = crate::library::tagedit::TagChanges { genre: Some(genre.clone()), ..Default::default() };
        let mut problems = Vec::new();
        let mut done = 0;
        for t in tracks {
            let Some(path) = lib.track_path(t) else { continue };
            match crate::library::tagqueue::write_now(lib, &path, &changes) {
                Ok(true) => {
                    done += 1;
                    out.paths.push(path);
                }
                Ok(false) => done += 1,
                Err(e) => problems.push(e),
            }
            PROGRESS.lock().files_done += 1;
        }
        out.files += done;
        if !problems.is_empty() {
            let title = lib.album(*album).map(|a| a.title).unwrap_or_default();
            let more = if problems.len() > 1 { format!(" (and {} more files)", problems.len() - 1) } else { String::new() };
            let written = if done > 0 { format!(" The other {done} files were written.") } else { String::new() };
            out.failed.push(Failure { album_id: *album, title, reason: format!("{}{more}.{written}", problems[0]) });
        }
        PROGRESS.lock().finished.push(*album);
        if done == 0 {
            continue;
        }
        out.albums += 1;
        if let (Some(dir), Some(al)) = (crate::toplists::album_dir(lib, *album), lib.album(*album)) {
            let values: Vec<String> = genre.split("; ").map(str::to_string).collect();
            let from = if source.is_empty() { "edited by hand".to_string() } else { source.clone() };
            crate::toplists::nfo_fill(&dir.join(nfo::ALBUM), "album", &[("title", &al.title), ("artist", &al.artist)], "genre", &values,
                nfo::Source { field: "genre".into(), from, url: String::new(), fetched: nfo::now() }, false);
        }
    }
    out
}
