//! Timed lyrics in `.lrc` sidecars and untimed lyrics in `.txt` sidecars.
//! Existing untimed LRC files remain readable while LRCLIB looks for a timed copy.

use super::*;
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Line {
    pub ms: u32,
    pub text: String,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Lyrics {
    /// Time-synced lines (empty if only plain lyrics exist).
    pub synced: Vec<Line>,
    /// Plain text (always present when there are lyrics).
    pub plain: String,
}

/// Parse LRC text. Lines may carry several timestamps (`[00:12.30][01:02.00]text`).
pub fn parse(text: &str) -> Lyrics {
    let mut synced = Vec::new();
    let mut plain = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let tag = &stripped[..end];
            rest = stripped[end + 1..].trim_start();
            if let Some(ms) = parse_stamp(tag) {
                stamps.push(ms);
            } else {
                // metadata tag like [ar:Artist] -- skip the line's tag only
            }
        }
        let line = rest.trim().to_string();
        if stamps.is_empty() {
            if !raw.trim_start().starts_with('[') {
                plain.push(line);
            }
            continue;
        }
        for ms in stamps {
            synced.push(Line { ms, text: line.clone() });
        }
        plain.push(line);
    }
    synced.sort_by_key(|l| l.ms);
    // collapse runs of blank lines in the plain version
    let mut p = String::new();
    let mut blank = 0;
    for l in plain {
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        p.push_str(&l);
        p.push('\n');
    }
    Lyrics { synced, plain: p.trim().to_string() }
}

fn parse_stamp(tag: &str) -> Option<u32> {
    let (m, s) = tag.split_once(':')?;
    let m: u32 = m.trim().parse().ok()?;
    let s: f64 = s.trim().replace(',', ".").parse().ok()?;
    if !(0.0..60.0).contains(&s) {
        return None;
    }
    m.checked_mul(60_000)?.checked_add((s * 1000.0).round() as u32)
}

fn plain(text: &str) -> Option<Lyrics> {
    let text = text.trim();
    (!text.is_empty()).then(|| Lyrics { plain: text.to_string(), synced: Vec::new() })
}

/// Prefer timed sidecars, then plain text, then legacy untimed LRC.
pub fn read(audio: &Path) -> Option<Lyrics> {
    let lrc = std::fs::read_to_string(audio.with_extension("lrc")).ok();
    if let Some(lyrics) = lrc.as_deref().map(parse).filter(|l| !l.synced.is_empty() && !l.plain.is_empty()) {
        return Some(lyrics);
    }
    std::fs::read_to_string(audio.with_extension("txt")).ok().and_then(|s| plain(&s))
        .or_else(|| lrc.as_deref().and_then(plain))
}

/// The stored text of the lyrics `read_track` would give.
fn current_text(audio: &Path) -> Option<String> {
    let lrc = std::fs::read_to_string(audio.with_extension("lrc")).ok();
    if lrc.as_deref().map(parse).is_some_and(|l| !l.synced.is_empty() && !l.plain.is_empty()) {
        return lrc;
    }
    let words = |t: &String| !t.trim().is_empty();
    std::fs::read_to_string(audio.with_extension("txt")).ok().filter(words).or(lrc.filter(words))
        .or_else(|| store()?.text(&track_key(audio)))
}

#[derive(Clone)]
struct Download {
    lyrics: Lyrics,
    lrc: Option<String>,
    source: String,
}

impl Download {
    /// A data provider's answer: `{"lrc", "plain", "instrumental"}`.
    fn from_answer(source: String, answer: &serde_json::Value) -> Option<Self> {
        let synced = answer["lrc"].as_str();
        if let Some(raw) = synced {
            let lyrics = parse(raw);
            if !lyrics.synced.is_empty() && !lyrics.plain.is_empty() {
                return Some(Self { lyrics, lrc: Some(raw.to_string()), source });
            }
        }
        let lyrics = answer["plain"].as_str().and_then(plain)
            .or_else(|| synced.and_then(plain))
            .or_else(|| (answer["instrumental"].as_bool() == Some(true)).then(|| Lyrics {
                plain: "♪ Instrumental ♪".into(), synced: Vec::new(),
            }))?;
        Some(Self { lyrics, lrc: None, source })
    }

    /// The text as it is stored: LRC when timed, else the words.
    fn text(&self) -> &str {
        self.lrc.as_deref().unwrap_or(&self.lyrics.plain)
    }

    fn save(&self, audio: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let txt = audio.with_extension("txt");
        let write_new = |path: &Path, text: &str| {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
            writeln!(file, "{}", text.trim_end())
        };
        let Some(raw) = &self.lrc else {
            return write_new(&txt, &self.lyrics.plain);
        };
        let lrc = audio.with_extension("lrc");
        if let Ok(previous) = std::fs::read_to_string(&lrc) {
            if !parse(&previous).synced.is_empty() {
                return Ok(());
            }
            let backup = if txt.exists() { audio.with_extension("untimed.txt") } else { txt };
            if std::fs::read_to_string(&backup).ok().is_none_or(|text| text.trim_end() != previous.trim_end()) {
                write_new(&backup, &previous)?;
            }
            std::fs::write(lrc, format!("{}\n", raw.trim_end()))
        } else {
            write_new(&lrc, raw)
        }
    }
}

// ------------------------------------------------------------------ the lyrics database

/// Downloaded lyrics kept apart from the music database (`lyrics.db` in the
/// data folder): songs outside the library, library songs when lyrics are
/// set to be kept in the database, and lookups that found nothing (so they
/// aren't repeated for a month). It also remembers which songs' lyrics were
/// chosen by hand, and what each choice replaced.
pub struct Store {
    conn: parking_lot::Mutex<Connection>,
}

static STORE: OnceLock<Store> = OnceLock::new();

const STORE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lyrics(key TEXT PRIMARY KEY, text TEXT NOT NULL, timed INTEGER NOT NULL, source TEXT NOT NULL, fetched INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS lookups(key TEXT PRIMARY KEY, checked INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS chosen(key TEXT PRIMARY KEY, none INTEGER NOT NULL, at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS replaced(key TEXT NOT NULL, text TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(key, text));
";

/// Open `lyrics.db` (once, at startup), moving over the lookups the music
/// database used to keep.
pub fn open_store(path: &Path, music: &Db) -> Result<(), String> {
    let c = Connection::open(path).map_err(|e| e.to_string())?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=10000;").map_err(|e| e.to_string())?;
    c.execute_batch(STORE_SCHEMA).map_err(|e| e.to_string())?;
    let old: Vec<(String, i64)> = music.read(|m| {
        let exists = m.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'lyrics_lookups'")?.exists([])?;
        if !exists {
            return Ok(Vec::new());
        }
        let mut st = m.prepare("SELECT path, checked FROM lyrics_lookups")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }).map_err(|e: rusqlite::Error| e.to_string())?;
    if !old.is_empty() {
        let mut c = c;
        let tx = c.transaction().map_err(|e| e.to_string())?;
        for (key, checked) in &old {
            tx.execute("INSERT OR IGNORE INTO lookups(key, checked) VALUES(?1, ?2)", rusqlite::params![key, checked]).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        music.write(|m| m.execute_batch("DROP TABLE IF EXISTS lyrics_lookups")).map_err(|e| e.to_string())?;
        tracing::info!("moved {} lyrics lookups into {}", old.len(), path.display());
        let _ = STORE.set(Store { conn: parking_lot::Mutex::new(c) });
    } else {
        music.write(|m| m.execute_batch("DROP TABLE IF EXISTS lyrics_lookups")).map_err(|e| e.to_string())?;
        let _ = STORE.set(Store { conn: parking_lot::Mutex::new(c) });
    }
    Ok(())
}

impl Store {
    fn text(&self, key: &str) -> Option<String> {
        self.conn.lock().query_row("SELECT text FROM lyrics WHERE key = ?1", [key], |r| r.get(0)).optional().ok().flatten()
    }

    fn get(&self, key: &str) -> Option<Lyrics> {
        let text = self.text(key)?;
        let parsed = parse(&text);
        if !parsed.synced.is_empty() && !parsed.plain.is_empty() { Some(parsed) } else { plain(&text) }
    }

    fn has(&self, key: &str) -> bool {
        self.conn.lock().query_row("SELECT 1 FROM lyrics WHERE key = ?1", [key], |_| Ok(())).optional().ok().flatten().is_some()
    }

    fn put(&self, key: &str, d: &Download) {
        let now = chrono::Utc::now().timestamp();
        if let Err(error) = self.conn.lock().execute(
            "INSERT OR REPLACE INTO lyrics(key, text, timed, source, fetched) VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![key, d.text(), d.lrc.is_some(), d.source, now],
        ) {
            tracing::warn!("could not keep lyrics in the lyrics database: {error}");
        }
    }

    fn checked(&self, key: &str) -> bool {
        self.conn.lock().query_row("SELECT checked > strftime('%s','now') - 30 * 86400 FROM lookups WHERE key = ?1", [key], |r| r.get::<_, bool>(0))
            .optional().ok().flatten().unwrap_or(false)
    }

    fn mark_checked(&self, key: &str) {
        let now = chrono::Utc::now().timestamp();
        let _ = self.conn.lock().execute("INSERT OR REPLACE INTO lookups(key, checked) VALUES(?1, ?2)", rusqlite::params![key, now]);
    }
}

// ------------------------------------------------------------------ choosing by hand

impl Store {
    /// Whether this song's lyrics were chosen by hand: `Some(true)` when the
    /// choice was to have none.
    fn chosen(&self, key: &str) -> Option<bool> {
        self.conn.lock().query_row("SELECT none FROM chosen WHERE key = ?1", [key], |r| r.get(0)).optional().ok().flatten()
    }

    /// What earlier choices replaced, newest first.
    fn replaced(&self, key: &str) -> Vec<String> {
        let c = self.conn.lock();
        let rows = c.prepare("SELECT text FROM replaced WHERE key = ?1 ORDER BY at DESC, rowid DESC LIMIT 5")
            .and_then(|mut st| st.query_map([key], |r| r.get(0))?.collect());
        rows.unwrap_or_default()
    }

    /// Give a song these lyrics, or none, whatever it had before. They go
    /// where the song's lyrics already are: a sidecar is replaced by a
    /// sidecar, as sidecars always win over the database. What they replace
    /// is kept first, so it can be chosen again.
    fn replace(&self, audio: &Path, new: Option<&Download>, to_database: bool) -> Result<(), String> {
        let key = track_key(audio);
        let (lrc, txt) = (audio.with_extension("lrc"), audio.with_extension("txt"));
        let sidecar = |path: &Path| match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Couldn't read {}: {e}", path.display())),
        };
        let files = [sidecar(&lrc)?, sidecar(&txt)?];
        let has_sidecar = files.iter().any(Option::is_some);
        let now = chrono::Utc::now().timestamp();
        {
            let c = self.conn.lock();
            let kept: Option<String> = c.query_row("SELECT text FROM lyrics WHERE key = ?1", [&key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
            for old in files.iter().flatten().chain(&kept).map(|t| t.trim_end()).filter(|t| !t.is_empty() && new.is_none_or(|n| n.text().trim_end() != *t)) {
                c.execute("INSERT OR REPLACE INTO replaced(key, text, at) VALUES(?1, ?2, ?3)", rusqlite::params![key, old, now])
                    .map_err(|e| format!("Couldn't keep the old lyrics: {e}"))?;
            }
        }
        let mut in_file = None;
        if let Some(new) = new.filter(|_| has_sidecar || !to_database) {
            let to = if new.lrc.is_some() { &lrc } else { &txt };
            match write_whole(to, new.text()) {
                Ok(()) => in_file = Some(to),
                Err(e) if has_sidecar => return Err(format!("Couldn't write {}: {e}", to.display())),
                Err(e) => tracing::warn!("could not save lyrics next to {}: {e}; keeping them in the lyrics database", audio.display()),
            }
        }
        for old in [&lrc, &txt].into_iter().filter(|p| in_file != Some(*p)) {
            match std::fs::remove_file(old) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("Couldn't remove {}: {e}", old.display())),
                _ => {}
            }
        }
        match new.filter(|_| in_file.is_none()) {
            Some(new) => self.put(&key, new),
            None => { self.conn.lock().execute("DELETE FROM lyrics WHERE key = ?1", [&key]).map_err(|e| e.to_string())?; }
        }
        self.conn.lock().execute("INSERT OR REPLACE INTO chosen(key, none, at) VALUES(?1, ?2, ?3)", rusqlite::params![key, new.is_none(), now])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Write a sidecar in one step, so a reader never sees half of it.
fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(".new");
    let part = path.with_file_name(name);
    let done = std::fs::write(&part, format!("{}\n", text.trim_end())).and_then(|()| std::fs::rename(&part, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// Lyrics a person can choose for a song.
#[derive(Clone)]
struct Choice {
    /// Names this exact text, for picking it.
    id: String,
    download: Download,
    title: String,
    artist: String,
    album: String,
    duration_ms: Option<u64>,
    /// Replaced by an earlier choice.
    earlier: bool,
}

impl Choice {
    fn new(download: Download, about: &serde_json::Value) -> Self {
        let text = |key: &str| about[key].as_str().unwrap_or_default().to_string();
        Self { id: text_id(download.text()), title: text("title"), artist: text("artist"), album: text("album"),
            duration_ms: about["duration_ms"].as_u64(), download, earlier: false }
    }

    /// Lyrics the song has or had, from their stored text.
    fn stored(text: &str) -> Option<Self> {
        let parsed = parse(text);
        let timed = !parsed.synced.is_empty() && !parsed.plain.is_empty();
        let lyrics = if timed { parsed } else { plain(text)? };
        let lrc = timed.then(|| text.trim_end().to_string());
        Some(Self::new(Download { lyrics, lrc, source: String::new() }, &serde_json::Value::Null))
    }

    /// The same words sung at the same time: many records differ only in
    /// the album they were filed under.
    fn likeness(&self) -> (String, Option<u32>) {
        (self.download.lyrics.plain.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect(),
            self.download.lyrics.synced.iter().find(|l| !l.text.is_empty()).map(|l| l.ms / 1000))
    }

    fn json(&self, current: bool) -> serde_json::Value {
        serde_json::json!({"id": self.id, "source": self.download.source, "title": self.title, "artist": self.artist, "album": self.album,
            "duration_ms": self.duration_ms, "timed": self.download.lrc.is_some(), "explicit": super::explicit::text_explicit(&self.download.lyrics.plain),
            "text": self.download.lyrics.plain, "current": current, "earlier": self.earlier})
    }
}

fn text_id(text: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.trim_end().hash(&mut h);
    format!("{:016x}", h.finish())
}

/// The choices offered lately, so one can be picked by its id.
static OFFERED: parking_lot::Mutex<std::collections::VecDeque<(TrackId, Vec<Choice>)>> = parking_lot::Mutex::new(std::collections::VecDeque::new());
const OFFERS_KEPT: usize = 300;

/// The choices in the order they are shown, without repeats. The song's own
/// lyrics come first (named after the record they match), then what was
/// found, then lyrics replaced earlier.
fn arrange(current: Option<Choice>, found: Vec<Choice>, earlier: Vec<Choice>) -> Vec<Choice> {
    let mut out: Vec<Choice> = Vec::new();
    let has_current = current.is_some();
    out.extend(current);
    let mut alike: Vec<_> = out.iter().map(Choice::likeness).collect();
    for (i, c) in found.into_iter().enumerate() {
        let like = c.likeness();
        match alike.iter().position(|l| *l == like) {
            // The first record found names it; it keeps its own text.
            Some(0) if has_current && out[0].title.is_empty() => {
                let own = Choice { id: out[0].id.clone(), download: Download { source: c.download.source.clone(), ..out[0].download.clone() }, ..c };
                out[0] = own;
            }
            Some(_) => {}
            None if i < 40 => { alike.push(like); out.push(c); }
            None => {}
        }
    }
    out.truncate(15);
    for c in earlier {
        if !out.iter().any(|o| o.id == c.id) {
            out.push(Choice { earlier: true, ..c });
        }
    }
    out
}

fn store() -> Option<&'static Store> {
    STORE.get()
}

fn track_key(audio: &Path) -> String {
    format!("track:{}", audio.to_string_lossy())
}

/// A library song's lyrics: its sidecars first, then the lyrics database.
pub fn read_track(audio: &Path) -> Option<Lyrics> {
    read(audio).or_else(|| store()?.get(&track_key(audio)))
}

/// A library song's lyrics kept in the lyrics database (not its sidecars).
pub fn stored(audio: &Path) -> Option<Lyrics> {
    store()?.get(&track_key(audio))
}

/// Whether a library song has lyrics anywhere (sidecar or database).
pub fn has_lyrics(audio: &Path) -> bool {
    audio.with_extension("lrc").exists() || audio.with_extension("txt").exists()
        || store().is_some_and(|s| s.has(&track_key(audio)))
}

// ------------------------------------------------------------------ asking data providers

static TO_DATABASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep downloaded lyrics for library songs in the lyrics database rather
/// than as sidecars. Only affects new downloads.
pub fn set_storage_database(on: bool) {
    TO_DATABASE.store(on, std::sync::atomic::Ordering::Relaxed);
}

async fn ask(input: serde_json::Value) -> Option<Download> {
    let (source, answer) = crate::plugins::ask("lyrics", input).await?;
    Download::from_answer(source, &answer)
}

/// File name for lyrics of a song outside the library, as earlier versions cached them.
fn cache_name(artist: &str, title: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c }).collect::<String>().trim().trim_matches('.').to_string()
    };
    let mut n = format!("{} - {}", clean(artist), clean(title));
    n.truncate(n.char_indices().nth(180).map(|(i, _)| i).unwrap_or(n.len()));
    format!("{n}.lrc")
}

impl Library {
    /// Lyrics by artist and title (e.g. a song on the radio). Uses the
    /// library's copy if it has the song, then what's kept (the lyrics
    /// database, or a file earlier versions cached), then the data providers.
    pub async fn lyrics_for_song(&self, artist: &str, title: &str, cache_dir: &Path, fetch: bool) -> Option<Lyrics> {
        if artist.trim().is_empty() || title.trim().is_empty() {
            return None;
        }
        let local: Option<TrackId> = self
            .db
            .read(|c| {
                c.query_row(
                    "SELECT t.id FROM tracks t JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0 JOIN artists a ON a.id = ta.artist_id
                     WHERE t.kind = 0 AND t.title = ?1 COLLATE NOCASE AND a.name = ?2 COLLATE NOCASE ORDER BY t.lyrics DESC LIMIT 1",
                    [title, artist],
                    |r| r.get(0),
                )
                .optional()
            })
            .ok()
            .flatten();
        if let Some(id) = local {
            if let Some(l) = self.lyrics(id, fetch).await {
                return Some(l);
            }
            // Someone chose no lyrics for this song.
            if self.track(id).is_some_and(|t| store().and_then(|s| s.chosen(&track_key(&t.path))) == Some(true)) {
                return None;
            }
        }
        let song = format!("song:{}\u{1f}{}", artist.to_lowercase(), title.to_lowercase());
        let cached = store().and_then(|s| s.get(&song)).or_else(|| read(&cache_dir.join(cache_name(artist, title))));
        let key = format!("song:v2:{}\u{1f}{}", artist.to_lowercase(), title.to_lowercase());
        if !fetch || cached.as_ref().is_some_and(|l| !l.synced.is_empty()) || store().is_some_and(|s| s.checked(&key)) {
            return cached;
        }
        let _busy = crate::activity::begin("lookup", "Looking up lyrics", format!("{artist}, {title}"));
        let download = self.lyrics_result(&key, ask(serde_json::json!({"artist": artist, "title": title, "loose": true})).await);
        if let Some(download) = download.filter(|d| d.lrc.is_some() || cached.is_none()) {
            if let Some(s) = store() {
                s.put(&song, &download);
            }
            return Some(download.lyrics);
        }
        cached
    }

    /// Find lyrics for a track, upgrading plain lyrics when matching timed lyrics exist.
    /// Lyrics with explicit words on a song not yet flagged get it checked at once.
    pub async fn lyrics(&self, id: TrackId, fetch: bool) -> Option<Lyrics> {
        let found = self.find_lyrics(id, fetch).await;
        if let Some(l) = &found
            && super::explicit::text_explicit(&l.plain)
            && self.track(id).is_some_and(|t| t.kind == Kind::Music && !t.explicit())
        {
            // One file read and one small write, like the rest of this lookup.
            if self.refresh_explicit(&[id]).is_empty() {
                tracing::debug!("track {id}: lyrics use explicit words but it stays clean (tagged or marked clean)");
            }
        }
        found
    }

    async fn find_lyrics(&self, id: TrackId, fetch: bool) -> Option<Lyrics> {
        let t = self.track(id)?;
        let local = read_track(&t.path);
        if local.is_some() && !t.lyrics {
            let _ = self.db.write(|c| c.execute("UPDATE tracks SET lyrics = 1 WHERE id = ?1", [id]));
            self.refresh_explicit(&[id]);
        }
        // Lyrics chosen by hand stay, even when they aren't timed.
        if store().and_then(|s| s.chosen(&track_key(&t.path))).is_some_and(|none| none || local.is_some()) {
            return local;
        }
        let key = format!("track:v2:{}", t.path.to_string_lossy());
        if !fetch || t.kind != Kind::Music || local.as_ref().is_some_and(|l| !l.synced.is_empty()) || store().is_some_and(|s| s.checked(&key)) {
            return local;
        }
        let artist = t.artists.first().or(t.album_artist.as_ref()).map(|a| a.1.as_str()).unwrap_or("");
        if artist.is_empty() || t.title.is_empty() {
            return local;
        }
        let download = {
            let _busy = crate::activity::begin("lookup", "Looking up lyrics", format!("{artist}, {}", t.title));
            ask(serde_json::json!({"artist": artist, "title": t.title, "album": t.album, "duration_ms": t.duration_ms})).await
        };
        let download = self.lyrics_result(&key, download);
        if let Some(download) = download.filter(|d| d.lrc.is_some() || local.is_none()) {
            if Self::keep_lyrics(&t.path, &download) {
                if !t.lyrics {
                    let _ = self.db.write(|c| c.execute("UPDATE tracks SET lyrics = 1 WHERE id = ?1", [id]));
                }
                self.refresh_explicit(&[id]);
            }
            return Some(download.lyrics);
        }
        local
    }

    /// Every set of lyrics this song could have, to choose from: the ones it
    /// has, what the data providers find (for `query` instead of the song's
    /// own artist and title, if given) and the ones replaced earlier.
    pub async fn lyrics_options(&self, id: TrackId, query: Option<&str>) -> Result<serde_json::Value, String> {
        let t = self.track(id).filter(|t| t.kind == Kind::Music).ok_or("Unknown song")?;
        let artist = t.artists.first().or(t.album_artist.as_ref()).map(|a| a.1.clone()).unwrap_or_default();
        let query = query.map(str::trim).filter(|q| !q.is_empty());
        let started = chrono::Utc::now().timestamp();
        let answers = {
            let _busy = crate::activity::begin("lookup", "Looking up lyrics", format!("{artist}, {}", t.title));
            let input = serde_json::json!({"artist": artist, "title": t.title, "album": t.album, "duration_ms": t.duration_ms, "all": true, "query": query});
            let mut answers = crate::plugins::ask_all("lyrics", input.clone()).await;
            // A whole album can be too many questions at once for a service:
            // give it the rest it asks for, then ask again.
            for _ in 0..2 {
                match crate::plugins::resting(&["lyrics"]).filter(|rest| answers.is_empty() && rest.as_secs() <= 75) {
                    Some(rest) => tokio::time::sleep(rest + std::time::Duration::from_millis(200)).await,
                    None => break,
                }
                answers = crate::plugins::ask_all("lyrics", input.clone()).await;
            }
            answers
        };
        let mut found = Vec::new();
        for (source, answer) in &answers {
            // A provider that doesn't know `all` gives its one answer.
            for option in answer["options"].as_array().map_or(std::slice::from_ref(answer), Vec::as_slice) {
                found.extend(Download::from_answer(source.clone(), option).map(|d| Choice::new(d, option)));
            }
        }
        let key = track_key(&t.path);
        let current = current_text(&t.path).and_then(|text| Choice::stored(&text));
        let has_current = current.is_some();
        let earlier = store().map(|s| s.replaced(&key)).unwrap_or_default().iter().filter_map(|text| Choice::stored(text)).collect();
        // The likeliest: the providers' first, when it's about as long as the song.
        let best = found.first().filter(|c| query.is_none() && c.duration_ms.is_none_or(|ms| ms.abs_diff(t.duration_ms as u64) <= 3000)).map(Choice::likeness);
        let choices = arrange(current, found, earlier);
        let options: Vec<serde_json::Value> = choices.iter().enumerate().map(|(i, c)| {
            let mut o = c.json(has_current && i == 0);
            o["best"] = serde_json::json!(best.as_ref().is_some_and(|b| *b == c.likeness()));
            o
        }).collect();
        {
            let mut offered = OFFERED.lock();
            offered.push_back((id, choices));
            while offered.len() > OFFERS_KEPT {
                offered.pop_front();
            }
        }
        let problem = if crate::plugins::providers("lyrics").is_empty() {
            Some("Nothing looks up lyrics. An admin can turn on a lyrics provider in Settings.")
        } else if answers.is_empty() && crate::plugins::failed_since(&["lyrics"], started) {
            Some("The lyrics lookup didn't answer. Try again in a minute.")
        } else {
            None
        };
        Ok(serde_json::json!({"track_id": id, "title": t.title, "artist": artist, "album": t.album, "duration_ms": t.duration_ms,
            "chosen": store().and_then(|s| s.chosen(&key)).is_some(), "options": options, "problem": problem}))
    }

    /// Give a song the lyrics with this id from `lyrics_options`, or none.
    /// Automatic lookups leave them alone from then on.
    pub fn choose_lyrics(&self, id: TrackId, choice: Option<&str>) -> Result<(), String> {
        let t = self.track(id).filter(|t| t.kind == Kind::Music).ok_or("Unknown song")?;
        let picked = choice.map(|want| {
            OFFERED.lock().iter().rev().filter(|(track, _)| *track == id).flat_map(|(_, choices)| choices)
                .find(|c| c.id == want).map(|c| c.download.clone())
                .ok_or("Those lyrics aren't to hand any more. Look them up again.")
        }).transpose()?;
        let store = store().ok_or("The lyrics database isn't available")?;
        store.replace(&t.path, picked.as_ref(), TO_DATABASE.load(std::sync::atomic::Ordering::Relaxed))?;
        self.db.write(|c| c.execute("UPDATE tracks SET lyrics = ?2 WHERE id = ?1", rusqlite::params![id, picked.is_some()])).map_err(|e| e.to_string())?;
        self.refresh_explicit(&[id]);
        tracing::info!("lyrics for {} {}", t.path.display(), if picked.is_some() { "chosen by hand" } else { "turned off" });
        Ok(())
    }

    /// Remember a lookup that found nothing timed, so it isn't repeated for a month.
    fn lyrics_result(&self, key: &str, download: Option<Download>) -> Option<Download> {
        if download.as_ref().is_none_or(|d| d.lrc.is_none())
            && let Some(s) = store()
        {
            s.mark_checked(key);
        }
        download
    }

    /// Keep a library song's downloaded lyrics: as sidecars, or in the
    /// lyrics database (also where they go when the folder can't be written).
    fn keep_lyrics(path: &Path, download: &Download) -> bool {
        if !TO_DATABASE.load(std::sync::atomic::Ordering::Relaxed) {
            match download.save(path) {
                Ok(()) => return true,
                Err(error) => tracing::warn!("could not save lyrics next to {}: {error}; keeping them in the lyrics database", path.display()),
            }
        }
        match store() {
            Some(s) => {
                s.put(&track_key(path), download);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lrc() {
        let l = parse("[ar:Someone]\n[00:01.50]First line\n[00:03.00][00:10.25]Chorus\n\n[00:05.00]Second");
        assert_eq!(l.synced.len(), 4);
        assert_eq!(l.synced[0], Line { ms: 1500, text: "First line".into() });
        assert_eq!(l.synced[3].ms, 10250);
        assert!(l.plain.starts_with("First line\nChorus"));
        let p = parse("Just words\nNo stamps");
        assert!(p.synced.is_empty());
        assert_eq!(p.plain, "Just words\nNo stamps");
    }

    fn download(lrc: Option<&str>, words: &str) -> Download {
        Download::from_answer("Test".into(), &serde_json::json!({"lrc": lrc, "plain": words})).unwrap()
    }

    fn test_store() -> Store {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(STORE_SCHEMA).unwrap();
        Store { conn: parking_lot::Mutex::new(c) }
    }

    /// A chosen set replaces every copy, so no wrong words are left behind,
    /// and what it replaced can be chosen again.
    #[test]
    fn choosing_replaces_sidecars_and_keeps_the_old_words() {
        let dir = std::env::temp_dir().join(format!("trill-lyrics-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let song = dir.join("01 Song.flac");
        let (lrc, txt) = (song.with_extension("lrc"), song.with_extension("txt"));
        let s = test_store();
        std::fs::write(&lrc, "[00:01.00]Wrong\n").unwrap();
        std::fs::write(&txt, "Wrong too\n").unwrap();
        // Words without times, even with lyrics set to go in the database: a sidecar would win over it.
        s.replace(&song, Some(&download(None, "Right")), true).unwrap();
        assert!(!lrc.exists());
        assert_eq!(read(&song).unwrap().plain, "Right");
        assert_eq!(s.chosen(&track_key(&song)), Some(false));
        let old = s.replaced(&track_key(&song));
        assert!(old.contains(&"[00:01.00]Wrong".to_string()) && old.contains(&"Wrong too".to_string()));
        // None at all.
        s.replace(&song, None, false).unwrap();
        assert!(!lrc.exists() && !txt.exists());
        assert_eq!(s.chosen(&track_key(&song)), Some(true));
        // Without sidecars, the database is used when it's set.
        s.replace(&song, Some(&download(Some("[00:02.00]Timed"), "Timed")), true).unwrap();
        assert!(!lrc.exists() && !txt.exists());
        assert_eq!(s.get(&track_key(&song)).unwrap().synced[0].ms, 2000);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn choices_are_listed_once_with_the_current_one_first() {
        let named = |lrc: &str, album: &str| Choice::new(download(Some(lrc), "x"), &serde_json::json!({"title": "Song", "album": album}));
        let current = Choice::stored("[00:01.20]Hello, you\n").unwrap();
        let id = current.id.clone();
        let list = arrange(Some(current), vec![named("[00:05.00]Other words", "A"), named("[00:01.50]hello you", "B"), named("[00:01.90]Hello you!", "C")],
            vec![Choice::stored("[00:09.00]Before").unwrap()]);
        assert_eq!(list.iter().map(|c| (c.album.as_str(), c.earlier)).collect::<Vec<_>>(), [("B", false), ("A", false), ("", true)]);
        assert_eq!(list[0].id, id);
    }
}
