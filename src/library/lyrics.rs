//! Timed lyrics in `.lrc` sidecars and untimed lyrics in `.txt` sidecars.
//! Existing untimed LRC files remain readable while LRCLIB looks for a timed copy.

use super::*;
use serde::Serialize;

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
}

impl Download {
    fn from_record(record: &serde_json::Value) -> Option<Self> {
        let synced = record["syncedLyrics"].as_str();
        if let Some(raw) = synced {
            let lyrics = parse(raw);
            if !lyrics.synced.is_empty() && !lyrics.plain.is_empty() {
                return Some(Self { lyrics, lrc: Some(raw.to_string()) });
            }
        }
        let lyrics = record["plainLyrics"].as_str().and_then(plain)
            .or_else(|| synced.and_then(plain))
            .or_else(|| (record["instrumental"].as_bool() == Some(true)).then(|| Lyrics {
                plain: "♪ Instrumental ♪".into(), synced: Vec::new(),
            }))?;
        Some(Self { lyrics, lrc: None })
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

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())
}

async fn fetch_lrclib(t: &TrackInfo) -> Result<Option<Download>, String> {
    let artist = t.artists.first().or(t.album_artist.as_ref()).map(|a| a.1.as_str()).unwrap_or("");
    if artist.is_empty() || t.title.is_empty() {
        return Ok(None);
    }
    let _busy = crate::activity::begin("lookup", "Looking up lyrics", format!("{artist}, {}", t.title));
    let client = client()?;
    let duration = (f64::from(t.duration_ms) / 1000.0).round().to_string();
    let mut q = vec![("artist_name", artist), ("track_name", t.title.as_str())];
    if !t.album.is_empty() {
        q.push(("album_name", &t.album));
    }
    if t.duration_ms > 0 {
        q.push(("duration", &duration));
    }
    let resp = client.get("https://lrclib.net/api/get").query(&q).send().await.map_err(|e| e.to_string())?;
    let record = if resp.status() == reqwest::StatusCode::NOT_FOUND {
        None
    } else {
        Download::from_record(&read_record(resp).await?)
    };
    if record.as_ref().is_some_and(|r| r.lrc.is_some()) {
        return Ok(record);
    }
    let alternate = match search_lrclib_once(&client, artist, &t.title, Some(t)).await {
        Ok(alternate) => alternate,
        Err(error) if record.is_none() => return Err(error),
        Err(error) => {
            tracing::debug!("could not check for synced lyrics: {error}");
            None
        }
    };
    Ok(alternate.filter(|r| r.lrc.is_some()).or(record))
}

/// Look up a radio song by artist and title.
async fn search_lrclib(artist: &str, title: &str) -> Result<Option<Download>, String> {
    let _busy = crate::activity::begin("lookup", "Looking up lyrics", format!("{artist}, {title}"));
    let client = client()?;
    let direct = search_lrclib_once(&client, artist, title, None).await?;
    if direct.as_ref().is_some_and(|r| r.lrc.is_some()) {
        return Ok(direct);
    }
    let (a2, t2) = (main_artist(artist), strip_credits(title));
    if a2 != artist || t2 != title {
        let alternate = search_lrclib_once(&client, &a2, &t2, None).await?;
        return Ok(alternate.filter(|r| r.lrc.is_some() || direct.is_none()).or(direct));
    }
    Ok(direct)
}

/// "Traktor (feat. L Marshall)" -> "Traktor"
fn strip_credits(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    let mut cut = title.len();
    for pat in [" (feat", " [feat", " (ft.", " [ft.", " feat.", " ft.", " (with "] {
        if let Some(i) = lower.find(pat) {
            cut = cut.min(i);
        }
    }
    title[..cut].trim().to_string()
}

/// "Calvin Harris & Dua Lipa" -> "Calvin Harris"
fn main_artist(artist: &str) -> String {
    let lower = artist.to_ascii_lowercase();
    let mut cut = artist.len();
    for pat in [" & ", " x ", " feat", " ft.", ", ", " and "] {
        if let Some(i) = lower.find(pat) {
            cut = cut.min(i);
        }
    }
    artist[..cut].trim().to_string()
}

async fn read_record(resp: reqwest::Response) -> Result<serde_json::Value, String> {
    if !resp.status().is_success() {
        return Err(format!("lrclib returned {}", resp.status()));
    }
    serde_json::from_slice(&resp.bytes().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

async fn search_lrclib_once(
    client: &reqwest::Client, artist: &str, title: &str, track: Option<&TrackInfo>,
) -> Result<Option<Download>, String> {
    let response = client.get("https://lrclib.net/api/search")
        .query(&[("artist_name", artist), ("track_name", title)])
        .send().await.map_err(|e| e.to_string())?;
    let records = read_record(response).await?;
    let fold_name = |text: &str| text.trim().to_lowercase();
    let (artist, title) = (fold_name(artist), fold_name(title));
    let mut hits = records.as_array().into_iter().flatten().filter_map(|record| {
        let name = record["trackName"].as_str()?;
        let by = record["artistName"].as_str()?;
        if fold_name(name) != title || fold_name(by) != artist {
            return None;
        }
        let mut difference = 0;
        let mut other_album = false;
        if let Some(t) = track {
            if t.duration_ms == 0 {
                return None;
            }
            difference = (1000.0 * record["duration"].as_f64()? - f64::from(t.duration_ms)).abs().round() as u32;
            if difference > 2500 {
                return None;
            }
            other_album = record["albumName"].as_str().is_none_or(|album| fold_name(album) != fold_name(&t.album));
        }
        let download = Download::from_record(record)?;
        Some(((download.lrc.is_none(), other_album, difference), download))
    }).collect::<Vec<_>>();
    hits.sort_by_key(|(score, _)| *score);
    Ok(hits.into_iter().next().map(|(_, download)| download))
}

/// File name for cached lyrics of a song outside the library.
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
    /// library's copy if it has the song, then the lyrics cache, then lrclib
    /// (saving into the cache).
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
        let path = cache_dir.join(cache_name(artist, title));
        let cached = read(&path);
        let key = format!("song:v2:{}\u{1f}{}", artist.to_lowercase(), title.to_lowercase());
        if !fetch || cached.as_ref().is_some_and(|l| !l.synced.is_empty()) || self.lyrics_checked(&key) {
            return cached;
        }
        let download = self.lyrics_result(&key, search_lrclib(artist, title).await);
        if let Some(download) = download.filter(|d| d.lrc.is_some() || cached.is_none()) {
            let _ = std::fs::create_dir_all(cache_dir);
            Self::save_lyrics(&path, &download);
            return Some(download.lyrics);
        }
        cached
    }

    /// Find lyrics for a track, upgrading plain lyrics when matching timed lyrics exist.
    pub async fn lyrics(&self, id: TrackId, fetch: bool) -> Option<Lyrics> {
        let t = self.track(id)?;
        let local = read(&t.path);
        if local.is_some() && !t.lyrics {
            let _ = self.db.write(|c| c.execute("UPDATE tracks SET lyrics = 1 WHERE id = ?1", [id]));
            self.refresh_explicit(&[id]);
        }
        let key = format!("track:v2:{}", t.path.to_string_lossy());
        if !fetch || t.kind != Kind::Music || local.as_ref().is_some_and(|l| !l.synced.is_empty()) || self.lyrics_checked(&key) {
            return local;
        }
        let download = self.lyrics_result(&key, fetch_lrclib(&t).await);
        if let Some(download) = download.filter(|d| d.lrc.is_some() || local.is_none()) {
            if Self::save_lyrics(&t.path, &download) {
                if !t.lyrics {
                    let _ = self.db.write(|c| c.execute("UPDATE tracks SET lyrics = 1 WHERE id = ?1", [id]));
                }
                self.refresh_explicit(&[id]);
            }
            return Some(download.lyrics);
        }
        local
    }

    fn lyrics_checked(&self, key: &str) -> bool {
        self.db.read(|c| {
            c.query_row("SELECT checked > strftime('%s','now') - 30 * 86400 FROM lyrics_lookups WHERE path = ?1",
                [key], |r| r.get::<_, bool>(0)).optional()
        }).ok().flatten().unwrap_or(false)
    }

    fn lyrics_result(&self, key: &str, result: Result<Option<Download>, String>) -> Option<Download> {
        match result {
            Ok(download) => {
                if download.as_ref().is_none_or(|d| d.lrc.is_none()) {
                    let now = chrono::Utc::now().timestamp();
                    let _ = self.db.write(|c| c.execute("INSERT OR REPLACE INTO lyrics_lookups(path, checked) VALUES(?1, ?2)", rusqlite::params![key, now]));
                }
                download
            }
            Err(error) => {
                tracing::debug!("lrclib lookup failed: {error}");
                None
            }
        }
    }

    fn save_lyrics(path: &Path, download: &Download) -> bool {
        match download.save(path) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("could not save lyrics for {}: {error}", path.display());
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credits() {
        assert_eq!(strip_credits("Traktor (feat. L Marshall)"), "Traktor");
        assert_eq!(strip_credits("Sleigh Ride"), "Sleigh Ride");
        assert_eq!(main_artist("Calvin Harris & Dua Lipa"), "Calvin Harris");
        assert_eq!(main_artist("Wretch 32"), "Wretch 32");
    }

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
