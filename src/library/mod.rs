//! The media library, stored in SQLite.
//!
//! One database file holds the library (music and audiobooks), full-text
//! search, play statistics, audiobook progress and the server's settings.
//! Reads use a small pool of connections (WAL mode, so they never block on
//! the scanner); writes go through a single writer connection.

pub mod aliases;
pub mod analysis;
pub mod dj;
pub mod artwork;
pub mod best;
pub mod books;
pub mod coverqueue;
pub mod explicit;
pub mod lyrics;
mod listening;
mod mixes;
pub mod nfo;
pub mod query;
pub mod removal;
pub mod scan;
pub mod tagedit;
pub mod tagqueue;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub type TrackId = u32;
pub type AlbumId = u32;
pub type ArtistId = u32;
pub type GenreId = u32;
pub type DirId = u32;

#[derive(Default)]
pub struct SimilarAlbums {
    pub title: Option<String>,
    pub recent: Vec<AlbumId>,
    pub albums: Vec<AlbumId>,
}

/// Which library a folder, track or album belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Hash)]
pub enum Kind {
    Music = 0,
    Audiobook = 1,
    /// Its own library of songs, beside Music: never mixed into music
    /// browsing, shuffles or the DJ, and music never into it.
    Classical = 2,
}

impl Kind {
    pub fn from_i64(v: i64) -> Kind {
        match v {
            1 => Kind::Audiobook,
            2 => Kind::Classical,
            _ => Kind::Music,
        }
    }

    /// Songs rather than books: music or classical.
    pub fn is_music(self) -> bool {
        self != Kind::Audiobook
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Format {
    Flac,
    Mp3,
    Aac,
    Alac,
    Vorbis,
    Opus,
    Wav,
    Aiff,
    WavPack,
    Ape,
    Other,
}

impl Format {
    pub fn from_ext(ext: &str) -> Option<Format> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "flac" | "flc" => Format::Flac,
            "mp3" | "mp2" => Format::Mp3,
            "m4a" | "m4b" | "mp4" | "aac" => Format::Aac,
            "ogg" | "oga" => Format::Vorbis,
            "opus" => Format::Opus,
            "wav" => Format::Wav,
            "aif" | "aiff" | "aifc" => Format::Aiff,
            "wv" => Format::WavPack,
            "ape" => Format::Ape,
            _ => return None,
        })
    }
    pub fn from_u8(v: u8) -> Format {
        use Format::*;
        [Flac, Mp3, Aac, Alac, Vorbis, Opus, Wav, Aiff, WavPack, Ape, Other].get(v as usize).copied().unwrap_or(Other)
    }
    pub fn lms_type(self) -> &'static str {
        match self {
            Format::Flac => "flc",
            Format::Mp3 => "mp3",
            Format::Aac => "aac",
            Format::Alac => "alc",
            Format::Vorbis => "ogg",
            Format::Opus => "ops",
            Format::Wav => "wav",
            Format::Aiff => "aif",
            Format::WavPack => "wvp",
            Format::Ape => "ape",
            Format::Other => "unk",
        }
    }
    pub fn lossless(self) -> bool {
        matches!(self, Format::Flac | Format::Alac | Format::Wav | Format::Aiff | Format::WavPack | Format::Ape)
    }
}

pub mod flags {
    /// Treat as explicit: the verdict from the reasons below (see `explicit`).
    pub const EXPLICIT: u8 = 1;
    /// The file's advisory tag says clean.
    pub const CLEAN: u8 = 2;
    pub const COMPILATION: u8 = 4;
    /// The file's advisory tag says explicit.
    pub const TAG_EXPLICIT: u8 = 8;
    /// The lyrics use a word from `lyrics.explicit_words`.
    pub const LYRICS_EXPLICIT: u8 = 16;
}

/// Replay gain in hundredths of a dB; `RG_NONE` when absent.
pub const RG_NONE: i16 = i16::MIN;

/// Artist role flags (artists.roles).
pub mod roles {
    pub const MUSIC: i64 = 1;
    pub const AUTHOR: i64 = 2;
    pub const COMPOSER: i64 = 4;
}

/// Everything about one track, as callers need it.
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub id: TrackId,
    pub path: PathBuf,
    pub kind: Kind,
    pub title: String,
    pub album_id: Option<AlbumId>,
    pub album: String,
    pub album_artist: Option<(ArtistId, String)>,
    pub artists: Vec<(ArtistId, String)>,
    pub composers: Vec<(ArtistId, String)>,
    pub genres: Vec<(GenreId, String)>,
    pub track_no: u16,
    pub disc: u16,
    pub discs: u16,
    pub year: u16,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bits: u8,
    pub channels: u8,
    pub bitrate_kbps: u16,
    pub format: Format,
    pub flags: u8,
    pub rg_track: i16,
    pub rg_album: i16,
    pub size: u64,
    pub mtime: i64,
    pub added: u32,
    pub compilation: bool,
    pub lyrics: bool,
}

impl TrackInfo {
    pub fn explicit(&self) -> bool {
        self.flags & flags::EXPLICIT != 0
    }
    pub fn artist_names(&self) -> String {
        self.artists.iter().map(|a| a.1.as_str()).collect::<Vec<_>>().join(", ")
    }
    pub fn genre_names(&self) -> String {
        self.genres.iter().map(|a| a.1.as_str()).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Clone, Debug)]
pub struct AlbumInfo {
    pub id: AlbumId,
    pub kind: Kind,
    pub title: String,
    pub sort: String,
    pub artist_id: Option<ArtistId>,
    pub artist: String,
    pub year: u16,
    pub discs: u16,
    pub compilation: bool,
    /// Any song is explicit.
    pub explicit: bool,
    /// How many songs are explicit.
    pub explicit_songs: u32,
    pub added: u32,
    pub duration_ms: u32,
    pub art_track: Option<TrackId>,
    pub tracks: u32,
    pub dir_id: Option<DirId>,
}

#[derive(Clone, Debug)]
pub struct DirInfo {
    pub id: DirId,
    pub name: String,
    pub path: PathBuf,
}

fn ascii(s: &str) -> std::borrow::Cow<'_, str> {
    if s.is_ascii() { s.into() } else { deunicode::deunicode(s).into() }
}

/// Fold a string for searching / sorting: transliterate to ASCII, lowercase,
/// keep alphanumerics, collapse whitespace.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = true;
    for c in ascii(s).chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            space = false;
        } else if !space && (c.is_whitespace() || matches!(c, '-' | '_' | '/' | '&' | '.' | ',')) {
            out.push(' ');
            space = true;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Like `fold`, but punctuation closes up instead of parting words: "U.S.
/// Girls" is "us girls" and "AC/DC" is "acdc". Initials close up when they're
/// spaced out too ("R. E. M."), and a lone "&" or "+" is "and".
pub fn joined(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut initials = false;
    for part in ascii(s).split_whitespace() {
        let mut word = fold(part).replace(' ', "");
        if word.is_empty() {
            if !matches!(part, "&" | "+") { continue; }
            word.push_str("and");
        }
        let initial = word.len() == 1;
        if !out.is_empty() && !(initial && initials) { out.push(' '); }
        out.push_str(&word);
        initials = initial;
    }
    out
}

/// Whether a name has every word of a search, however either is punctuated.
pub fn name_matches(name: &str, search: &str) -> bool {
    let names = [fold(name), joined(name)];
    [fold(search), joined(search)].iter().any(|s| !s.is_empty() && s.split(' ').all(|w| names.iter().any(|n| n.contains(w))))
}

/// Text for the search index. Searches lose their apostrophes ("you're"
/// becomes "youre"), so the index does too: otherwise it holds "you" and "re".
/// Punctuated text is there twice, as written and `joined`, so "U.S. Girls"
/// is found by "u s girls" and "us girls".
pub fn fts_text(s: &str) -> String {
    let mut text: String = s.chars().filter(|c| !matches!(c, '\'' | '\u{2019}' | '\u{2018}' | '\u{02bc}')).collect();
    let joined = joined(&text);
    let lower = text.to_lowercase();
    if !joined.is_empty() && !lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).eq(joined.split(' ')) {
        text.push(' ');
        text.push_str(&joined);
    }
    text
}

/// SQL dropping the apostrophes `fts_text` does, for index rows written before it.
const FTS_STRIP_APOSTROPHES: &str = "replace(replace(replace(replace(text, char(39), ''), char(8217), ''), char(8216), ''), char(700), '')";

/// Sort key: folded with leading articles removed.
pub fn sort_key(s: &str) -> String {
    let f = fold(s);
    for art in ["the ", "a ", "an ", "le ", "la ", "les ", "el ", "los ", "die ", "der "] {
        if let Some(rest) = f.strip_prefix(art) {
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    f
}

/// Search index rows are keyed `id * 4 + {0 track, 1 album, 2 artist}`.
const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS dirs(id INTEGER PRIMARY KEY, parent INTEGER, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE, kind INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS dirs_parent ON dirs(parent);
CREATE TABLE IF NOT EXISTS artists(id INTEGER PRIMARY KEY, name TEXT NOT NULL, sort TEXT NOT NULL, fold TEXT NOT NULL UNIQUE, roles INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS artists_sort ON artists(sort);
CREATE TABLE IF NOT EXISTS genres(id INTEGER PRIMARY KEY, name TEXT NOT NULL, fold TEXT NOT NULL UNIQUE, used INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS albums(id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, kind INTEGER NOT NULL, title TEXT NOT NULL, sort TEXT NOT NULL,
  artist_id INTEGER, aa_from_tag INTEGER NOT NULL DEFAULT 0, title_from_tag INTEGER NOT NULL DEFAULT 1,
  year INTEGER NOT NULL DEFAULT 0, discs INTEGER NOT NULL DEFAULT 1, compilation INTEGER NOT NULL DEFAULT 0, explicit INTEGER NOT NULL DEFAULT 0,
  dir_id INTEGER, added INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0, art_track INTEGER, tracks INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS albums_sort ON albums(kind, sort);
CREATE INDEX IF NOT EXISTS albums_added ON albums(kind, added);
CREATE INDEX IF NOT EXISTS albums_artist ON albums(artist_id);
CREATE TABLE IF NOT EXISTS tracks(id INTEGER PRIMARY KEY, dir_id INTEGER NOT NULL, file TEXT NOT NULL, kind INTEGER NOT NULL,
  title TEXT NOT NULL, sort TEXT NOT NULL, album_id INTEGER, track_no INTEGER NOT NULL DEFAULT 0, disc INTEGER NOT NULL DEFAULT 0,
  year INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0, sample_rate INTEGER NOT NULL DEFAULT 0, bits INTEGER NOT NULL DEFAULT 0,
  channels INTEGER NOT NULL DEFAULT 0, bitrate INTEGER NOT NULL DEFAULT 0, format INTEGER NOT NULL DEFAULT 10, flags INTEGER NOT NULL DEFAULT 0,
  rg_track INTEGER NOT NULL DEFAULT -32768, rg_album INTEGER NOT NULL DEFAULT -32768, size INTEGER NOT NULL DEFAULT 0, mtime INTEGER NOT NULL DEFAULT 0,
  added INTEGER NOT NULL DEFAULT 0, aa_tag TEXT NOT NULL DEFAULT '', lyrics INTEGER NOT NULL DEFAULT 0, UNIQUE(dir_id, file));
CREATE INDEX IF NOT EXISTS tracks_album ON tracks(album_id, disc, track_no);
CREATE INDEX IF NOT EXISTS tracks_sort ON tracks(kind, sort);
CREATE INDEX IF NOT EXISTS tracks_added ON tracks(kind, added);
CREATE TABLE IF NOT EXISTS track_artists(track_id INTEGER NOT NULL, artist_id INTEGER NOT NULL, role INTEGER NOT NULL, pos INTEGER NOT NULL, PRIMARY KEY(track_id, role, artist_id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS track_artists_artist ON track_artists(artist_id, role, track_id);
CREATE TABLE IF NOT EXISTS track_genres(track_id INTEGER NOT NULL, genre_id INTEGER NOT NULL, PRIMARY KEY(track_id, genre_id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS track_genres_genre ON track_genres(genre_id, track_id);
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(text, kind UNINDEXED, ref UNINDEXED, tokenize = 'unicode61 remove_diacritics 2');
CREATE TABLE IF NOT EXISTS allowed(profile TEXT NOT NULL, kind TEXT NOT NULL, id INTEGER NOT NULL, PRIMARY KEY(profile, kind, id)) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS radio_progress(listener TEXT NOT NULL, source TEXT NOT NULL, position_ms INTEGER NOT NULL,
  finished INTEGER NOT NULL, updated INTEGER NOT NULL, listened_ms INTEGER, PRIMARY KEY(listener, source)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS audit_event(id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, kind TEXT NOT NULL,
 user_id INTEGER, user_name TEXT, player TEXT, detail TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS audit_event_user ON audit_event(user_id, id DESC);
CREATE INDEX IF NOT EXISTS audit_event_player ON audit_event(player, id DESC);
CREATE TABLE IF NOT EXISTS players(id TEXT PRIMARY KEY, prefs TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS profiles(name TEXT PRIMARY KEY, rules TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS favorites(pos INTEGER PRIMARY KEY, title TEXT NOT NULL, url TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS stats(path TEXT PRIMARY KEY, plays INTEGER NOT NULL DEFAULT 0, last_played INTEGER NOT NULL DEFAULT 0, rating INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS stats_last_played ON stats(last_played);
CREATE INDEX IF NOT EXISTS stats_plays ON stats(plays);
CREATE TABLE IF NOT EXISTS album_progress(listener TEXT NOT NULL, album_key TEXT NOT NULL, track_id INTEGER NOT NULL,
  offset_ms INTEGER NOT NULL, updated INTEGER NOT NULL, PRIMARY KEY(listener, album_key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS book_progress(player TEXT NOT NULL, album_id INTEGER NOT NULL, track_id INTEGER NOT NULL, offset_ms INTEGER NOT NULL,
  book_ms INTEGER NOT NULL, updated INTEGER NOT NULL, PRIMARY KEY(player, album_id));
CREATE TABLE IF NOT EXISTS book_sessions(id INTEGER PRIMARY KEY, player TEXT NOT NULL, album_id INTEGER NOT NULL, start_ms INTEGER NOT NULL,
  end_ms INTEGER NOT NULL, started INTEGER NOT NULL, ended INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS book_sessions_player ON book_sessions(player, album_id, ended);
CREATE TABLE IF NOT EXISTS bedtime_books(listener TEXT PRIMARY KEY, album_key TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS explicit_marks(path TEXT PRIMARY KEY, explicit INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS child_safe_books(album_key TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS collapsed_book_shelves(user_id INTEGER NOT NULL, band INTEGER NOT NULL, PRIMARY KEY(user_id, band));
CREATE TABLE IF NOT EXISTS intake_jobs(id TEXT PRIMARY KEY, revision TEXT NOT NULL, job TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS book_age_ratings(album_key TEXT PRIMARY KEY, minimum_age INTEGER CHECK(minimum_age BETWEEN 0 AND 18),
  source TEXT NOT NULL, source_url TEXT);
CREATE TABLE IF NOT EXISTS artist_aliases(artist_fold TEXT NOT NULL, alias TEXT NOT NULL, key TEXT NOT NULL, source TEXT NOT NULL DEFAULT '',
  PRIMARY KEY(artist_fold, key)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS artist_aliases_key ON artist_aliases(key);
CREATE TABLE IF NOT EXISTS classical_composers(id INTEGER PRIMARY KEY, name TEXT NOT NULL, fold TEXT NOT NULL UNIQUE, short TEXT NOT NULL,
  sort TEXT NOT NULL, born INTEGER, died INTEGER, period TEXT, nation TEXT, artist_id INTEGER);
CREATE TABLE IF NOT EXISTS classical_works(id INTEGER PRIMARY KEY, composer_id INTEGER NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL,
  catalogue TEXT, UNIQUE(composer_id, key));
CREATE TABLE IF NOT EXISTS classical_tracks(track_id INTEGER PRIMARY KEY, album_id INTEGER NOT NULL, composer_id INTEGER, work_id INTEGER,
  part TEXT, part_no INTEGER);
CREATE INDEX IF NOT EXISTS classical_tracks_composer ON classical_tracks(composer_id);
CREATE INDEX IF NOT EXISTS classical_tracks_work ON classical_tracks(work_id);
CREATE INDEX IF NOT EXISTS classical_tracks_album ON classical_tracks(album_id);
CREATE TABLE IF NOT EXISTS classical_tags(track_id INTEGER PRIMARY KEY, mtime INTEGER NOT NULL, work TEXT, movement TEXT, movement_no INTEGER,
  credits TEXT NOT NULL DEFAULT '[]');
CREATE TABLE IF NOT EXISTS classical_album_marks(album_key TEXT PRIMARY KEY, classical INTEGER NOT NULL);
"#;

pub type DbResult<T> = rusqlite::Result<T>;

fn open_conn(path: &Path) -> DbResult<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=10000; \
         PRAGMA cache_size=-4000; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=OFF;",
    )?;
    rusqlite::vtab::array::load_module(&c)?;
    Ok(c)
}

pub struct Db {
    path: PathBuf,
    pool: Mutex<Vec<Connection>>,
    writer: Mutex<Connection>,
}

impl Db {
    pub fn open(path: &Path) -> DbResult<Db> {
        let mut w = open_conn(path)?;
        w.execute_batch(SCHEMA)?;
        w.execute_batch(analysis::SCHEMA)?;
        w.execute_batch(tagqueue::SCHEMA)?;
        w.execute_batch(coverqueue::SCHEMA)?;
        w.execute_batch(crate::podcasts::SCHEMA)?;
        w.execute_batch(crate::users::SCHEMA)?;
        w.execute_batch(crate::scrobble::SCHEMA)?;
        w.execute_batch(crate::prefs::SCHEMA)?;
        crate::users::migrate_sessions(&mut w)?;
        w.execute_batch(crate::remote::SCHEMA)?;
        if !w.prepare("SELECT 1 FROM pragma_table_info('radio_progress') WHERE name = 'listened_ms'")?.exists([])? {
            w.execute_batch("ALTER TABLE radio_progress ADD COLUMN listened_ms INTEGER")?;
        }
        if !w.prepare("SELECT 1 FROM pragma_table_info('podcasts') WHERE name = 'apple_id'")?.exists([])? {
            w.execute_batch("ALTER TABLE podcasts ADD COLUMN apple_id TEXT")?;
        }
        w.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS podcasts_by_apple_id ON podcasts(apple_id) WHERE apple_id IS NOT NULL")?;
        if !w.prepare("SELECT 1 FROM pragma_table_info('podcast_progress') WHERE name = 'listened_ms'")?.exists([])? {
            w.execute_batch("ALTER TABLE podcast_progress ADD COLUMN listened_ms INTEGER")?;
        }
        if !w.prepare("SELECT 1 FROM pragma_table_info('users') WHERE name = 'book_age'")?.exists([])? {
            w.execute_batch("ALTER TABLE users ADD COLUMN book_age INTEGER CHECK(book_age BETWEEN 0 AND 18)")?;
        }
        if !w.prepare("SELECT 1 FROM pragma_table_info('users') WHERE name = 'announce'")?.exists([])? {
            w.execute_batch("ALTER TABLE users ADD COLUMN announce INTEGER")?;
        }
        let has_control_ip = w.prepare("SELECT 1 FROM pragma_table_info('users') WHERE name = 'control_ip'")?.exists([])?;
        if has_control_ip {
            let tx = w.transaction()?;
            tx.execute_batch(
                "INSERT INTO user_control_ips(ip, user_id) SELECT control_ip, id FROM users WHERE control_ip IS NOT NULL AND control_ip <> '';
                 DROP INDEX IF EXISTS users_control_ip;
                 ALTER TABLE users DROP COLUMN control_ip;",
            )?;
            tx.commit()?;
        }
        // Listening sessions remember where the listener last did something.
        if !w.prepare("SELECT 1 FROM pragma_table_info('book_sessions') WHERE name = 'touched_ms'")?.exists([])? {
            w.execute_batch("ALTER TABLE book_sessions ADD COLUMN touched_ms INTEGER")?;
        }
        // Activity gained where each event came from.
        if !w.prepare("SELECT 1 FROM pragma_table_info('audit_event') WHERE name = 'source'")?.exists([])? {
            w.execute_batch("ALTER TABLE audit_event ADD COLUMN source TEXT")?;
        }
        // Then a link to what was played, and a kind of its own for playing.
        if !w.prepare("SELECT 1 FROM pragma_table_info('audit_event') WHERE name = 'link'")?.exists([])? {
            w.execute_batch(
                "BEGIN;
                 ALTER TABLE audit_event ADD COLUMN link TEXT;
                 UPDATE audit_event SET kind = 'player.play' WHERE kind = 'player.command'
                   AND (detail LIKE 'Played _%' OR detail LIKE 'Queued _%' OR detail LIKE 'Added _% to the queue');
                 COMMIT;",
            )?;
        }
        // And the address of what was played, for suggesting favourites.
        if !w.prepare("SELECT 1 FROM pragma_table_info('audit_event') WHERE name = 'item'")?.exists([])? {
            w.execute_batch("ALTER TABLE audit_event ADD COLUMN item TEXT")?;
        }
        w.execute_batch("CREATE INDEX IF NOT EXISTS audit_event_kind ON audit_event(kind, id DESC)")?;
        // Favourites gained an owner (NULL = everyone).
        let has_player: bool = w.prepare("SELECT 1 FROM pragma_table_info('favorites') WHERE name = 'player'")?.exists([])?;
        if !has_player {
            w.execute_batch("ALTER TABLE favorites ADD COLUMN player TEXT")?;
        }
        // Tracks gained book series (from tags). Existing files have none
        // until they change: the tags are only read when a file does.
        let has_series: bool = w.prepare("SELECT 1 FROM pragma_table_info('tracks') WHERE name = 'series'")?.exists([])?;
        if !has_series {
            w.execute_batch("ALTER TABLE tracks ADD COLUMN series TEXT; ALTER TABLE tracks ADD COLUMN series_part TEXT;")?;
        }
        // The explicit bit became a verdict; until now it only came from tags.
        if !w.prepare("SELECT 1 FROM settings WHERE key = 'explicit_reasons'")?.exists([])? {
            w.execute_batch(&format!(
                "UPDATE tracks SET flags = flags | {} WHERE (flags & {}) != 0; INSERT INTO settings(key, value) VALUES('explicit_reasons', '1');",
                flags::TAG_EXPLICIT, flags::EXPLICIT,
            ))?;
        }
        // albums.explicit became a count of explicit songs (was 0 or 1).
        if !w.prepare("SELECT 1 FROM settings WHERE key = 'explicit_counts'")?.exists([])? {
            w.execute_batch(
                "UPDATE albums SET explicit = (SELECT COUNT(*) FROM tracks t WHERE t.album_id = albums.id AND (t.flags & 1) != 0);
                 INSERT INTO settings(key, value) VALUES('explicit_counts', '1');",
            )?;
        }
        // The Medic no longer reviews high-bitrate audio: forget its kept choices.
        w.execute_batch("DELETE FROM settings WHERE key GLOB 'medic.keep.*'")?;
        // The index drops apostrophes, as searches do ("You’re Welcome").
        if !w.prepare("SELECT 1 FROM settings WHERE key = 'fts_apostrophes'")?.exists([])? {
            w.execute_batch(&format!(
                "UPDATE fts SET text = {FTS_STRIP_APOSTROPHES} WHERE text <> {FTS_STRIP_APOSTROPHES};
                 INSERT INTO settings(key, value) VALUES('fts_apostrophes', '1');",
            ))?;
        }
        // Songs are found by their composer too, not only title and artist.
        if !w.prepare("SELECT 1 FROM settings WHERE key = 'fts_composers'")?.exists([])? {
            w.execute_batch(&format!(
                "UPDATE fts SET text = text || ' ' || (SELECT group_concat(a.name, ' ') FROM track_artists ta JOIN artists a ON a.id = ta.artist_id
                   WHERE ta.track_id = fts.ref AND ta.role = 1)
                 WHERE kind = 't' AND ref IN (SELECT track_id FROM track_artists WHERE role = 1);
                 UPDATE fts SET text = {FTS_STRIP_APOSTROPHES} WHERE kind = 't' AND text <> {FTS_STRIP_APOSTROPHES};
                 INSERT INTO settings(key, value) VALUES('fts_composers', '1');",
            ))?;
        }
        // Punctuated names are found with the punctuation left out.
        if !w.prepare("SELECT 1 FROM settings WHERE key = 'fts_joined'")?.exists([])? {
            let tx = w.transaction()?;
            let rows = tx.prepare("SELECT rowid, text FROM fts")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<DbResult<Vec<(i64, String)>>>()?;
            for (id, text) in rows {
                let new = fts_text(&text);
                if new != text {
                    tx.prepare_cached("UPDATE fts SET text = ?2 WHERE rowid = ?1")?.execute(params![id, new])?;
                }
            }
            tx.execute("INSERT INTO settings(key, value) VALUES('fts_joined', '1')", [])?;
            tx.commit()?;
        }
        let v: Option<i64> = w
            .query_row("SELECT value FROM meta WHERE key='schema'", [], |r| r.get::<_, String>(0))
            .optional()?
            .and_then(|s| s.parse().ok());
        if v.is_none() {
            w.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('schema', ?1)", [SCHEMA_VERSION.to_string()])?;
        }
        Ok(Db { path: path.to_path_buf(), pool: Mutex::new(Vec::new()), writer: Mutex::new(w) })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Run a read on a pooled connection.
    pub fn read<R>(&self, f: impl FnOnce(&Connection) -> DbResult<R>) -> DbResult<R> {
        let conn = self.pool.lock().pop();
        let conn = match conn {
            Some(c) => c,
            None => open_conn(&self.path)?,
        };
        let r = f(&conn);
        let mut pool = self.pool.lock();
        if pool.len() < 4 {
            pool.push(conn);
        }
        r
    }

    /// Run a write on the single writer connection.
    pub fn write<R>(&self, f: impl FnOnce(&mut Connection) -> DbResult<R>) -> DbResult<R> {
        let mut w = self.writer.lock();
        f(&mut w)
    }

    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.read(|c| c.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional()).ok().flatten()
    }
    pub fn set_setting(&self, key: &str, value: Option<&str>) {
        let r = self.write(|c| match value {
            Some(v) => c.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, ?2)", params![key, v]),
            None => c.execute("DELETE FROM settings WHERE key=?1", [key]),
        });
        if let Err(e) = r {
            tracing::error!("saving setting {key}: {e}");
        }
    }
}

pub struct Library {
    pub db: Db,
    generation: AtomicU64,
}

pub type SharedLibrary = std::sync::Arc<Library>;

fn split_pairs(s: Option<String>) -> Vec<(u32, String)> {
    s.map(|s| {
        s.split('\u{1e}')
            .filter_map(|p| p.split_once('\u{1f}').and_then(|(id, name)| Some((id.parse().ok()?, name.to_string()))))
            .collect()
    })
    .unwrap_or_default()
}

pub(crate) const TRACK_COLS: &str = "t.id, d.path, t.file, t.kind, t.title, t.album_id, COALESCE(al.title, ''), al.artist_id, aa.name, \
 t.track_no, t.disc, COALESCE(al.discs, 1), t.year, t.duration_ms, t.sample_rate, t.bits, t.channels, t.bitrate, t.format, t.flags, \
 t.rg_track, t.rg_album, t.size, t.mtime, t.added, COALESCE(al.compilation, 0), t.lyrics, \
 (SELECT group_concat(a.id || char(31) || a.name, char(30) ORDER BY ta.pos) FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id = t.id AND ta.role = 0), \
 (SELECT group_concat(a.id || char(31) || a.name, char(30) ORDER BY ta.pos) FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id = t.id AND ta.role = 1), \
 (SELECT group_concat(g.id || char(31) || g.name, char(30)) FROM track_genres tg JOIN genres g ON g.id = tg.genre_id WHERE tg.track_id = t.id)";

pub(crate) const TRACK_FROM: &str =
    "FROM tracks t JOIN dirs d ON d.id = t.dir_id LEFT JOIN albums al ON al.id = t.album_id LEFT JOIN artists aa ON aa.id = al.artist_id";

pub(crate) fn track_from_row(r: &rusqlite::Row) -> DbResult<TrackInfo> {
    let dir: String = r.get(1)?;
    let file: String = r.get(2)?;
    let aa_id: Option<u32> = r.get(7)?;
    let aa_name: Option<String> = r.get(8)?;
    Ok(TrackInfo {
        id: r.get(0)?,
        path: Path::new(&dir).join(&file),
        kind: Kind::from_i64(r.get(3)?),
        title: r.get(4)?,
        album_id: r.get(5)?,
        album: r.get(6)?,
        album_artist: aa_id.zip(aa_name),
        track_no: r.get(9)?,
        disc: r.get(10)?,
        discs: r.get(11)?,
        year: r.get(12)?,
        duration_ms: r.get(13)?,
        sample_rate: r.get(14)?,
        bits: r.get(15)?,
        channels: r.get(16)?,
        bitrate_kbps: r.get(17)?,
        format: Format::from_u8(r.get::<_, i64>(18)? as u8),
        flags: r.get::<_, i64>(19)? as u8,
        rg_track: r.get(20)?,
        rg_album: r.get(21)?,
        size: r.get::<_, i64>(22)? as u64,
        mtime: r.get(23)?,
        added: r.get(24)?,
        compilation: r.get::<_, i64>(25)? != 0,
        lyrics: r.get::<_, i64>(26)? != 0,
        artists: split_pairs(r.get(27)?),
        composers: split_pairs(r.get(28)?),
        genres: split_pairs(r.get(29)?),
    })
}

pub(crate) const ALBUM_COLS: &str = "al.id, al.kind, al.title, al.sort, al.artist_id, COALESCE(a.name, ''), al.year, al.discs, al.compilation, \
 al.explicit, al.added, al.duration_ms, al.art_track, al.tracks, al.dir_id";
pub(crate) const ALBUM_FROM: &str = "FROM albums al LEFT JOIN artists a ON a.id = al.artist_id";

pub(crate) fn album_from_row(r: &rusqlite::Row) -> DbResult<AlbumInfo> {
    Ok(AlbumInfo {
        id: r.get(0)?,
        kind: Kind::from_i64(r.get(1)?),
        title: r.get(2)?,
        sort: r.get(3)?,
        artist_id: r.get(4)?,
        artist: r.get(5)?,
        year: r.get(6)?,
        discs: r.get(7)?,
        compilation: r.get::<_, i64>(8)? != 0,
        explicit: r.get::<_, i64>(9)? != 0,
        explicit_songs: r.get::<_, i64>(9)?.max(0) as u32,
        added: r.get(10)?,
        duration_ms: r.get(11)?,
        art_track: r.get(12)?,
        tracks: r.get(13)?,
        dir_id: r.get(14)?,
    })
}

pub(crate) fn id_array(ids: &[u32]) -> rusqlite::vtab::array::Array {
    std::rc::Rc::new(ids.iter().map(|i| rusqlite::types::Value::Integer(*i as i64)).collect())
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Counts {
    pub tracks: u64,
    pub albums: u64,
    pub artists: u64,
    pub genres: u64,
    pub duration_s: u64,
    pub books: u64,
}

impl Library {
    pub fn open(path: &Path) -> DbResult<Library> {
        let db = Db::open(path)?;
        let gen_: u64 = db.get_setting("library_generation").and_then(|s| s.parse().ok()).unwrap_or(1);
        Ok(Library { db, generation: AtomicU64::new(gen_) })
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }
    pub(crate) fn bump_generation(&self) {
        let g = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.db.set_setting("library_generation", Some(&g.to_string()));
    }

    pub fn tracks_info(&self, ids: &[TrackId]) -> Vec<TrackInfo> {
        if ids.is_empty() {
            return vec![];
        }
        let r = self.db.read(|c| {
            let mut st = c.prepare_cached(&format!("SELECT {TRACK_COLS} {TRACK_FROM} WHERE t.id IN rarray(?1)"))?;
            let rows = st.query_map([id_array(ids)], track_from_row)?;
            rows.collect::<DbResult<Vec<_>>>()
        });
        let mut found = match r {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("track lookup: {e}");
                return vec![];
            }
        };
        // keep the caller's order
        let pos: std::collections::HashMap<u32, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        found.sort_by_key(|t| pos.get(&t.id).copied().unwrap_or(usize::MAX));
        found
    }

    pub fn track(&self, id: TrackId) -> Option<TrackInfo> {
        self.tracks_info(&[id]).pop()
    }

    pub fn track_path(&self, id: TrackId) -> Option<PathBuf> {
        self.db
            .read(|c| {
                c.query_row("SELECT d.path, t.file FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE t.id = ?1", [id], |r| {
                    Ok(Path::new(&r.get::<_, String>(0)?).join(r.get::<_, String>(1)?))
                })
                .optional()
            })
            .ok()
            .flatten()
    }

    pub fn album(&self, id: AlbumId) -> Option<AlbumInfo> {
        self.db
            .read(|c| c.query_row(&format!("SELECT {ALBUM_COLS} {ALBUM_FROM} WHERE al.id = ?1"), [id], album_from_row).optional())
            .ok()
            .flatten()
    }

    pub fn album_track_ids(&self, id: AlbumId) -> Vec<TrackId> {
        self.db
            .read(|c| {
                let mut st = c.prepare_cached("SELECT t.id FROM tracks t JOIN albums al ON al.id=t.album_id WHERE t.album_id = ?1
                    ORDER BY t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END, t.file, t.id")?;
                st.query_map([id], |r| r.get(0))?.collect()
            })
            .unwrap_or_default()
    }

    pub fn find_track_by_path(&self, path: &Path) -> Option<TrackId> {
        let dir = path.parent()?.to_str()?.to_string();
        let file = path.file_name()?.to_str()?.to_string();
        self.db
            .read(|c| {
                c.query_row(
                    "SELECT t.id FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE d.path = ?1 AND t.file = ?2",
                    params![dir, file],
                    |r| r.get(0),
                )
                .optional()
            })
            .ok()
            .flatten()
    }

    pub fn find_dir(&self, path: &Path) -> Option<DirId> {
        let p = path.to_str()?.trim_end_matches('/').to_string();
        self.db.read(|c| c.query_row("SELECT id FROM dirs WHERE path = ?1", [p], |r| r.get(0)).optional()).ok().flatten()
    }

    pub fn dir(&self, id: DirId) -> Option<DirInfo> {
        self.db
            .read(|c| {
                c.query_row("SELECT id, name, path, kind FROM dirs WHERE id = ?1", [id], |r| {
                    Ok(DirInfo { id: r.get(0)?, name: r.get(1)?, path: PathBuf::from(r.get::<_, String>(2)?) })
                })
                .optional()
            })
            .ok()
            .flatten()
    }

    pub fn roots(&self, kind: Kind) -> Vec<DirInfo> {
        self.db
            .read(|c| {
                let mut st = c.prepare_cached("SELECT id, name, path, kind FROM dirs WHERE parent IS NULL AND kind = ?1 ORDER BY path")?;
                st.query_map([kind as i64], |r| {
                    Ok(DirInfo { id: r.get(0)?, name: r.get(1)?, path: PathBuf::from(r.get::<_, String>(2)?) })
                })?
                .collect()
            })
            .unwrap_or_default()
    }

    pub fn dir_children(&self, id: DirId) -> Vec<DirInfo> {
        self.db
            .read(|c| {
                let mut st = c.prepare_cached("SELECT id, name, path, kind FROM dirs WHERE parent = ?1 ORDER BY name COLLATE NOCASE")?;
                st.query_map([id], |r| {
                    Ok(DirInfo { id: r.get(0)?, name: r.get(1)?, path: PathBuf::from(r.get::<_, String>(2)?) })
                })?
                .collect()
            })
            .unwrap_or_default()
    }

    /// Tracks directly in a folder, by file name.
    pub fn dir_track_ids(&self, id: DirId) -> Vec<TrackId> {
        self.db
            .read(|c| {
                let mut st = c.prepare_cached("SELECT id FROM tracks WHERE dir_id = ?1 ORDER BY file")?;
                st.query_map([id], |r| r.get(0))?.collect()
            })
            .unwrap_or_default()
    }

    /// Tracks in a folder and all its subfolders.
    pub fn dir_track_ids_recursive(&self, id: DirId) -> Vec<TrackId> {
        let Some(d) = self.dir(id) else { return vec![] };
        let p = d.path.to_string_lossy().to_string();
        self.db
            .read(|c| {
                let mut st = c.prepare_cached(
                    "SELECT t.id FROM tracks t JOIN dirs d ON d.id = t.dir_id \
                     WHERE d.path = ?1 OR substr(d.path, 1, length(?1) + 1) = ?1 || '/' ORDER BY d.path, t.disc, t.track_no, t.file",
                )?;
                st.query_map([p], |r| r.get(0))?.collect()
            })
            .unwrap_or_default()
    }

    pub fn counts(&self, kind: Kind) -> Counts {
        self.db
            .read(|c| {
                let k = kind as i64;
                let n = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> DbResult<u64> { c.query_row(sql, p, |r| r.get::<_, i64>(0)).map(|v| v as u64) };
                let tracks = n("SELECT COUNT(*) FROM tracks WHERE kind = ?1", &[&k])?;
                let duration = n("SELECT COALESCE(SUM(duration_ms), 0) / 1000 FROM tracks WHERE kind = ?1", &[&k])?;
                let albums = n("SELECT COUNT(*) FROM albums WHERE kind = ?1 AND tracks > 0", &[&k])?;
                let role = if kind.is_music() { roles::MUSIC } else { roles::AUTHOR };
                let artists = n("SELECT COUNT(*) FROM artists WHERE roles & ?1", &[&role])?;
                let genres = n("SELECT COUNT(*) FROM genres WHERE used", &[])?;
                let books = n("SELECT COUNT(*) FROM albums WHERE kind = 1 AND tracks > 0", &[])?;
                Ok(Counts { tracks, albums, artists, genres, duration_s: duration, books })
            })
            .unwrap_or_default()
    }

    pub fn last_scan(&self) -> i64 {
        self.db.get_setting("last_scan").and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    // ---------------------------------------------------------- play stats

    pub fn record_play(&self, path: &Path) {
        let p = path.to_string_lossy().to_string();
        let now = chrono::Utc::now().timestamp();
        let r = self.db.write(|c| {
            c.execute(
                "INSERT INTO stats(path, plays, last_played) VALUES(?1, 1, ?2) \
                 ON CONFLICT(path) DO UPDATE SET plays = plays + 1, last_played = ?2",
                params![p, now],
            )
        });
        if let Err(e) = r {
            tracing::error!("recording play: {e}");
        }
    }

    pub fn set_rating(&self, path: &Path, rating: u8) {
        let p = path.to_string_lossy().to_string();
        let _ = self.db.write(|c| {
            c.execute(
                "INSERT INTO stats(path, rating) VALUES(?1, ?2) ON CONFLICT(path) DO UPDATE SET rating = ?2",
                params![p, rating.min(100)],
            )
        });
    }

    /// (plays, rating) for a track path.
    pub fn stats_for(&self, path: &Path) -> Option<(u32, u8)> {
        let p = path.to_string_lossy().to_string();
        self.db
            .read(|c| c.query_row("SELECT plays, rating FROM stats WHERE path = ?1", [p], |r| Ok((r.get(0)?, r.get(1)?))).optional())
            .ok()
            .flatten()
    }

    /// Music albums like what's been played recently: other albums by the
    /// same artists first, then albums sharing their genres.
    pub fn similar_to_recent(&self, view: Option<&query::View>, recent: Vec<AlbumId>, shuffle: Option<u32>, start: usize, count: usize) -> SimilarAlbums {
        self.db
            .read(|c| {
                let recent = if recent.is_empty() {
                    let mut st = c.prepare(&format!(
                        "SELECT DISTINCT t.album_id FROM stats s {STATS_TRACK} \
                         WHERE s.last_played > 0 AND t.kind = 0 AND t.album_id IS NOT NULL ORDER BY s.last_played DESC LIMIT 5",
                    ))?;
                    st.query_map([], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?
                } else {
                    recent
                };
                if recent.is_empty() {
                    return Ok(SimilarAlbums::default());
                }
                let profile = view.map(|v| &v.profile);
                let title = c.query_row(
                    "SELECT title FROM albums WHERE id = ?1 AND (?2 IS NULL OR id IN (SELECT id FROM allowed WHERE kind = 'a' AND profile = ?2))",
                    params![recent[0], profile],
                    |r| r.get(0),
                ).optional()?;
                let list = recent.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
                let order = shuffle.map(query::album_shuffle_order).unwrap_or_else(|| "random()".into());
                // Start from the recent artists and genres and find their
                // albums through the indexes, rather than scoring every album.
                let sql = format!(
                    "WITH ra AS (SELECT DISTINCT ta.artist_id FROM tracks t JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0 \
                                 WHERE t.album_id IN ({list}) AND ta.artist_id <> (SELECT id FROM artists WHERE fold = 'various artists')),
                          rg AS (SELECT DISTINCT tg.genre_id FROM tracks t JOIN track_genres tg ON tg.track_id = t.id WHERE t.album_id IN ({list})),
                          sc AS (SELECT t.album_id AS id, 2 AS s FROM track_artists ta JOIN tracks t ON t.id = ta.track_id
                                   WHERE ta.role = 0 AND ta.artist_id IN (SELECT artist_id FROM ra)
                                 UNION SELECT t.album_id, 1 FROM track_genres tg JOIN tracks t ON t.id = tg.track_id
                                   WHERE tg.genre_id IN (SELECT genre_id FROM rg))
                     SELECT al.id, sum(sc.s) AS score FROM sc JOIN albums al ON al.id = sc.id
                     WHERE al.kind = 0 AND al.tracks > 0 AND al.id NOT IN ({list})
                         AND (?1 IS NULL OR al.id IN (SELECT id FROM allowed WHERE kind = 'a' AND profile = ?1))
                     GROUP BY al.id ORDER BY score DESC, {order} LIMIT ?2 OFFSET ?3"
                );
                let mut st = c.prepare(&sql)?;
                let count = i64::try_from(count).unwrap_or(i64::MAX);
                let start = i64::try_from(start).unwrap_or(i64::MAX);
                let albums = st.query_map(params![profile, count, start], |r| r.get(0))?.collect::<Result<_, _>>()?;
                Ok(SimilarAlbums { title, recent, albums })
            })
            .unwrap_or_default()
    }

    /// Christmas music: songs with a Christmas or holiday genre, on an album
    /// called Christmas or Xmas, or with an unmistakable Christmas title.
    /// Returns (track, album, title, plays, on a compilation), album order.
    pub fn christmas_tracks(&self, clean: bool) -> Vec<(TrackId, Option<AlbumId>, String, u32, bool)> {
        const TITLE_WORDS: &[&str] = &[
            "christmas", "xmas", "santa claus", "santa baby", "santa''s", "dear santa", "sleigh ride", "sleigh bell", "jingle bell", "mistletoe", "reindeer", "rudolph", "silent night",
            "holy night", "drummer boy", "deck the hall", "frosty the", "winter wonderland", "let it snow", "yuletide", "feliz navidad",
            "away in a manger", "hark the herald", "come all ye faithful", "wenceslas", "first noel", "nativity", "the holly and the ivy",
            "we three kings", "o little town", "once in royal", "in the bleak midwinter", "little donkey", "stop the cavalry", "do they know it",
        ];
        let words = TITLE_WORDS.iter().map(|w| format!("lower(t.title) LIKE '%{w}%'")).collect::<Vec<_>>().join(" OR ");
        let sql = format!(
            "SELECT t.id, t.album_id, t.title, COALESCE(s.plays, 0), COALESCE(al.compilation, 0)
             FROM tracks t JOIN dirs d ON d.id = t.dir_id LEFT JOIN albums al ON al.id = t.album_id
             LEFT JOIN stats s ON s.path = d.path || '/' || t.file
             WHERE t.kind IN (0, 2) AND (t.flags & ?1) = 0 AND (
               EXISTS(SELECT 1 FROM track_genres tg JOIN genres g ON g.id = tg.genre_id WHERE tg.track_id = t.id
                      AND (lower(g.name) LIKE '%christmas%' OR lower(g.name) LIKE '%holiday%' OR lower(g.name) LIKE '%xmas%'))
               OR lower(al.title) LIKE '%christmas%' OR lower(al.title) LIKE '%xmas%' OR {words})
             ORDER BY al.sort, t.album_id, t.disc, t.track_no"
        );
        self.db
            .read(|c| {
                let mut st = c.prepare(&sql)?;
                st.query_map([if clean { flags::EXPLICIT } else { 0 }], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0)))?.collect()
            })
            .unwrap_or_else(|e| {
                tracing::error!("christmas: {e}");
                vec![]
            })
    }

    /// Music like `track`, shuffled, as (track, album): by the same
    /// artist, sharing a genre, from the same few years (and a shared genre
    /// if it has one), or by any of `artists` (e.g. similar artists).
    pub fn more_like(&self, track: TrackId, how: &str, artists: &[ArtistId], clean: bool) -> Vec<(TrackId, Option<AlbumId>)> {
        let shared_genre = "EXISTS(SELECT 1 FROM track_genres a JOIN track_genres b ON b.genre_id = a.genre_id WHERE a.track_id = t.id AND b.track_id = ?1)";
        let filter = match how {
            "artist" => "t.id IN (SELECT ta.track_id FROM track_artists ta WHERE ta.role = 0 AND ta.artist_id IN (SELECT artist_id FROM track_artists WHERE track_id = ?1 AND role = 0))".to_string(),
            "genre" => shared_genre.to_string(),
            "era" => format!(
                "t.year > 0 AND abs(t.year - (SELECT year FROM tracks WHERE id = ?1)) <= 3 \
                 AND ({shared_genre} OR NOT EXISTS(SELECT 1 FROM track_genres WHERE track_id = ?1))"
            ),
            "similar" if !artists.is_empty() => {
                let ids = artists.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(",");
                format!("t.id IN (SELECT track_id FROM track_artists WHERE role = 0 AND artist_id IN ({ids}))")
            }
            _ => return vec![],
        };
        // From the seed's own library: classical never leads into music.
        let sql = format!("SELECT t.id, t.album_id FROM tracks t WHERE t.kind = (SELECT kind FROM tracks WHERE id = ?1) AND t.id <> ?1
            AND (t.flags & ?2) = 0 AND {filter} ORDER BY random() LIMIT 400");
        self.db
            .read(|c| {
                let mut st = c.prepare(&sql)?;
                st.query_map([track, if clean { u32::from(flags::EXPLICIT) } else { 0 }], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
            })
            .unwrap_or_else(|e| {
                tracing::error!("more like: {e}");
                vec![]
            })
    }

    pub fn top_played(&self, n: usize) -> Vec<(TrackId, u32, i64)> {
        self.db
            .read(|c| {
                let mut st = c.prepare(&format!(
                    "SELECT t.id, s.plays, s.last_played FROM stats s {STATS_TRACK} WHERE s.plays > 0 ORDER BY s.plays DESC LIMIT ?1",
                ))?;
                st.query_map([n as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
            })
            .unwrap_or_default()
    }
}

/// Joins a `stats s` row to its track `t`: the folder by its exact path,
/// then the file in it, both through unique indexes. (Matching folders by
/// prefix compares every folder with every row.) CROSS JOIN keeps SQLite
/// from starting at the tracks.
pub(crate) const STATS_TRACK: &str = "CROSS JOIN dirs d ON d.path = rtrim(rtrim(s.path, replace(s.path, '/', '')), '/') \
    CROSS JOIN tracks t ON t.dir_id = d.id AND t.file = substr(s.path, length(d.path) + 2)";

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folding() {
        assert_eq!(fold("  Björk — Hyperballad!! "), "bjork hyperballad");
        assert_eq!(sort_key("The Beatles"), "beatles");
        assert_eq!(sort_key("The"), "the");
        assert_eq!(fold("AC/DC"), "ac dc");
        assert_eq!(joined("AC/DC"), "acdc");
        assert_eq!(joined("U.S. Girls"), "us girls");
        assert_eq!(joined("R. E. M."), "rem");
        assert_eq!(joined("Earth, Wind & Fire"), "earth wind and fire");
        assert_eq!(joined("..."), "");
        assert_eq!(fts_text("Hey, Jude"), "Hey, Jude");
        assert_eq!(fts_text("The Notorious B.I.G."), "The Notorious B.I.G. the notorious big");
        for typed in ["us girls", "u.s girls", "U.S. Girls", "u s girls"] {
            assert!(name_matches("U.S. Girls", typed) && name_matches("US Girls", typed), "{typed}");
        }
        assert!(!name_matches("U.S. Girls", "us boys") && !name_matches("U.S. Girls", "."));
    }
}
