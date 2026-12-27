//! What Trill knows about artists, albums and book series beyond their
//! tags: most-played songs, similar artists, introductions, photos and book
//! descriptions, all from the data providers (Settings → Plugins).
//!
//! Introductions go in Kodi-style `artist.nfo` / `album.nfo` files next to
//! the music when Trill can tell which folder is the artist's (and any NFO
//! already there is read first). Every answer — from a provider or an NFO,
//! and lookups that found nothing — is also kept in `metadata.db`, apart
//! from the music database, so a page seen before never waits on the disk
//! or the network: whatever is kept is shown at once, however old, and a
//! stale entry is refreshed in the background (one refresh per entry at a
//! time). Kept introductions are checked against their NFO in the
//! background at most every ten minutes, so edits to an NFO still show.
//! Found articles and credits are kept a year before a refresh, misses a
//! week to a month, popularity lists a week or a month. `ahead` can fetch the
//! whole library's charts in the background, and scores songs for mixes.
//!
//! Top tracks are matched to the library by title, ignoring edition notes
//! ("Remastered", "Live", "feat. …"), then more loosely: spacing and
//! punctuation ("Single-Handed"), a dropped "g" ("Steppin'"), a leading
//! "The", a movement named with its work and composer ("Glass: Glassworks:
//! Opening" is "Opening" on Glassworks) and a bracketed second name. Songs
//! not in the library are kept, so they can be shown as missing.

use crate::library::{AlbumId, Library, TrackId, fold, nfo};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub mod ahead;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS artist_top(artist_fold TEXT PRIMARY KEY, source TEXT NOT NULL, fetched INTEGER NOT NULL,
  refresh_after INTEGER NOT NULL, tracks TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS artist_pages(source TEXT NOT NULL, artist_fold TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL DEFAULT '',
  by_songs INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(source, artist_fold)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS artist_info(artist_fold TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS artist_albums(artist_fold TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS book_extra(album_key TEXT PRIMARY KEY, synopsis TEXT, source TEXT, fetched INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS genre_suggestions(album_key TEXT PRIMARY KEY, checked INTEGER NOT NULL, info TEXT);
CREATE TABLE IF NOT EXISTS album_pop(album_key TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS album_info(album_key TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS album_article(album_key TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS album_details(album_key TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS file_checks(path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL, ape_bad INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reports(name TEXT PRIMARY KEY, at INTEGER NOT NULL, json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS intros(key TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
"#;

/// The last saved copy of a report (such as the Medic's), as JSON.
pub fn report(name: &str) -> Option<String> {
    read(|c| c.query_row("SELECT json FROM reports WHERE name = ?1", [name], |r| r.get(0)).optional()).flatten()
}

pub fn keep_report(name: &str, json: &str) {
    with(|c| c.execute("INSERT OR REPLACE INTO reports(name, at, json) VALUES(?1, ?2, ?3)", rusqlite::params![name, now(), json]));
}

// ------------------------------------------------------------------ metadata.db

static STORE: OnceLock<parking_lot::Mutex<Connection>> = OnceLock::new();
/// A second connection for lookups, so they never queue behind a long write.
static READER: OnceLock<parking_lot::Mutex<Connection>> = OnceLock::new();

/// Open `metadata.db` (once, at startup), moving over what the music
/// database used to cache.
pub fn open(path: &Path, music: &crate::library::Db) -> Result<(), String> {
    let mut c = Connection::open(path).map_err(|e| e.to_string())?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=10000;").map_err(|e| e.to_string())?;
    c.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
    // The Medic's audio conversions are gone; drop the last one's report.
    c.execute("DELETE FROM reports WHERE name = 'medic.audio'", []).map_err(|e| e.to_string())?;
    for (table, columns) in [
        ("artist_top", "artist_fold, source, fetched, refresh_after, tracks"),
        ("artist_info", "artist_fold, fetched, refresh_after, info"),
        ("book_extra", "album_key, synopsis, source, fetched"),
    ] {
        let rows: Vec<Vec<rusqlite::types::Value>> = music.read(|m| {
            if !m.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?.exists([table])? {
                return Ok(Vec::new());
            }
            let n = columns.split(',').count();
            let mut st = m.prepare(&format!("SELECT {columns} FROM {table}"))?;
            st.query_map([], |r| (0..n).map(|i| r.get(i)).collect())?.collect()
        }).map_err(|e: rusqlite::Error| e.to_string())?;
        if !rows.is_empty() {
            let tx = c.transaction().map_err(|e| e.to_string())?;
            let marks = vec!["?"; columns.split(',').count()].join(", ");
            for row in &rows {
                tx.execute(&format!("INSERT OR IGNORE INTO {table}({columns}) VALUES({marks})"), rusqlite::params_from_iter(row)).map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
            tracing::info!("moved {} {table} rows into {}", rows.len(), path.display());
        }
        music.write(|m| m.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))).map_err(|e| e.to_string())?;
    }
    let _ = STORE.set(parking_lot::Mutex::new(c));
    let r = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| e.to_string())?;
    r.execute_batch("PRAGMA busy_timeout=10000;").map_err(|e| e.to_string())?;
    let _ = READER.set(parking_lot::Mutex::new(r));
    Ok(())
}

/// Read from `metadata.db` without waiting for writes (WAL).
pub(crate) fn read<T>(f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
    let Some(reader) = READER.get() else { return with(f) };
    match f(&reader.lock()) {
        Ok(v) => Some(v),
        Err(error) => {
            tracing::warn!("metadata.db: {error}");
            None
        }
    }
}

/// Keys being refreshed in the background.
static REFRESHING: OnceLock<parking_lot::Mutex<std::collections::HashSet<String>>> = OnceLock::new();

/// Run `work` in the background unless a refresh of `key` is already running.
fn refresh(key: String, work: impl std::future::Future<Output = ()> + Send + 'static) -> bool {
    struct Done(String);
    impl Drop for Done {
        fn drop(&mut self) {
            REFRESHING.get_or_init(Default::default).lock().remove(&self.0);
        }
    }
    if !REFRESHING.get_or_init(Default::default).lock().insert(key.clone()) {
        return false;
    }
    let done = Done(key);
    tokio::spawn(async move {
        let _done = done;
        work.await;
    });
    true
}

/// When each kept introduction was last checked against its NFO.
static CHECKED: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, std::time::Instant>>> = OnceLock::new();

/// Check a kept introduction again in the background, at most every ten minutes.
fn recheck(key: String, work: impl std::future::Future<Output = ()> + Send + 'static) {
    {
        let mut checked = CHECKED.get_or_init(Default::default).lock();
        if checked.get(&key).is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(600)) {
            return;
        }
        checked.insert(key.clone(), std::time::Instant::now());
    }
    refresh(key, work);
}

pub(crate) fn with<T>(f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
    let store = STORE.get()?;
    match f(&store.lock()) {
        Ok(v) => Some(v),
        Err(error) => {
            tracing::warn!("metadata.db: {error}");
            None
        }
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A cached JSON entry and whether it is due a refresh.
fn cached(table: &str, key_col: &str, key: &str) -> Option<(Value, bool)> {
    read(|c| {
        c.query_row(&format!("SELECT info, refresh_after FROM {table} WHERE {key_col} = ?1"), [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional()
    })
    .flatten()
    .and_then(|(j, after)| Some((serde_json::from_str(&j).ok()?, now() >= after)))
}

fn keep(table: &str, key_col: &str, key: &str, value: &Value, days: i64) {
    let t = now();
    with(|c| c.execute(
        &format!("INSERT OR REPLACE INTO {table}({key_col}, fetched, refresh_after, info) VALUES(?1, ?2, ?3, ?4)"),
        rusqlite::params![key, t, t + days * 86400, value.to_string()],
    ));
}

/// Keep an answer for `days`. When a provider failed while it was put together
/// (`since`: when that began), ask again in an hour instead, and leave what
/// was kept before as it was.
fn keep_answer(table: &str, key_col: &str, key: &str, value: &Value, days: i64, kinds: &[&str], since: i64) {
    if !crate::plugins::failed_since(kinds, since) {
        return keep(table, key_col, key, value, days);
    }
    let t = now();
    with(|c| c.execute(
        &format!("INSERT INTO {table}({key_col}, fetched, refresh_after, info) VALUES(?1, ?2, ?3, ?4)
                  ON CONFLICT({key_col}) DO UPDATE SET refresh_after = excluded.refresh_after"),
        rusqlite::params![key, t, t + RETRY, value.to_string()],
    ));
}

/// A genre lookup's result for an album: `Some(None)` when it found nothing
/// (in the last month), `None` when it hasn't been looked up.
pub fn suggestion(album_key: &str) -> Option<Option<Value>> {
    let (checked, info): (i64, Option<String>) = read(|c| c.query_row(
        "SELECT checked, info FROM genre_suggestions WHERE album_key = ?1", [album_key], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()).flatten()?;
    match info {
        Some(j) => Some(serde_json::from_str(&j).ok()),
        None if now() - checked < 30 * 86400 => Some(None),
        None => None,
    }
}

pub fn keep_suggestion(album_key: &str, value: Option<&Value>) {
    with(|c| c.execute("INSERT OR REPLACE INTO genre_suggestions(album_key, checked, info) VALUES(?1, ?2, ?3)",
        rusqlite::params![album_key, now(), value.map(|v| v.to_string())]));
}

// ------------------------------------------------------------------ NFO folders

/// The artist's own folder ("Music/ABBA" above "Music/ABBA/Arrival"), if
/// their albums all sit under one folder named after them.
pub fn artist_dir(lib: &Library, artist_id: u32) -> Option<PathBuf> {
    let (name, dirs): (String, Vec<String>) = lib.db.read(|c| {
        let name: String = c.query_row("SELECT name FROM artists WHERE id = ?1", [artist_id], |r| r.get(0))?;
        let mut st = c.prepare("SELECT DISTINCT d.path FROM tracks t JOIN albums al ON al.id = t.album_id JOIN dirs d ON d.id = t.dir_id WHERE al.artist_id = ?1")?;
        let dirs = st.query_map([artist_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok((name, dirs))
    }).ok()?;
    let want = fold(&name);
    if want.is_empty() || want == "various artists" {
        return None;
    }
    let mut found: Option<PathBuf> = None;
    for d in dirs {
        // Start above the album folder: "Blur/Blur" is the album, "Blur" the artist.
        let Some(dir) = Path::new(&d).ancestors().skip(1).take(3).find(|a| a.file_name().is_some_and(|n| fold(&n.to_string_lossy()) == want)) else { continue };
        match &found {
            None => found = Some(dir.to_path_buf()),
            Some(f) if f == dir => {}
            Some(_) => return None,
        }
    }
    found
}

/// The album's own folder, unless it shares it with other albums.
pub fn album_dir(lib: &Library, album: AlbumId) -> Option<PathBuf> {
    let shared = lib.db.read(|c| c.query_row(
        "SELECT EXISTS(SELECT 1 FROM tracks t WHERE t.album_id <> ?1 AND t.dir_id IN (SELECT dir_id FROM tracks WHERE album_id = ?1))",
        [album], |r| r.get::<_, bool>(0),
    )).unwrap_or(true);
    if shared {
        return None;
    }
    let al = lib.album(album)?;
    if let Some(d) = al.dir_id.and_then(|d| lib.dir(d)) {
        return Some(d.path);
    }
    lib.track(al.art_track?)?.path.parent().map(Path::to_path_buf)
}

/// Save one field (with where it came from) into a Trill NFO. Someone
/// else's NFO is never changed; nor is a field already there.
/// `identity`: fields a new NFO starts with ("title", "artist").
pub(crate) fn nfo_fill(path: &Path, root: &str, identity: &[(&str, &str)], name: &str, values: &[String], source: nfo::Source, fill_only: bool) -> bool {
    let Some(mut doc) = nfo::editable(path, root) else { return false };
    if fill_only && !doc.get_all(name).is_empty() {
        return false;
    }
    for (k, v) in identity {
        if doc.get(k).is_none() && !v.is_empty() {
            doc.set(k, v);
        }
    }
    doc.set_all(name, values);
    doc.set_source(source);
    match doc.write(path) {
        Ok(written) => written,
        Err(error) => {
            tracing::warn!("couldn't write {}: {error}", path.display());
            false
        }
    }
}

// ------------------------------------------------------------------ top tracks

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TopTrack {
    pub rank: usize,
    pub title: String,
    /// Popularity score (Deezer), for display.
    pub plays: Option<u64>,
    pub album: Option<String>,
    /// Explicit: the provider's word for a song we don't have, the library's
    /// for one we do. None when the provider doesn't say.
    #[serde(default)]
    pub explicit: Option<bool>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    #[serde(flatten)]
    pub top: TopTrack,
    /// The library's copy, if we have one.
    pub track_id: Option<TrackId>,
    pub album_id: Option<u32>,
    pub local_album: Option<String>,
    pub duration: Option<f64>,
    /// A whole work (a best-known list names works, not movements): all
    /// its parts on that album, in order, starting with `track_id`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<TrackId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
}

/// "Song (feat. X) - 2011 Remaster [Live]" -> "song"
pub fn norm_title(t: &str) -> String {
    tidy(&cut_edition(&unbracket(t)))
}

/// The title without bracketed notes or a trailing "feat. …". An unclosed
/// bracket runs to the end; "(Pt. 2)" is kept, as it names a different song.
fn unbracket(t: &str) -> String {
    let mut s = t.to_lowercase();
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        while let Some(a) = s.find(open) {
            let Some(b) = s[a..].find(close).map(|b| a + b) else {
                s.truncate(a);
                break;
            };
            let inner = s[a + 1..b].trim().to_string();
            let part = ["pt.", "pt ", "part "].iter().any(|p| inner.starts_with(p));
            s.replace_range(a..=b, &if part { format!(" {inner} ") } else { " ".to_string() });
        }
    }
    for feat in [" feat. ", " ft. ", " featuring "] {
        if let Some(i) = s.find(feat) {
            s.truncate(i);
        }
    }
    s
}

/// "Song - 2011 Remaster" -> "Song".
fn cut_edition(s: &str) -> String {
    s.split(" - ").next().unwrap_or(s).to_string()
}

/// Lowercase words, without punctuation: "&" is "and" and "Pt." is "part".
fn tidy(s: &str) -> String {
    let s = deunicode::deunicode(&s.to_lowercase().replace('&', " and "));
    s.split_whitespace()
        .map(|w| {
            let w: String = w.chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect();
            if w == "pt" { "part".to_string() } else { w }
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A normalised title without a leading article.
pub(crate) fn bare_title(t: &str) -> &str {
    ["the ", "a ", "an "].iter().find_map(|a| t.strip_prefix(a).filter(|r| !r.is_empty())).unwrap_or(t)
}

/// Without spaces, and "-ing" as "-in'": "Single-Handed", "1, 2, 3, 4",
/// "Heaven / Hell" and "Steppin' Out" match "Single Handed", "1,2,3,4",
/// "Heaven-Hell" and "Stepping Out".
fn compact(s: &str) -> String {
    s.split(' ').map(|w| w.strip_suffix("ing").map(|stem| format!("{stem}in")).unwrap_or_else(|| w.to_string())).collect()
}

/// How a title can be compared beyond its normalised form.
struct TitleKeys {
    norm: String,
    /// `compact`: the whole title, and the title before any " - ".
    whole: String,
    cut: String,
    /// "Glassworks: I. Opening" -> (["glassworks"], "opening").
    work: Vec<String>,
    movement: String,
    /// "Suicide Is Painless (Theme from M*A*S*H)" -> "theme from mash":
    /// a bracketed second name of two words or more.
    aka: Option<String>,
}

impl TitleKeys {
    fn new(t: &str) -> TitleKeys {
        let plain = unbracket(t);
        let norm = tidy(&cut_edition(&plain));
        let cut = cut_edition(&plain);
        let mut parts: Vec<&str> = cut.split(':').collect();
        let last = parts.pop().unwrap_or_default().trim();
        // A movement's number: "I. Opening", "6. Closing".
        let last = last.split_once(". ").filter(|(n, _)| !n.is_empty() && (n.chars().all(|c| c.is_ascii_digit()) || n.chars().all(|c| "ivxlc".contains(c)))).map(|(_, rest)| rest).unwrap_or(last);
        let aka = t.find(['(', '[']).and_then(|a| {
            let inner = &t[a + 1..];
            let inner = &inner[..inner.find([')', ']'])?];
            Some(tidy(inner)).filter(|k| k.contains(' ') && !["feat ", "ft ", "featuring "].iter().any(|f| k.starts_with(f)))
        });
        TitleKeys {
            whole: compact(&tidy(&plain)),
            cut: compact(&norm),
            norm,
            work: parts.iter().map(|p| tidy(p)).filter(|p| !p.is_empty()).collect(),
            movement: tidy(last),
            aka,
        }
    }
}

/// What providers are told about one of the library's artists: its name
/// and its other names ("KoЯn" for "Korn"), so they find the right artist.
/// Lookups are cached under `key`, which changes when the aliases do.
#[derive(Clone)]
struct Who {
    name: String,
    aliases: Vec<String>,
    key: String,
    /// A few of their songs in the library, which some services can find an
    /// artist by more surely than by name.
    titles: Vec<String>,
    /// Those songs are on other artists' albums.
    guest: bool,
    /// All their songs in the library, by `norm_title`.
    songs: std::collections::HashSet<String>,
}

/// The page a service keeps an artist on.
struct Page {
    source: String,
    id: String,
    name: String,
    /// Looked for by their songs, as the name led nowhere or to the wrong
    /// one (`id` is empty when that found nothing either).
    by_songs: bool,
}

fn pages(key: &str) -> Vec<Page> {
    read(|c| {
        let mut st = c.prepare_cached("SELECT source, id, name, by_songs FROM artist_pages WHERE artist_fold = ?1")?;
        st.query_map([key], |r| Ok(Page { source: r.get(0)?, id: r.get(1)?, name: r.get(2)?, by_songs: r.get(3)? }))?.collect()
    }).unwrap_or_default()
}

fn keep_page(key: &str, page: &Page) {
    with(|c| c.execute(
        "INSERT OR REPLACE INTO artist_pages(source, artist_fold, id, name, by_songs) VALUES(?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![page.source, key, page.id, page.name, page.by_songs],
    ));
}

/// The library's performers that are this artist under another name, this one
/// first: by the aliases of either, or a service having both on one page
/// ("Prince" and "Prince & The Revolution").
fn same_act(lib: &Library, artist_id: u32) -> Vec<u32> {
    let mut found = vec![artist_id];
    let Some(who) = Who::artist(lib, artist_id) else { return found };
    let own = fold(&who.name);
    let mine = pages(&who.key);
    let mut folds: Vec<String> = who.aliases.iter().chain(mine.iter().map(|p| &p.name)).map(|n| fold(n)).collect();
    read(|c| {
        let mut st = c.prepare("SELECT artist_fold, source, id, name FROM artist_pages WHERE id <> ''")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))? {
            let (key, source, id, name) = row?;
            if mine.iter().any(|p| p.source == source && p.id == id) || !name.is_empty() && fold(&name) == own {
                folds.push(key.split('|').next().unwrap_or_default().to_string());
            }
        }
        Ok(())
    });
    folds.retain(|f| !f.is_empty());
    let _ = lib.db.read(|c| {
        let mut named = c.prepare("SELECT id FROM artists WHERE fold = ?1 AND (roles & 1) != 0")?;
        let mut known_as = c.prepare("SELECT a.id FROM artist_aliases x JOIN artists a ON a.fold = x.artist_fold WHERE x.key = ?1 AND (a.roles & 1) != 0")?;
        for f in &folds {
            for id in named.query_map([f], |r| r.get(0))? { found.push(id?); }
        }
        for id in known_as.query_map([crate::library::aliases::match_key(&who.name)], |r| r.get(0))? { found.push(id?); }
        Ok(())
    });
    let mut seen = std::collections::HashSet::new();
    found.retain(|id| seen.insert(*id));
    found
}

/// How many of a chart's songs the library has by them, not counting live
/// versions of studio songs.
fn known(songs: &std::collections::HashSet<String>, titles: impl Iterator<Item = String>) -> usize {
    titles.filter(|t| !t.to_lowercase().contains("(live") && !t.to_lowercase().contains("- live"))
        .map(|t| norm_title(&t)).filter(|t| songs.contains(t)).collect::<std::collections::HashSet<_>>().len()
}

/// Whether a chart may be someone else's: it has next to nothing by them that
/// the library has. A few songs prove nothing.
fn doubtful(songs: &std::collections::HashSet<String>, titles: impl Iterator<Item = String>) -> bool {
    songs.len() >= 3 && known(songs, titles) < if songs.len() >= 6 { 2 } else { 1 }
}

impl Who {
    fn named(name: &str) -> Who {
        Who { name: name.to_string(), aliases: Vec::new(), key: fold(name), titles: Vec::new(), guest: false, songs: Default::default() }
    }

    fn artist(lib: &Library, artist_id: u32) -> Option<Who> {
        let name: String = lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?1", [artist_id], |r| r.get(0)).optional()).ok().flatten()?;
        let mut aliases = crate::library::aliases::aliases(lib, artist_id);
        aliases.sort_by_key(|a| !a.source.is_empty()); // those set by hand first
        let aliases: Vec<String> = aliases.into_iter().map(|a| a.name).collect();
        let mut key = crate::library::aliases::artist_key(&name);
        let mut folded: Vec<String> = aliases.iter().map(|a| fold(a)).collect();
        folded.sort();
        for a in folded {
            key.push('|');
            key.push_str(&a);
        }
        // Their own albums first, then guest spots and compilations.
        let all: Vec<(String, bool)> = lib.db.read(|c| {
            let mut st = c.prepare(
                "SELECT t.title, al.artist_id IS NOT ?1 FROM tracks t JOIN albums al ON al.id = t.album_id
                 WHERE t.kind IN (0, 2) AND t.id IN (SELECT id FROM tracks WHERE album_id IN (SELECT id FROM albums WHERE artist_id = ?1)
                   UNION SELECT track_id FROM track_artists WHERE artist_id = ?1 AND role = 0)
                 ORDER BY al.artist_id IS NOT ?1, al.compilation, al.year, t.disc, t.track_no",
            )?;
            st.query_map([artist_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        }).unwrap_or_default();
        // Names that tell an artist's song from anyone else's: no "Intro".
        let mut seen = std::collections::HashSet::new();
        let (plain, other): (Vec<&(String, bool)>, Vec<_>) = all.iter().filter(|t| seen.insert(norm_title(&t.0)))
            .partition(|(t, _)| t.chars().count() >= 5 && !t.contains(['(', '[']) && !["intro", "outro", "interlude", "prelude", "overture"].iter().any(|w| t.to_lowercase().starts_with(w)));
        let chosen: Vec<&(String, bool)> = plain.into_iter().chain(other).take(3).collect();
        let guest = chosen.iter().any(|t| t.1);
        let titles = chosen.into_iter().map(|t| t.0.clone()).collect();
        let songs = all.iter().map(|t| norm_title(&t.0)).filter(|t| !t.is_empty()).collect();
        Some(Who { name, aliases, key, titles, guest, songs })
    }

    fn input(&self) -> Value {
        let ids: serde_json::Map<String, Value> = pages(&self.key).into_iter().filter(|p| !p.id.is_empty()).map(|p| (p.source, json!(p.id))).collect();
        json!({"artist": self.name, "aliases": self.aliases, "titles": self.titles, "artist_ids": ids})
    }
}

/// How long until a lookup that failed (as opposed to finding nothing) is
/// tried again.
const RETRY: i64 = 3600;

/// Ask the providers for `kind` in order. `Err` when none answered and one
/// failed (busy, offline), so it's worth asking again soon.
async fn ask_patiently(kind: &str, input: Value) -> Result<Option<(String, Value)>, String> {
    let mut failed = None;
    for provider in crate::plugins::providers(kind) {
        match provider.provide(kind, input.clone()).await {
            Ok(Some(answer)) => return Ok(Some((provider.manifest.name.clone(), answer))),
            Ok(None) => {}
            Err(error) => {
                tracing::debug!("{}: no {kind}: {error}", provider.manifest.id);
                failed = Some(error);
            }
        }
    }
    failed.map_or(Ok(None), Err)
}

fn chart_titles(answer: &Value) -> impl Iterator<Item = String> + '_ {
    answer["tracks"].as_array().into_iter().flatten().filter_map(|t| t["title"].as_str().map(str::to_string))
}

/// Keep the page a chart came from. When it has none of the songs the library
/// has by this artist, look for them by those songs, once, and use that page
/// from then on if it fits better.
async fn right_page(who: &Who, answer: Option<(String, Value)>) -> Option<(String, Value)> {
    let had = pages(&who.key);
    let score = answer.as_ref().map_or(0, |(_, a)| known(&who.songs, chart_titles(a)));
    let doubt = who.titles.len() >= 3 && doubtful(&who.songs, answer.iter().flat_map(|(_, a)| chart_titles(a)));
    for provider in crate::plugins::providers("top_tracks") {
        let source = provider.manifest.id.clone();
        if !doubt {
            if let Some((_, a)) = answer.as_ref().filter(|(name, _)| *name == provider.manifest.name)
                && let Some(id) = a["artist_id"].as_str() && had.iter().all(|p| p.source != source)
            {
                keep_page(&who.key, &Page { source, id: id.into(), name: String::new(), by_songs: false });
            }
            continue;
        }
        if had.iter().any(|p| p.source == source && p.by_songs) { continue; }
        let mut input = who.input();
        input["by_songs"] = json!(true);
        input["guest"] = json!(who.guest);
        let Ok(found) = provider.provide("top_tracks", input).await else { continue };
        let found = found.filter(|a| a["artist_id"].is_string() && known(&who.songs, chart_titles(a)) >= score);
        let text = |k: &str| found.as_ref().and_then(|a| a[k].as_str()).unwrap_or_default().to_string();
        keep_page(&who.key, &Page { source, id: text("artist_id"), name: text("artist_name"), by_songs: true });
        let Some(found) = found else { continue };
        tracing::info!("{}: found by their songs as {:?} on {}", who.name, text_of(&found), provider.manifest.name);
        // What came from the wrong page is asked for again.
        with(|c| {
            c.execute("UPDATE artist_info SET refresh_after = 0 WHERE artist_fold = ?1", [&who.key])?;
            c.execute("UPDATE artist_albums SET refresh_after = 0 WHERE artist_fold = ?1", [&who.key])
        });
        return Some((provider.manifest.name.clone(), found));
    }
    answer
}

/// Whether the chart kept for this artist may be someone else's, and their
/// songs haven't been used to look for the right page yet.
fn unsettled(who: &Who) -> bool {
    who.titles.len() >= 3 && pages(&who.key).iter().all(|p| !p.by_songs)
        && read(|c| c.query_row("SELECT tracks FROM artist_top WHERE artist_fold = ?1", [&who.key], |r| r.get::<_, String>(0)).optional()).flatten()
            .and_then(|j| serde_json::from_str::<Vec<TopTrack>>(&j).ok())
            .is_some_and(|list| doubtful(&who.songs, list.into_iter().map(|t| t.title)))
}

fn text_of(found: &Value) -> &str {
    found["artist_name"].as_str().unwrap_or_default()
}

/// Ask the providers and cache. `recent`: the artist has a release in the
/// last two years (refresh weekly rather than monthly).
async fn refresh_top(who: &Who, recent: bool, best: bool) -> Result<Option<(String, Vec<TopTrack>)>, String> {
    let kind = if best { "best_tracks" } else { "top_tracks" };
    if crate::plugins::providers(kind).is_empty() {
        return Ok(None);
    }
    let _busy = crate::activity::begin("lookup", if best { "Fetching best-known tracks" } else { "Fetching top tracks" }, who.name.clone());
    let mut answer = ask_patiently(kind, who.input()).await;
    if !best && answer.is_ok() {
        answer = Ok(right_page(who, answer.ok().flatten()).await);
    }
    let Ok(Some((source, answer))) = answer else {
        // Nobody had a list: remember that for a week rather than asking on
        // every visit, or for an hour if a provider failed (a list found
        // before is kept, and asked for again then).
        let t = now();
        let wait = if answer.is_err() { RETRY } else { 7 * 86400 };
        with(|c| c.execute(
            "INSERT INTO artist_top(artist_fold, source, fetched, refresh_after, tracks) VALUES(?1, '', ?2, ?3, '[]')
             ON CONFLICT(artist_fold) DO UPDATE SET refresh_after = excluded.refresh_after",
            rusqlite::params![cache_key(who, best), t, t + wait],
        ));
        return answer.map(|_| None);
    };
    let tracks: Vec<TopTrack> = answer["tracks"].as_array().into_iter().flatten().enumerate().filter_map(|(i, t)| Some(TopTrack {
        rank: i + 1,
        title: t["title"].as_str()?.to_string(),
        plays: t["plays"].as_u64().or_else(|| t["listeners"].as_u64()),
        album: t["album"].as_str().map(str::to_string),
        explicit: t["explicit"].as_bool(),
    })).collect();
    let t = now();
    // Best-known lists barely change: look again every three months.
    let days = if best && !tracks.is_empty() { 90 } else if recent && !tracks.is_empty() { 7 } else { 30 };
    with(|c| c.execute(
        "INSERT OR REPLACE INTO artist_top(artist_fold, source, fetched, refresh_after, tracks) VALUES(?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![cache_key(who, best), source, t, t + days * 86400, serde_json::to_string(&tracks).unwrap_or_default()],
    ));
    Ok(Some((source, tracks)))
}

/// The artist's top tracks: cached if fresh; stale ones are returned and
/// refreshed in the background; fetched now if never seen.
pub async fn top_tracks(lib: std::sync::Arc<Library>, artist_id: u32) -> Option<(String, Vec<Item>)> {
    chart(lib, artist_id, false).await
}

/// The artist's top tracks now (`best` false), or their best-known tracks of
/// all time (`best`: listeners over the years, or a composer's popular works).
pub async fn chart(lib: std::sync::Arc<Library>, artist_id: u32, best: bool) -> Option<(String, Vec<Item>)> {
    let l2 = lib.clone();
    let who = tokio::task::spawn_blocking(move || Who::artist(&l2, artist_id)).await.ok()??;
    let recent = has_recent(&lib, artist_id);
    let (source, list) = top_list(&who, recent, best).await?;
    let matched = tokio::task::spawn_blocking(move || match_library(&lib, artist_id, list)).await.ok()?;
    Some((source, matched))
}

/// Whether the artist has a release in the last two years.
fn has_recent(lib: &Library, artist_id: u32) -> bool {
    let this_year = chrono::Utc::now().format("%Y").to_string().parse::<i64>().unwrap_or(2026);
    let newest: i64 = lib.db.read(|c| c.query_row("SELECT COALESCE(MAX(year), 0) FROM albums WHERE artist_id = ?1", [artist_id], |r| r.get(0))).unwrap_or(0);
    newest >= this_year - 2
}

/// Top tracks of an artist the library doesn't have (none of them matched).
pub async fn top_tracks_named(name: &str, best: bool) -> Option<(String, Vec<Item>)> {
    let (source, list) = top_list(&Who::named(name), false, best).await?;
    Some((source, list.into_iter().map(|t| Item { top: t, track_id: None, album_id: None, local_album: None, duration: None, parts: Vec::new(), work_id: None }).collect()))
}

/// The cached list (refreshed in the background when stale), else fetched now.
/// Where a list is cached: best-known lists beside the top tracks.
fn cache_key(who: &Who, best: bool) -> String {
    if best { format!("best\n{}", who.key) } else { who.key.clone() }
}

async fn top_list(who: &Who, recent: bool, best: bool) -> Option<(String, Vec<TopTrack>)> {
    let key = cache_key(who, best);
    let row = read(|c| c.query_row("SELECT source, tracks, refresh_after FROM artist_top WHERE artist_fold = ?1", [&key], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
    }).optional()).flatten().and_then(|(src, j, after)| {
        let list = serde_json::from_str::<Vec<TopTrack>>(&j).ok()?;
        // Saved before Deezer's explicit marks were kept: fetch again.
        let unmarked = src.eq_ignore_ascii_case("deezer") && list.iter().all(|t| t.explicit.is_none());
        Some((src, list, unmarked || now() >= after))
    });
    let (source, list) = match row {
        Some((src, list, stale)) => {
            if stale {
                let w2 = who.clone();
                refresh(format!("top:{key}"), async move { let _ = refresh_top(&w2, recent, best).await; });
            }
            (src, list)
        }
        None => refresh_top(who, recent, best).await.ok()??,
    };
    // A remembered miss.
    if source.is_empty() {
        return None;
    }
    Some((source, list))
}

/// One of the artist's tracks in the library, as `match_library` sees it.
struct Mine {
    id: TrackId,
    title: String,
    album_id: u32,
    album: String,
    /// On a compilation or a live record.
    lesser: bool,
    year: u32,
    duration: f64,
    /// Classical: the work it's part of (its key and catalogue mark), and
    /// which part ("Clair de lune" is part 3 of Suite bergamasque).
    work: Option<String>,
    catalogue: Option<String>,
    part: Option<String>,
    part_no: Option<u16>,
    work_id: Option<i64>,
    /// Disc and track number, for playing a work's parts in order.
    order: i64,
}

/// Pair each top track with the library's best copy by this artist.
fn match_library(lib: &Library, artist_id: u32, list: Vec<TopTrack>) -> Vec<Item> {
    let artist: String = lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?1", [artist_id], |r| r.get(0))).unwrap_or_default();
    let acts = same_act(lib, artist_id);
    // Every track by the artist (as performer, or on their albums), and the
    // pieces they composed, which count as lesser copies when someone else's
    // song (a composer's music is mostly played by others).
    let mine: Vec<Mine> = lib
        .db
        .read(|c| {
            let mut st = c.prepare(
                "SELECT t.id, t.title, al.id, al.title,
                        al.compilation OR lower(al.title) LIKE '%live%'
                          OR NOT (al.artist_id = ?1 OR EXISTS(SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id AND ta.artist_id = ?1 AND ta.role = 0)),
                        al.year, t.duration_ms / 1000.0, w.title, w.catalogue, ct.part, ct.part_no, ct.work_id, t.disc * 1000 + t.track_no
                 FROM tracks t JOIN albums al ON al.id = t.album_id
                 LEFT JOIN classical_tracks ct ON ct.track_id = t.id LEFT JOIN classical_works w ON w.id = ct.work_id
                 WHERE t.kind IN (0, 2) AND (al.artist_id = ?1
                   OR EXISTS(SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id AND ta.artist_id = ?1 AND ta.role IN (0, 1))
                   OR EXISTS(SELECT 1 FROM classical_composers cc WHERE cc.id = ct.composer_id AND cc.artist_id = ?1))",
            )?;
            let mut seen = std::collections::HashSet::new();
            let mut mine = Vec::new();
            for id in &acts { mine.extend(st.query_map([id], |r| {
                Ok(Mine { id: r.get(0)?, title: r.get(1)?, album_id: r.get(2)?, album: r.get(3)?, lesser: r.get(4)?, year: r.get::<_, i64>(5)? as u32, duration: r.get(6)?,
                    work: r.get::<_, Option<String>>(7)?.map(|w| crate::classical::parse::work_key(&w)), catalogue: r.get(8)?,
                    part: r.get::<_, Option<String>>(9)?.map(|p| part_key(&p)), part_no: r.get(10)?, work_id: r.get(11)?, order: r.get(12)? })
            })?.collect::<Result<Vec<_>, _>>()?); }
            // One of a song's two names may count it as a lesser copy.
            mine.sort_by_key(|m: &Mine| m.lesser);
            mine.retain(|m| seen.insert(m.id));
            Ok(mine)
        })
        .unwrap_or_default();
    let keys: Vec<(TitleKeys, String)> = mine.iter().map(|m| (TitleKeys::new(&m.title), norm_title(&m.album))).collect();
    // A composer's music on albums credited to an ensemble of theirs ("Philip
    // Glass Ensemble") and untagged as theirs: whole works can be whole albums.
    let others: Vec<Mine> = if mine.iter().any(|m| m.work.is_some()) && artist.chars().count() >= 4 {
        let have: std::collections::HashSet<TrackId> = mine.iter().map(|m| m.id).collect();
        lib.db.read(|c| {
            let mut st = c.prepare(
                "SELECT t.id, t.title, al.id, al.title, al.year, t.duration_ms / 1000.0, t.disc * 1000 + t.track_no
                 FROM tracks t JOIN albums al ON al.id = t.album_id JOIN artists ar ON ar.id = al.artist_id
                 WHERE t.kind IN (0, 2) AND instr(lower(ar.name), lower(?1)) > 0",
            )?;
            st.query_map([&artist], |r| Ok(Mine { id: r.get(0)?, title: r.get(1)?, album_id: r.get(2)?, album: r.get(3)?, lesser: true, year: r.get::<_, i64>(4)? as u32,
                duration: r.get(5)?, work: None, catalogue: None, part: None, part_no: None, work_id: None, order: r.get(6)? }))?.collect::<Result<Vec<Mine>, _>>()
        }).unwrap_or_default().into_iter().filter(|m: &Mine| !have.contains(&m.id)).collect()
    } else {
        Vec::new()
    };
    let mut used = std::collections::HashSet::new();
    let mut matched = std::collections::HashSet::new();
    list.into_iter()
        .filter(|t| used.insert(norm_title(&t.title)))
        .filter_map(|t| {
            let (best, whole) = match pick(&artist, &t, &mine, &keys) {
                // A work named whole ("Symphony No. 5 in C minor, Op. 67")
                // found by one of its movements: the whole work.
                Some(i) => (Some(&mine[i]), names_whole_work(&t.title, &mine[i])),
                None => match whole_work(&t, &mine, &others) {
                    Some(i) => (Some(if i < mine.len() { &mine[i] } else { &others[i - mine.len()] }), true),
                    None => (None, false),
                },
            };
            // Every part of the work on that album, in order (the album, when
            // the work is the album: Glassworks), one copy of each.
            let parts: Vec<&Mine> = best.filter(|_| whole).map(|b| {
                let mut p: Vec<&Mine> = mine.iter().chain(&others).filter(|m| m.album_id == b.album_id && (b.work_id.is_none() || m.work_id == b.work_id)).collect();
                p.sort_by_key(|m| m.order);
                let mut seen = std::collections::HashSet::new();
                p.retain(|m| seen.insert(if m.work_id.is_some() { (m.part_no, m.part.clone().unwrap_or_default()) } else { (None, norm_title(&m.title)) }));
                p
            }).unwrap_or_default();
            // Two of the provider's names for one song ("Glassworks: Opening"
            // and "Glassworks: I. Opening"): list it once.
            if best.is_some_and(|b| !matched.insert(b.id)) {
                return None;
            }
            let mut t = t;
            if let Some(b) = best {
                t.explicit = lib.track(b.id).map(|info| info.explicit());
            }
            Some(Item {
                top: t,
                track_id: parts.first().or(best.as_ref()).map(|b| b.id),
                album_id: best.map(|b| b.album_id),
                local_album: best.map(|b| b.album.clone()),
                duration: if parts.is_empty() { best.map(|b| b.duration) } else { Some(parts.iter().map(|m| m.duration).sum()) },
                work_id: best.filter(|_| whole).and_then(|b| b.work_id),
                parts: if parts.len() > 1 { parts.iter().map(|m| m.id).collect() } else { Vec::new() },
            })
        })
        .collect()
}

/// The library's copy of a top track, trying the closest kind of match
/// first. Within a kind, prefer a studio album over compilations and live
/// records, then the earliest release (the original).
fn pick(artist: &str, top: &TopTrack, mine: &[Mine], keys: &[(TitleKeys, String)]) -> Option<usize> {
    let want = TitleKeys::new(&top.title);
    let album = top.album.as_deref().map(norm_title);
    let best = |ok: &dyn Fn(&TitleKeys, &str) -> bool| {
        (0..mine.len()).filter(|&i| ok(&keys[i].0, &keys[i].1)).min_by_key(|&i| (mine[i].lesser, if mine[i].year == 0 { 9999 } else { mine[i].year }))
    };
    // The artist's name and surname, which classical titles lead with
    // ("Glass: Glassworks: Opening").
    let name = norm_title(artist);
    let surname = name.rsplit(' ').next().unwrap_or_default().to_string();
    let same_album = |a: &str| album.as_deref() == Some(a);
    // The same title.
    best(&|k, _| k.norm == want.norm)
        // The same words, spaced or punctuated differently.
        .or_else(|| best(&|k, _| !want.whole.is_empty() && (k.whole == want.whole || k.cut == want.cut)))
        // The same song on the same album, give or take a leading "The" or
        // "A", or the first of two songs run together ("A / B").
        .or_else(|| {
            let want = bare_title(&want.norm);
            (0..mine.len()).find(|&i| {
                let m = &mine[i];
                same_album(&keys[i].1)
                    && (bare_title(&keys[i].0.norm) == want || m.title.split_once(" / ").is_some_and(|(first, _)| bare_title(&norm_title(first)) == want))
            })
        })
        // Give or take a leading "The" or "A" on any album.
        .or_else(|| best(&|k, _| bare_title(&k.norm) == bare_title(&want.norm)))
        // A movement of a work, named with more or less of the work around
        // it: "Glassworks : Glass: Glassworks: Opening" is "Opening" on
        // Glassworks; "3 Kilos" is "The Narcotic Suite: 3 Kilos" on the
        // same album. Every part of the name must be accounted for.
        .or_else(|| {
            best(&|k, al| {
                (!want.work.is_empty() || !k.work.is_empty())
                    && !k.movement.is_empty()
                    && k.movement == want.movement
                    && want.work.iter().all(|w| *w == name || *w == surname || w == al || k.work.contains(w))
                    && (same_album(al) || k.work.iter().all(|w| want.work.contains(w)))
            })
        })
        // One title's second name is the other's main one: "Theme from
        // M*A*S*H (Suicide Is Painless)".
        .or_else(|| best(&|k, _| want.aka.as_ref() == Some(&k.norm) || k.aka.as_ref() == Some(&want.norm)))
        .or_else(|| classical_pick(top, mine))
}

/// "Nocturne in E-flat major, Op. 9 No. 2" -> (9, 2): a piece within an
/// opus, which names it for sure.
fn opus_number(title: &str) -> Option<(u32, u32)> {
    let f = fold(title);
    let words: Vec<&str> = f.split(' ').collect();
    let at = words.iter().position(|w| *w == "op" || *w == "opus")?;
    let opus: u32 = words.get(at + 1)?.parse().ok()?;
    let rest = &words[at + 2..];
    let no = rest.iter().take(3).position(|w| matches!(*w, "no" | "nr"))?;
    Some((opus, rest.get(no + 1)?.parse().ok()?))
}

/// "III. Clair de lune", "3. Clair de lune", "No. 3: Clair de lune" -> "clair de lune".
fn part_key(p: &str) -> String {
    let p = p.trim();
    let p = p.strip_prefix("No. ").or_else(|| p.strip_prefix("No.")).map(|r| r.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches([':', '.', ',', ' '])).unwrap_or(p);
    let p = p.split_once(". ").filter(|(n, _)| !n.is_empty() && (n.chars().all(|c| c.is_ascii_digit()) || n.chars().all(|c| "IVXLCivxlc".contains(c)))).map(|(_, r)| r).unwrap_or(p);
    tidy(p)
}

/// A classical piece, named however the provider names it: by its work and
/// catalogue number ("Symphony No. 5 in C Minor, Op. 67: I. Allegro con
/// brio" is the first movement whatever the library calls the work), or by
/// a movement's own name ("Clair de lune" is Suite bergamasque's third).
fn classical_pick(top: &TopTrack, mine: &[Mine]) -> Option<usize> {
    use crate::classical::parse;
    if !mine.iter().any(|m| m.work.is_some()) {
        return None;
    }
    // "Symphony No. 7 in A Major, Op. 92 : Beethoven: Symphony No. 7 in A
    // Major, Op. 92: I. Poco sostenuto": the work, then the full name.
    let full = top.title.rsplit(" : ").next().unwrap_or(&top.title);
    let title = parse::composer_in_title(full).map(|(_, rest)| rest).unwrap_or_else(|| full.to_string());
    let opus = opus_number(&title);
    let (work, part) = parse::work_and_part(&title);
    let work_key = work.as_deref().map(parse::work_key).filter(|k| !k.is_empty());
    let cat = parse::catalogue(&title);
    let part_no = part.as_deref().and_then(parse::movement_number);
    let part_name = part.as_deref().map(part_key).filter(|p| !p.is_empty());
    let whole = tidy(&title);
    let rank = |i: &usize| (mine[*i].lesser, mine[*i].part_no.unwrap_or(0), if mine[*i].year == 0 { 9999 } else { mine[*i].year });
    let best = |ok: &dyn Fn(&Mine) -> bool| (0..mine.len()).filter(|&i| ok(&mine[i])).min_by_key(rank);
    // By its name, or by a catalogue number that names one work ("BWV 1068",
    // not "Op. 27", which holds two sonatas).
    // Different catalogue numbers, or numbers within an opus, are different
    // pieces whatever they're called ("Nocturne, Op. 27 No. 2" and
    // "Nocturne, Op. 55 No. 1").
    let differs = |m: &Mine| {
        cat.as_ref().zip(m.catalogue.as_ref()).is_some_and(|(a, b)| a != b)
            || opus.zip(opus_number(&m.title)).is_some_and(|(a, b)| a != b)
    };
    let same_work = |m: &Mine| {
        m.work.is_some() && !differs(m) && (m.work == work_key || (cat.as_deref().is_some_and(|c| !c.starts_with("Op.")) && m.catalogue == cat))
    };
    // A piece known by its opus and number: "Nocturnes, Op. 9: No. 2 in E-Flat".
    best(&|m| opus.is_some() && opus_number(&m.title) == opus)
        // The same work and movement, by number or by name.
        .or_else(|| best(&|m| same_work(m) && part.is_some() && ((part_no.is_some() && m.part_no == part_no) || (part_name.is_some() && m.part == part_name))))
        // A movement known by its own name: "Clair de lune", "Air on the G String".
        .or_else(|| part.is_none().then(|| best(&|m| m.part.as_deref() == Some(whole.as_str()))).flatten())
        // The whole work: its first part in the library.
        .or_else(|| part.is_none().then(|| best(&same_work)).flatten())
}

/// The library's recording of a whole work a list names ("Nocturnes, Op. 9",
/// "Peer Gynt Suite No. 1, Op. 46", "Glassworks"), by catalogue number,
/// by name (allowing a slip of spelling: "Koyaanisquatsi"), or by an album
/// of that name. Returns its first part; the caller gathers the rest.
fn whole_work(top: &TopTrack, mine: &[Mine], others: &[Mine]) -> Option<usize> {
    use crate::classical::parse;
    if !mine.iter().any(|m| m.work.is_some()) {
        return None;
    }
    let title = parse::composer_in_title(&top.title).map(|(_, rest)| rest).unwrap_or_else(|| top.title.clone());
    let (work, part) = parse::work_and_part(&title);
    if part.is_some() {
        return None;
    }
    let named = work.as_deref().unwrap_or(&title);
    let key = parse::work_key(named);
    // Without a subtitle: "Koyaanisqatsi, film score".
    let short = parse::work_key(named.split(", ").next().unwrap_or(named));
    let cat = parse::catalogue(&title);
    let rank = |i: &usize| (mine[*i].lesser, mine[*i].order, if mine[*i].year == 0 { 9999 } else { mine[*i].year });
    let best = |ok: &dyn Fn(&Mine) -> bool| (0..mine.len()).filter(|&i| ok(&mine[i])).min_by_key(rank);
    // The same catalogue number, or a piece within the opus the list names
    // as a set ("Preludes, Op. 28" holds "Op. 28 No. 15").
    let by_number = |m: &Mine| {
        let theirs = m.catalogue.clone().or_else(|| parse::catalogue(&m.title));
        cat.as_deref().zip(theirs.as_deref()).is_some_and(|(a, b)| a == b || b.strip_prefix(a).is_some_and(|r| r.starts_with(" No")))
    };
    // Catalogue numbers that disagree are different works ("Ballade No. 2,
    // Op. 38" isn't "Ballade No. 1, Op. 23").
    let differs = |m: &Mine| {
        let theirs = m.catalogue.clone().or_else(|| parse::catalogue(&m.title));
        cat.as_deref().zip(theirs.as_deref()).is_some_and(|(a, b)| a != b && !b.strip_prefix(a).is_some_and(|r| r.starts_with(" No")))
    };
    let named_like = |k: &str| [&key, &short].iter().any(|w| w.len() >= 4 && near(k, w));
    best(&|m| m.work.is_some() && by_number(m))
        .or_else(|| best(&|m| !differs(m) && m.work.as_deref().is_some_and(named_like)))
        .or_else(|| best(&|m| !differs(m) && named_like(&parse::work_key(&m.album))))
        .or_else(|| (0..others.len()).filter(|&i| named_like(&parse::work_key(&others[i].album))).min_by_key(|&i| others[i].order).map(|i| mine.len() + i))
}

/// Whether `title` names the whole work `m` is a movement of, rather than
/// that movement ("Clair de lune" is a movement known by its own name).
fn names_whole_work(title: &str, m: &Mine) -> bool {
    use crate::classical::parse;
    if m.work_id.is_none() || (m.part.is_none() && m.part_no.is_none()) {
        return false;
    }
    let full = title.rsplit(" : ").next().unwrap_or(title);
    let title = parse::composer_in_title(full).map(|(_, rest)| rest).unwrap_or_else(|| full.to_string());
    let (work, part) = parse::work_and_part(&title);
    part.is_none() && m.part.as_deref() != Some(tidy(&title).as_str())
        && m.work.as_deref().is_some_and(|w| parse::work_key(work.as_deref().unwrap_or(&title)) == w || parse::catalogue(&title).is_some_and(|c| m.catalogue.as_deref() == Some(c.as_str())))
}

/// The same name, give or take a letter in every eight.
fn near(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    // Numbers must agree: "Ballade 1" isn't "Ballade 2".
    let digits = |s: &str| s.split(|c: char| !c.is_ascii_digit()).filter(|d| !d.is_empty()).map(str::to_string).collect::<Vec<_>>();
    if digits(a) != digits(b) {
        return false;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let allow = a.len().min(b.len()) / 8;
    if allow == 0 || a.len().abs_diff(b.len()) > allow {
        return false;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let here = row[j];
            row[j] = (prev + usize::from(a[i - 1] != b[j - 1])).min(row[j] + 1).min(row[j - 1] + 1);
            prev = here;
        }
    }
    row[b.len()] <= allow
}

// ------------------------------------------------------------------ introductions & similar artists

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Info {
    /// A short introduction (plain text).
    pub bio: Option<String>,
    pub bio_source: Option<String>,
    /// Where to read more.
    pub bio_url: Option<String>,
    /// Similar artists, most similar first.
    pub related: Vec<String>,
    pub related_source: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    /// Cache format: older entries are fetched again.
    #[serde(default)]
    pub v: u8,
}

const INFO_VERSION: u8 = 3;

#[derive(Serialize, Clone, Debug)]
pub struct Related {
    pub name: String,
    /// The library's artist, if we have them.
    pub artist_id: Option<u32>,
}

pub(crate) fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn fetch_info(who: &Who, author: bool, need_bio: bool) -> Info {
    let _busy = crate::activity::begin("lookup", if author { "Looking up an author" } else { "Looking up an artist" }, who.name.clone());
    let mut info = Info { v: INFO_VERSION, ..Default::default() };
    let mut input = who.input();
    input["author"] = json!(author);
    if need_bio && let Some((source, a)) = crate::plugins::ask("artist_bio", input.clone()).await {
        info.bio = a["text"].as_str().map(str::to_string);
        info.bio_url = a["url"].as_str().map(str::to_string);
        info.bio_source = Some(source);
        info.image = a["image"].as_str().map(str::to_string);
    }
    if info.image.is_none() && let Some((_, a)) = crate::plugins::ask("artist_photo", input.clone()).await {
        info.image = a["image"].as_str().map(str::to_string);
    }
    if !author && let Some((source, a)) = crate::plugins::ask("related_artists", input).await {
        info.related = a["artists"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
        info.related_source = Some(source);
    }
    info
}

/// Similar-artist names already fetched for an artist (no lookup).
pub fn cached_related(lib: &Library, artist_id: u32) -> Vec<String> {
    let Some(who) = Who::artist(lib, artist_id) else { return Vec::new() };
    cached("artist_info", "artist_fold", &who.key)
        .and_then(|(v, _)| serde_json::from_value::<Info>(v).ok())
        .map(|i| i.related)
        .unwrap_or_default()
}

/// Read an introduction from the artist's NFO.
fn nfo_bio(dir: Option<&Path>) -> Option<(String, String, Option<String>)> {
    let doc = nfo::Nfo::read(&dir?.join(nfo::ARTIST))?;
    let text = doc.get("biography")?.to_string();
    let source = doc.source("biography");
    let from = source.map(|s| s.from.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "artist.nfo".into());
    Some((text, from, source.map(|s| s.url.clone()).filter(|u| !u.is_empty())))
}

/// Keep a fetched introduction in the artist's folder.
fn save_bio(dir: Option<&Path>, name: &str, info: &Info) {
    let (Some(dir), Some(bio)) = (dir, &info.bio) else { return };
    let path = dir.join(nfo::ARTIST);
    let Some(mut doc) = nfo::editable(&path, "artist") else { return };
    if doc.get("biography").is_some() {
        return;
    }
    if doc.get("name").is_none() {
        doc.set("name", name);
    }
    doc.set("biography", bio);
    doc.set_source(nfo::Source { field: "biography".into(), from: info.bio_source.clone().unwrap_or_default(), url: info.bio_url.clone().unwrap_or_default(), fetched: nfo::now() });
    match doc.write(&path) {
        Ok(true) => tracing::info!("wrote {}", path.display()),
        Ok(false) => {}
        Err(error) => tracing::warn!("couldn't write {}: {error}", path.display()),
    }
}

/// An introduction kept in `intros` as (text, source, url).
fn intro_of(v: &Value) -> Option<(String, String, Option<String>)> {
    Some((v["text"].as_str()?.to_string(), v["source"].as_str().unwrap_or_default().to_string(), v["url"].as_str().map(str::to_string)))
}

/// An artist's introduction and similar artists (similar artists we have
/// are linked). The artist's NFO wins (kept, and checked again in the
/// background); other details are cached for a month.
pub async fn artist_info(lib: std::sync::Arc<Library>, artist_id: u32, author: bool) -> Option<(Info, Vec<Related>)> {
    let l2 = lib.clone();
    let who = tokio::task::spawn_blocking(move || Who::artist(&l2, artist_id)).await.ok()??;
    // Authors are cached separately ("Stephen Fry" the writer vs the narrator's credits).
    let cache_name = if author { fold(&format!("author:{}", who.name)) } else { who.key.clone() };
    let nfo_key = format!("artist:{cache_name}");
    let look = {
        let (lib, key) = (lib.clone(), nfo_key.clone());
        move || {
            let v = nfo_bio(artist_dir(&lib, artist_id).as_deref()).map(|(text, from, url)| json!({"text": text, "source": from, "url": url})).unwrap_or_else(|| json!({}));
            keep("intros", "key", &key, &v, 0);
            v
        }
    };
    let from_nfo = match cached("intros", "key", &nfo_key) {
        Some((v, _)) => {
            let look = look.clone();
            recheck(nfo_key, async move { let _ = tokio::task::spawn_blocking(look).await; });
            v
        }
        None => tokio::task::spawn_blocking(look).await.unwrap_or_default(),
    };
    let from_nfo = intro_of(&from_nfo);
    let fetch = {
        let (lib, who, key) = (lib.clone(), who.clone(), cache_name.clone());
        move |need_bio: bool| async move {
            let since = now();
            let mut fresh = fetch_info(&who, author, need_bio).await;
            fresh.v = INFO_VERSION;
            keep_answer("artist_info", "artist_fold", &key, &json!(fresh), 30, &["artist_bio", "artist_photo", "related_artists"], since);
            if fresh.bio.is_some() {
                let (name, f2) = (who.name.clone(), fresh.clone());
                let _ = tokio::task::spawn_blocking(move || save_bio(artist_dir(&lib, artist_id).as_deref(), &name, &f2)).await;
            }
            fresh
        }
    };
    let cached = cached("artist_info", "artist_fold", &cache_name)
        .and_then(|(v, stale)| Some((serde_json::from_value::<Info>(v).ok()?, stale)))
        .filter(|(i, _)| i.v >= 2);
    let mut info = match cached {
        Some((info, stale)) => {
            if stale || info.v < INFO_VERSION {
                let need = from_nfo.is_none();
                refresh(format!("artistinfo:{cache_name}"), async move { fetch(need).await; });
            }
            info
        }
        None => fetch(from_nfo.is_none()).await,
    };
    if let Some((text, from, url)) = from_nfo {
        info.bio = Some(text);
        info.bio_source = Some(from);
        info.bio_url = url;
    }
    let names = info.related.clone();
    let source = info.related_source.clone().unwrap_or_else(|| "a data provider".into());
    let related = tokio::task::spawn_blocking(move || {
        names.into_iter().map(|n| {
            let id = crate::library::aliases::artist_named(&lib, &n, Some(&source)).filter(|id| *id != artist_id);
            Related { name: n, artist_id: id }
        }).collect::<Vec<_>>()
    }).await.ok()?;
    Some((info, related))
}

/// Introduction, photo and similar artists for an artist the library
/// doesn't have, by name (cached as for any artist; nothing is saved to disk).
pub async fn outside_artist_info(lib: std::sync::Arc<Library>, name: &str) -> (Info, Vec<Related>) {
    let key = fold(name);
    let info = match cached("artist_info", "artist_fold", &key).and_then(|(v, stale)| Some((serde_json::from_value::<Info>(v).ok()?, stale))).filter(|(i, _)| i.v >= 2) {
        Some((info, stale)) => {
            if stale || info.v < INFO_VERSION {
                let (n2, k2) = (name.to_string(), key.clone());
                refresh(format!("artistinfo:{key}"), async move {
                    let fresh = fetch_info(&Who::named(&n2), false, true).await;
                    keep("artist_info", "artist_fold", &k2, &json!(fresh), 30);
                });
            }
            info
        }
        None => {
            let fresh = fetch_info(&Who::named(name), false, true).await;
            keep("artist_info", "artist_fold", &key, &json!(fresh), 30);
            fresh
        }
    };
    let (names, source) = (info.related.clone(), info.related_source.clone().unwrap_or_else(|| "a data provider".into()));
    let related = tokio::task::spawn_blocking(move || names.into_iter()
        .map(|n| Related { artist_id: crate::library::aliases::artist_named(&lib, &n, Some(&source)), name: n })
        .collect::<Vec<_>>()).await.unwrap_or_default();
    (info, related)
}

/// One of an artist's records, from a data provider.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Release {
    pub title: String,
    /// "YYYY-MM-DD" (or part of it).
    pub released: Option<String>,
    /// "album", "ep", "single" or "compilation".
    #[serde(rename = "type")]
    pub kind: String,
    pub cover: Option<String>,
    pub url: Option<String>,
    pub explicit: Option<bool>,
    /// The library's copy, if we have it.
    #[serde(default)]
    pub album_id: Option<u32>,
}

/// An artist's records, oldest first, editions of the same record shown once
/// (the original, unless it's only a single), each matched to the library's
/// copy when there's an `artist_id`. Cached for a fortnight.
pub async fn artist_albums(lib: std::sync::Arc<Library>, name: &str, artist_id: Option<u32>) -> Option<(String, Vec<Release>)> {
    let l2 = lib.clone();
    let who = match artist_id {
        Some(id) => tokio::task::spawn_blocking(move || Who::artist(&l2, id)).await.ok().flatten().unwrap_or_else(|| Who::named(name)),
        None => Who::named(name),
    };
    let key = who.key.clone();
    let fetch = |who: Who, key: String| async move {
        let since = now();
        let found = crate::plugins::ask("artist_albums", who.input()).await;
        let v = match &found {
            Some((source, a)) => json!({"source": source, "albums": a["albums"]}),
            None => json!({}),
        };
        keep_answer("artist_albums", "artist_fold", &key, &v, if found.is_some() { 14 } else { 3 }, &["artist_albums"], since);
        v
    };
    let v = match cached("artist_albums", "artist_fold", &key) {
        Some((v, stale)) => {
            if stale {
                let (w2, k2) = (who.clone(), key.clone());
                refresh(format!("albums:{key}"), async move { fetch(w2, k2).await; });
            }
            v
        }
        None => {
            let _busy = crate::activity::begin("lookup", "Looking up an artist's records", name.to_string());
            fetch(who, key).await
        }
    };
    let source = v["source"].as_str()?.to_string();
    let all: Vec<Release> = serde_json::from_value(v["albums"].clone()).ok()?;
    // Editions of one record (deluxe, remastered) share a title once tidied.
    let rank = |r: &Release| (r.kind != "album" && r.kind != "ep", r.released.clone().unwrap_or_else(|| "9999".into()));
    let mut by_title: Vec<(String, Release)> = Vec::new();
    for r in all {
        let t = norm_title(&r.title);
        match by_title.iter_mut().find(|(k, _)| *k == t) {
            Some((_, kept)) => if rank(&r) < rank(kept) { *kept = r; },
            None => by_title.push((t, r)),
        }
    }
    // "Title: Luxe & Reduxe", "Title: 25th Anniversary": a reissue of Title.
    let titles: Vec<String> = by_title.iter().map(|(k, _)| k.clone()).collect();
    let mut list: Vec<Release> = by_title.into_iter()
        .filter(|(_, r)| !r.title.split_once(": ").is_some_and(|(first, _)| { let f = norm_title(first); titles.contains(&f) && norm_title(&r.title) != f }))
        .map(|(_, r)| r).collect();
    list.sort_by(|a, b| a.released.cmp(&b.released));
    if let Some(id) = artist_id {
        let mine: Vec<(u32, String)> = lib.db.read(|c| {
            let mut st = c.prepare("SELECT id, title FROM albums WHERE artist_id = ?1 AND kind IN (0, 2)")?;
            st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        }).unwrap_or_default();
        for r in &mut list {
            let want = norm_title(&r.title);
            r.album_id = mine.iter().find(|(_, t)| { let t = norm_title(t); t == want || bare_title(&t) == bare_title(&want) }).map(|(id, _)| *id);
        }
    }
    Some((source, list))
}

/// An album's introduction: its NFO's review, else a provider's (saved into
/// a Trill `album.nfo` when the album has its own folder). The answer is
/// kept, shown at once next time and worked out again in the background.
pub async fn album_info(lib: std::sync::Arc<Library>, album: AlbumId) -> Option<(String, String, Option<String>)> {
    let al = lib.album(album)?;
    if !al.kind.is_music() {
        return None;
    }
    let key: String = lib.db.read(|c| c.query_row("SELECT key FROM albums WHERE id = ?1", [album], |r| r.get(0)).optional()).ok().flatten()?;
    let intro_key = format!("album:{key}");
    match cached("intros", "key", &intro_key) {
        Some((v, _)) => {
            recheck(intro_key, async move { album_intro(lib, album, key).await; });
            intro_of(&v)
        }
        None => intro_of(&album_intro(lib, album, key).await),
    }
}

/// Work out an album's introduction and keep it.
async fn album_intro(lib: std::sync::Arc<Library>, album: AlbumId, key: String) -> Value {
    let Some(al) = lib.album(album) else { return json!({}) };
    let l2 = lib.clone();
    let (dir, doc) = tokio::task::spawn_blocking(move || {
        let dir = album_dir(&l2, album);
        let doc = dir.as_ref().and_then(|d| nfo::Nfo::read(&d.join(nfo::ALBUM)));
        (dir, doc)
    }).await.unwrap_or_default();
    // Trill's own Wikipedia introductions from before it saved whole
    // articles are replaced by the article.
    let summary_only = doc.as_ref().and_then(|d| d.source("review")).is_some_and(|s| s.from == "Wikipedia" && s.fetched.as_str() < WHOLE_ARTICLES);
    let intro_key = format!("album:{key}");
    let v = if let Some(doc) = doc.filter(|_| !summary_only)
        && let Some(review) = doc.get("review")
    {
        let source = doc.source("review");
        json!({"text": review, "source": source.map(|s| s.from.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "album.nfo".into()),
            "url": source.map(|s| s.url.clone()).filter(|u| !u.is_empty())})
    } else {
        let fetch = {
            let (key, intro_key) = (key.clone(), intro_key.clone());
            move || async move {
                let _busy = crate::activity::begin("lookup", "Looking up an album", al.title.clone());
                let since = now();
                let found = crate::plugins::ask("album_info", json!({"artist": al.artist, "album": al.title})).await;
                let v = match &found {
                    Some((source, a)) => json!({"text": a["text"], "url": a["url"], "source": source}),
                    None => json!({}),
                };
                keep_answer("album_article", "album_key", &key, &v, if found.is_some() { 365 } else { 30 }, &["album_info"], since);
                keep("intros", "key", &intro_key, &v, 0);
                if let (Some(dir), Some(text)) = (dir, v["text"].as_str()) {
                    let source = nfo::Source { field: "review".into(), from: v["source"].as_str().unwrap_or_default().into(), url: v["url"].as_str().unwrap_or_default().into(), fetched: nfo::now() };
                    let (text, title, artist) = (text.to_string(), al.title.clone(), al.artist.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        nfo_fill(&dir.join(nfo::ALBUM), "album", &[("title", &title), ("artist", &artist)], "review", &[text], source, !summary_only)
                    }).await;
                }
                v
            }
        };
        match cached("album_article", "album_key", &key) {
            Some((v, stale)) => {
                if stale {
                    refresh(format!("article:{key}"), async move { fetch().await; });
                }
                v
            }
            None => fetch().await,
        }
    };
    keep("intros", "key", &intro_key, &v, 0);
    v
}

/// When Wikipedia introductions became whole articles (RFC 3339, compared as text).
const WHOLE_ARTICLES: &str = "2026-12-08T12";

/// Facts and credits for an album (release date, label, format, producers,
/// players, styles), put together from every provider of `album_details` in
/// the chosen order. Cached for a year, misses for a week; a stale
/// answer is used at once and refreshed in the background.
pub async fn album_details(lib: std::sync::Arc<Library>, album: AlbumId) -> Option<Value> {
    let al = lib.album(album).filter(|al| al.kind.is_music())?;
    let key: String = lib.db.read(|c| c.query_row("SELECT key FROM albums WHERE id = ?1", [album], |r| r.get(0)).optional()).ok().flatten()?;
    let fetch = {
        let (key, artist, title) = (key.clone(), al.artist.clone(), al.title.clone());
        move || async move {
            let _busy = crate::activity::begin("lookup", "Looking up an album's credits", title.clone());
            let since = now();
            let found = crate::plugins::ask_merged("album_details", json!({"artist": artist, "album": title})).await;
            let v = found.unwrap_or_else(|| json!({}));
            keep_answer("album_details", "album_key", &key, &v, if v.as_object().is_some_and(|o| !o.is_empty()) { 365 } else { 7 }, &["album_details"], since);
            v
        }
    };
    let v = match cached("album_details", "album_key", &key) {
        Some((v, stale)) => {
            if stale { refresh(format!("details:{key}"), async move { fetch().await; }); }
            v
        }
        None => fetch().await,
    };
    v.as_object().is_some_and(|o| !o.is_empty()).then_some(v)
}

/// Ask how popular an album's songs are, and keep the answer for a month (a
/// failed lookup is tried again in an hour, keeping what was found before).
async fn refresh_popularity(key: &str, artist: &str, title: &str) -> Result<Value, String> {
    if crate::plugins::providers("album_popularity").is_empty() {
        return Ok(json!({}));
    }
    match ask_patiently("album_popularity", json!({"artist": artist, "album": title})).await {
        Ok(found) => {
            let v = found.map(|(source, a)| json!({"source": source, "tracks": a["tracks"]})).unwrap_or_else(|| json!({}));
            keep("album_pop", "album_key", key, &v, 30);
            Ok(v)
        }
        Err(error) => {
            let t = now();
            with(|c| c.execute(
                "INSERT INTO album_pop(album_key, fetched, refresh_after, info) VALUES(?1, ?2, ?3, '{}')
                 ON CONFLICT(album_key) DO UPDATE SET refresh_after = excluded.refresh_after",
                rusqlite::params![key, t, t + RETRY],
            ));
            Err(error)
        }
    }
}

/// How popular each song on an album is, as the provider's score per track
/// in the library (higher is more popular). Cached for a month, and misses
/// too; a stale answer is used at once and refreshed in the background.
pub async fn album_popularity(lib: std::sync::Arc<Library>, album: AlbumId) -> Vec<(TrackId, u64)> {
    let Some(al) = lib.album(album).filter(|al| al.kind.is_music()) else { return vec![] };
    let Some(key): Option<String> = lib.db.read(|c| c.query_row("SELECT key FROM albums WHERE id = ?1", [album], |r| r.get(0)).optional()).ok().flatten() else { return vec![] };
    let v = match cached("album_pop", "album_key", &key) {
        Some((v, stale)) => {
            if stale {
                let (artist, title) = (al.artist.clone(), al.title.clone());
                refresh(format!("pop:{key}"), async move { let _ = refresh_popularity(&key, &artist, &title).await; });
            }
            v
        }
        None => refresh_popularity(&key, &al.artist, &al.title).await.unwrap_or_default(),
    };
    let scores: Vec<(String, u64, Option<u64>, Option<u64>)> = v["tracks"].as_array().into_iter().flatten()
        .filter_map(|t| Some((norm_title(t["title"].as_str()?), t["plays"].as_u64()?, t["disc"].as_u64(), t["track"].as_u64())))
        .collect();
    if scores.is_empty() { return vec![]; }
    let mine: Vec<(TrackId, String, i64, i64)> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT id, title, MAX(disc, 1), track_no FROM tracks WHERE album_id = ?1")?;
        st.query_map([album], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }).unwrap_or_default();
    // By title, else by the same place on the same disc.
    mine.into_iter().filter_map(|(id, title, disc, num)| {
        let want = norm_title(&title);
        scores.iter().find(|s| s.0 == want)
            .or_else(|| scores.iter().find(|s| s.3 == Some(num as u64) && s.2.unwrap_or(1) == disc as u64 && num > 0))
            .map(|s| (id, s.1))
    }).collect()
}

/// Text about something by name, kept in `artist_info` under `key`: shown
/// at once if ever found (a stale copy is refreshed in the background),
/// else asked for now. `days`: how long a find and a miss are kept.
async fn about(key: String, kind: &'static str, input: Value, busy: (&'static str, String), days: (i64, i64)) -> Option<(String, String, String)> {
    let fetch = {
        let key = key.clone();
        move || async move {
            let _busy = crate::activity::begin("lookup", busy.0, busy.1);
            let found = crate::plugins::ask(kind, input).await;
            let v = match &found {
                Some((source, a)) => json!({"text": a["text"], "url": a["url"], "source": source}),
                None => json!({}),
            };
            keep("artist_info", "artist_fold", &key, &v, if found.is_some() { days.0 } else { days.1 });
            v
        }
    };
    let v = match cached("artist_info", "artist_fold", &key) {
        Some((v, stale)) => {
            if stale {
                refresh(key, async move { fetch().await; });
            }
            v
        }
        None => fetch().await,
    };
    Some((v["text"].as_str()?.to_string(), v["url"].as_str()?.to_string(), v["source"].as_str().unwrap_or("Wikipedia").to_string()))
}

/// A few paragraphs about a book series, cached for six months (a week if not found).
pub async fn series_info(name: &str) -> Option<(String, String, String)> {
    about(format!("series:{}", fold(name)), "series_info", json!({"name": name}), ("Looking up a series", name.to_string()), (180, 7)).await
}

/// An introduction to a classical work ("Symphony No. 5 in C minor" by
/// Beethoven), cached for a year (a fortnight if not found).
pub async fn work_info(composer: &str, work: &str, catalogue: Option<&str>) -> Option<(String, String, String)> {
    about(format!("work3:{}:{}", fold(composer), fold(work)), "work_info", json!({"composer": composer, "work": work, "catalogue": catalogue.unwrap_or_default()}),
        ("Looking up a piece of music", work.to_string()), (365, 14)).await
}

/// A book's description from the catalogue, for books whose files have
/// none (cached; a miss is shown as none and asked again in the background
/// after a month).
pub async fn book_synopsis(lib: std::sync::Arc<Library>, album: u32) -> Option<String> {
    let al = lib.album(album)?;
    let key: String = lib.db.read(|c| c.query_row("SELECT key FROM albums WHERE id = ?1", [album], |r| r.get(0)).optional()).ok().flatten()?;
    let row: Option<(Option<String>, i64)> = read(|c| c.query_row("SELECT synopsis, fetched FROM book_extra WHERE album_key = ?1", [&key], |r| Ok((r.get(0)?, r.get(1)?))).optional()).flatten();
    let fetch = {
        let key = key.clone();
        move || async move {
            let _busy = crate::activity::begin("lookup", "Looking up a book", al.title.clone());
            let want = crate::artfetch_norm(&al.title);
            let found = crate::plugins::ask("catalogue", json!({"media": "audiobook", "term": format!("{} {}", al.artist, al.title)})).await;
            let syn = found.as_ref().and_then(|(_, v)| {
                v["editions"].as_array()?.iter().find(|e| crate::artfetch_norm(e["title"].as_str().unwrap_or("")) == want).and_then(|e| e["description"].as_str()).map(|d| {
                    strip_tags(&d.replace("<br />", "\n").replace("<br>", "\n").replace("</p>", "\n"))
                })
            }).filter(|s| !s.is_empty());
            let source = found.map(|(s, _)| s).unwrap_or_default();
            with(|c| c.execute("INSERT OR REPLACE INTO book_extra(album_key, synopsis, source, fetched) VALUES(?1, ?2, ?3, ?4)", rusqlite::params![key, syn, source, now()]));
            syn
        }
    };
    match row {
        Some((syn, fetched)) => {
            if syn.is_none() && now() - fetched >= 30 * 86400 {
                refresh(format!("book:{key}"), async move { fetch().await; });
            }
            syn
        }
        None => fetch().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_background_refresh_per_key() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        assert!(refresh("test:one".into(), async move { let _ = rx.await; }));
        assert!(!refresh("test:one".into(), async {}), "a second refresh waits for the first");
        assert!(refresh("test:other".into(), async {}));
        tx.send(()).unwrap();
        for _ in 0..200 {
            if !REFRESHING.get_or_init(Default::default).lock().contains("test:one") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(refresh("test:one".into(), async {}), "free again once done");
    }

    #[tokio::test]
    async fn kept_intros_rechecked_at_most_every_ten_minutes() {
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..3 {
            let r = runs.clone();
            recheck("test:recheck".into(), async move { r.fetch_add(1, std::sync::atomic::Ordering::SeqCst); });
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    #[test]
    fn charts_of_someone_else_are_doubted() {
        let songs: std::collections::HashSet<String> = ["Purple Rain", "Kiss", "Darling Nikki", "When Doves Cry", "Computer Blue", "I Would Die 4 U"].iter().map(|t| norm_title(t)).collect();
        let list = |l: &[&str]| l.iter().map(|t| t.to_string()).collect::<Vec<_>>().into_iter();
        assert!(!doubtful(&songs, list(&["Purple Rain (2015 Paisley Park Remaster)", "Kiss", "1999"])));
        assert!(doubtful(&songs, list(&["Purple Rain (Live In Syracuse, March 30, 1985 - 2022 Remaster)", "Kiss (Live in Paris)", "Darling Nikki (Live)"])));
        assert!(doubtful(&songs, list(&["Super Candy"])));
        // Two songs on a compilation say nothing either way.
        assert!(!doubtful(&songs.into_iter().take(2).collect(), list(&["Super Candy"])));
    }

    #[test]
    fn titles() {
        assert_eq!(norm_title("Dreams - 2004 Remaster"), "dreams");
        assert_eq!(norm_title("Go Your Own Way (Live)"), "go your own way");
        assert_eq!(norm_title("Shape of You [feat. X]"), "shape of you");
        assert_eq!(norm_title("Rock & Roll"), "rock and roll");
        assert_eq!(norm_title("Triumph (feat. Ol' Dirty Bastard, Inspectah Deck"), "triumph");
        assert_eq!(norm_title("Paradise Circus feat. Hope Sandoval"), "paradise circus");
        assert_eq!(norm_title("Forks and Knives {La Fête}"), "forks and knives");
        assert_eq!(norm_title("Da Art of Storytellin' (Pt. 1)"), norm_title("Da Art of Storytellin', Part 1"));
        assert_ne!(norm_title("Vermilion, Pt. 2"), norm_title("Vermilion"));
    }

    /// Which of `library` (title, album, year) `top` (title, album) matches.
    fn matches(artist: &str, top: (&str, &str), library: &[(&str, &str, u32)]) -> Option<&'static str> {
        let mine: Vec<Mine> = library
            .iter()
            .enumerate()
            .map(|(i, (title, album, year))| Mine { id: i as TrackId, title: title.to_string(), album_id: 0, album: album.to_string(), lesser: false, year: *year, duration: 0.0,
                work: None, catalogue: None, part: None, part_no: None, work_id: None, order: i as i64 })
            .collect();
        let keys: Vec<_> = mine.iter().map(|m| (TitleKeys::new(&m.title), norm_title(&m.album))).collect();
        let top = TopTrack { rank: 1, title: top.0.to_string(), plays: None, album: Some(top.1.to_string()), explicit: None };
        pick(artist, &top, &mine, &keys).map(|i| format!("{} / {}", library[i].0, library[i].1).leak() as &str)
    }

    /// Which of the library's classical tracks (title as Classical reads it
    /// into work and part) a top track matches.
    fn classical(top: &str, library: &[&'static str]) -> Option<&'static str> {
        use crate::classical::parse;
        let mine: Vec<Mine> = library.iter().enumerate().map(|(i, t)| {
            let (work, part) = parse::work_and_part(t);
            Mine { id: i as TrackId, title: t.to_string(), album_id: 0, album: "Album".into(), lesser: true, year: 2000, duration: 0.0,
                work: work.as_deref().map(parse::work_key), catalogue: parse::catalogue(t),
                part_no: part.as_deref().and_then(parse::movement_number), part: part.as_deref().map(part_key), work_id: None, order: i as i64 }
        }).collect();
        let keys: Vec<_> = mine.iter().map(|m| (TitleKeys::new(&m.title), norm_title(&m.album))).collect();
        let top = TopTrack { rank: 1, title: top.to_string(), plays: None, album: None, explicit: None };
        pick("Claude Debussy", &top, &mine, &keys).map(|i| library[i])
    }

    #[test]
    fn classical_by_work_and_movement() {
        let lib = ["Suite bergamasque, L. 75 No. 3: Clair de lune", "Suite bergamasque, L. 75 No. 1: Prélude",
            "Symphony No.5 In C Minor, Op.67: Allegro con brio", "Symphony No.5 In C Minor, Op.67: Andante con moto",
            "Orchestral Suite No. 3 in D major, BWV 1068: II. Air", "Symphony No. 7 in A major, Op. 92: II. Allegretto"];
        assert_eq!(classical("Clair de lune", &lib), Some(lib[0]));
        assert_eq!(classical("Suite bergamasque, L. 75: III. Clair de lune", &lib), Some(lib[0]));
        assert_eq!(classical("Symphony No. 5 in C Minor, Op. 67: II. Andante con moto", &lib), Some(lib[3]));
        assert_eq!(classical("Suite No. 3, BWV 1068: Air", &lib), Some(lib[4]));
        assert_eq!(classical("Symphony No. 7 in A Major, Op. 92 : Beethoven: Symphony No. 7 in A Major, Op. 92: II. Allegretto", &lib), Some(lib[5]));
        let chopin = ["Nocturne in F minor, Op. 55, No. 1", "Nocturne No. 2 in E-flat major, Op. 9 No. 2"];
        assert_eq!(classical("Nocturne Op. 27, No. 2", &chopin), None);
        assert_eq!(classical("Nocturnes, Op. 9: No. 2 in E-Flat Major", &chopin), Some(chopin[1]));
        // Another work's movement of the same name isn't it.
        assert_eq!(classical("Symphony No. 9 in D Minor, Op. 125: II. Allegretto", &lib), None);
    }

    #[test]
    fn whole_works() {
        use crate::classical::parse;
        let lib = [("Nocturne No. 2 in E-flat major, Op. 9 No. 2", "Chopin", 1), ("Prelude in D-flat major, Op. 28 No. 15 \"Raindrop\"", "Chopin", 1),
            ("Peer Gynt Suite No. 1, Op. 46: Au matin", "Peer Gynt", 2), ("Peer Gynt Suite No. 1, Op. 46: Dans le hall du roi de la montagne", "Peer Gynt", 2),
            ("Opening", "Glassworks", 3), ("Floe", "Glassworks", 3), ("Vessels", "Koyaanisqatsi", 4)];
        let mine: Vec<Mine> = lib.iter().enumerate().map(|(i, (t, al, a))| {
            let (work, part) = parse::work_and_part(t);
            Mine { id: i as TrackId, title: t.to_string(), album_id: *a, album: al.to_string(), lesser: false, year: 2000, duration: 0.0,
                work: work.as_deref().map(parse::work_key).or_else(|| Some(parse::work_key(t))), catalogue: parse::catalogue(t),
                part_no: part.as_deref().and_then(parse::movement_number), part: part.as_deref().map(part_key), work_id: Some(i as i64), order: i as i64 }
        }).collect();
        let w = |t: &str| whole_work(&TopTrack { rank: 1, title: t.into(), plays: None, album: None, explicit: None }, &mine, &[]).map(|i| lib[i].0);
        assert_eq!(w("Nocturnes, op. 9"), Some(lib[0].0));
        assert_eq!(w("Preludes, op. 28"), Some(lib[1].0));
        assert_eq!(w("Peer Gynt Suite no. 1, op. 46"), Some(lib[2].0));
        assert_eq!(w("Glassworks"), Some(lib[4].0));
        assert_eq!(w("Koyaanisquatsi"), Some(lib[6].0));
        assert_eq!(w("Akhnaten"), None);
        assert_eq!(w("Nocturnes, op. 27"), None);
        assert_eq!(w("Koyaanisquatsi, film score"), Some(lib[6].0));
        assert!(!near("ballade 1", "ballade 2"));
        let movement = Mine { id: 0, title: "Symphony No. 5 in C minor, Op. 67: I. Allegro con brio".into(), album_id: 0, album: "A".into(), lesser: false, year: 0, duration: 0.0,
            work: Some(parse::work_key("Symphony No. 5 in C minor, Op. 67")), catalogue: Some("Op. 67".into()), part: Some("allegro con brio".into()), part_no: Some(1), work_id: Some(1), order: 0 };
        assert!(names_whole_work("Symphony no. 5 in C minor, op. 67", &movement));
        assert!(!names_whole_work("Symphony No. 5 in C Minor, Op. 67: I. Allegro con brio", &movement));
        assert!(!names_whole_work("Allegro con brio", &movement));
    }

    #[test]
    fn movements_of_works() {
        let glass = [("Opening", "Glassworks", 1985), ("Floe", "Glassworks", 1985), ("Primacy of Number", "Naqoyqatsi", 2002), ("Act I, Scene 1: Train", "Einstein on the Beach", 1979)];
        let m = |t: &str, a: &str| matches("Philip Glass", (t, a), &glass);
        assert_eq!(m("Glassworks : Glass: Glassworks: Opening", "Philip Glass: Piano Works"), Some("Opening / Glassworks"));
        assert_eq!(m("Glassworks: I. Opening", "Glassworks"), Some("Opening / Glassworks"));
        assert_eq!(m("Naqoyqatsi : Glass: Naqoyqatsi: Primacy Of Number", "Philip Glass for cello"), Some("Primacy of Number / Naqoyqatsi"));
        // A part of the name the library can't account for: another work.
        assert_eq!(m("Koyaanisqatsi: Opening", "Koyaanisqatsi"), None);
        assert_eq!(m("Train", "Glass: Greatest Hits"), None);
        // The work only in the library's title: on the same album.
        let prodigy = [("The Narcotic Suite: 3 Kilos", "Music for the Jilted Generation", 1994)];
        assert_eq!(matches("The Prodigy", ("3 Kilos", "Music for the Jilted Generation"), &prodigy), Some("The Narcotic Suite: 3 Kilos / Music for the Jilted Generation"));
        assert_eq!(matches("The Prodigy", ("3 Kilos", "Their Law: The Singles"), &prodigy), None);
        // A live medley isn't the studio song.
        assert_eq!(matches("The Band", ("The Last Waltz Suite: The Weight", "The Last Waltz"), &[("The Weight", "Music From Big Pink", 1968)]), None);
    }

    #[test]
    fn punctuation_and_spelling() {
        let m = |t: &str, lib: &str| matches("X", (t, "Elsewhere"), &[(lib, "Album", 2000)]).is_some();
        assert!(m("Single Handed Sailor", "Single-Handed Sailor"));
        assert!(m("Ma Me O Beach", "Ma-Me-O-Beach"));
        assert!(m("1,2,3,4", "1, 2, 3, 4"));
        assert!(m("Heaven-Hell", "Heaven / Hell"));
        assert!(m("Build It Up, Tear It Down", "Build It Up - Tear It Down"));
        assert!(m("California Dreaming", "California Dreamin'"));
        assert!(m("Da Art of Storytellin' (Pt. 1)", "Da Art of Storytellin', Part 1"));
        assert!(m("Paradise Circus", "Paradise Circus feat. Hope Sandoval"));
        assert!(m("Back of Love", "The Back of Love"));
        assert!(m("Theme from M*A*S*H (Suicide Is Painless)", "Suicide Is Painless (Theme From MASH)"));
        assert!(m("An Ode To No One (Remastered 2012)", "Fuck You (An Ode to No One)"));
        // Different songs that share words.
        assert!(!m("Vermilion, Pt. 2", "Vermilion"));
        assert!(!m("Price of Gasoline", "Price of Gas"));
        assert!(!m("Titus Andronicus", "Titus Andronicus Forever"));
        assert!(!m("Encore", "Numb / Encore"));
        assert!(!m("Go", "Go!!! (Live)  Remix"));
    }

    #[test]
    fn prefers_the_studio_original() {
        let lib = [("Mad Rush", "Solo Piano", 2014), ("Mad Rush", "Glass Organ Works", 1993)];
        assert_eq!(matches("Philip Glass", ("Mad Rush", "x"), &lib), Some("Mad Rush / Glass Organ Works"));
    }
}
