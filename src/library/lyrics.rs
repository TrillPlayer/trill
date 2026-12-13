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
/// aren't repeated for a month).
pub struct Store {
    conn: parking_lot::Mutex<Connection>,
}

static STORE: OnceLock<Store> = OnceLock::new();

const STORE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lyrics(key TEXT PRIMARY KEY, text TEXT NOT NULL, timed INTEGER NOT NULL, source TEXT NOT NULL, fetched INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS lookups(key TEXT PRIMARY KEY, checked INTEGER NOT NULL);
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
    fn get(&self, key: &str) -> Option<Lyrics> {
        let text: String = self.conn.lock().query_row("SELECT text FROM lyrics WHERE key = ?1", [key], |r| r.get(0)).optional().ok()??;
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

fn store() -> Option<&'static Store> {
    STORE.get()
}

fn track_key(audio: &Path) -> String {
    format!("track:{}", audio.to_string_lossy())
}

/// Keep downloaded lyrics available after a Medic conversion changes the extension.
pub(crate) fn relink(old: &Path, new: &Path) {
    if let Some(store) = store()
        && let Err(e) = store.conn.lock().execute(
            "INSERT OR IGNORE INTO lyrics SELECT ?2, text, timed, source, fetched FROM lyrics WHERE key=?1",
            [track_key(old), track_key(new)],
        ) {
        tracing::warn!("could not copy lyrics to the converted track: {e}");
    }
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
        if let Some(id) = local
            && let Some(l) = self.lyrics(id, fetch).await
        {
            return Some(l);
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
}
