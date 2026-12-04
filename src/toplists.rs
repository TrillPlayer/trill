//! An artist's most-played songs, worldwide, matched to the library.
//!
//! Sources: Last.fm (`artist.getTopTracks`, real play counts) when an API key
//! is configured (`[toplists] lastfm_api_key`), else Deezer's public
//! `artist/<id>/top` list (no key needed).
//!
//! Lists are cached in the database. Artists with a recent release (in the
//! library) refresh weekly, others monthly. A stale list is shown at once
//! and refreshed in the background.
//!
//! Each song is matched to the library by its title, ignoring edition notes
//! ("Remastered", "Live", "feat. …"). Songs not in the library are kept, so
//! they can be shown as missing.

use crate::library::{fold, Library, TrackId};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS artist_top(artist_fold TEXT PRIMARY KEY, source TEXT NOT NULL, fetched INTEGER NOT NULL,
  refresh_after INTEGER NOT NULL, tracks TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS artist_info(artist_fold TEXT PRIMARY KEY, fetched INTEGER NOT NULL, refresh_after INTEGER NOT NULL, info TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS book_extra(album_key TEXT PRIMARY KEY, synopsis TEXT, source TEXT, fetched INTEGER NOT NULL);
"#;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TopTrack {
    pub rank: usize,
    pub title: String,
    /// Play count (Last.fm) or popularity rank score (Deezer), for display.
    pub plays: Option<u64>,
    pub album: Option<String>,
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
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .timeout(Duration::from_secs(15))
        .build()
        .expect("http client")
}

async fn json(url: reqwest::RequestBuilder) -> Option<serde_json::Value> {
    let r = url.send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    serde_json::from_slice(&r.bytes().await.ok()?).ok()
}

async fn from_lastfm(key: &str, artist: &str) -> Option<Vec<TopTrack>> {
    let v = json(client().get("https://ws.audioscrobbler.com/2.0/").query(&[
        ("method", "artist.gettoptracks"),
        ("artist", artist),
        ("api_key", key),
        ("format", "json"),
        ("autocorrect", "1"),
        ("limit", "40"),
    ]))
    .await?;
    let list = v["toptracks"]["track"].as_array()?;
    Some(
        list.iter()
            .enumerate()
            .filter_map(|(i, t)| {
                Some(TopTrack {
                    rank: i + 1,
                    title: t["name"].as_str()?.to_string(),
                    plays: t["playcount"].as_str().and_then(|p| p.parse().ok()),
                    album: None,
                })
            })
            .collect(),
    )
}

/// Deezer's id for an artist: an exact name match, else the most popular result.
async fn deezer_artist(artist: &str) -> Option<i64> {
    let found = json(client().get("https://api.deezer.com/search/artist").query(&[("q", artist), ("limit", "5")])).await?;
    let want = fold(artist);
    let hits = found["data"].as_array()?;
    hits.iter().find(|a| a["name"].as_str().map(fold).as_deref() == Some(want.as_str())).or(hits.first())?["id"].as_i64()
}

async fn from_deezer(artist: &str) -> Option<Vec<TopTrack>> {
    let id = deezer_artist(artist).await?;
    let top = json(client().get(format!("https://api.deezer.com/artist/{id}/top")).query(&[("limit", "40")])).await?;
    Some(
        top["data"]
            .as_array()?
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                Some(TopTrack {
                    rank: i + 1,
                    title: t["title"].as_str()?.to_string(),
                    plays: t["rank"].as_u64(),
                    album: t["album"]["title"].as_str().map(|s| s.to_string()),
                })
            })
            .collect(),
    )
}

/// "Song (feat. X) - 2011 Remaster [Live]" -> "song"
pub fn norm_title(t: &str) -> String {
    let mut s = t.to_lowercase();
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let (Some(a), Some(b)) = (s.find(open), s.find(close)) {
            if b <= a {
                break;
            }
            s.replace_range(a..=b, " ");
        }
    }
    if let Some(i) = s.find(" - ") {
        s.truncate(i);
    }
    let s = s.replace('&', " and ");
    deunicode::deunicode(&s).chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cached list, and whether it's due a refresh.
fn cached(lib: &Library, artist: &str) -> Option<(String, Vec<TopTrack>, bool)> {
    let now = chrono::Utc::now().timestamp();
    lib.db
        .read(|c| {
            c.query_row("SELECT source, tracks, refresh_after FROM artist_top WHERE artist_fold = ?1", [fold(artist)], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()
        })
        .ok()
        .flatten()
        .and_then(|(src, json, after)| Some((src, serde_json::from_str(&json).ok()?, now >= after)))
}

/// Fetch from the configured source and cache. `recent`: the artist has a
/// release in the last two years (refresh weekly rather than monthly).
async fn refresh(lib: &Library, lastfm_key: Option<&str>, artist: &str, recent: bool) -> Option<(String, Vec<TopTrack>)> {
    let _busy = crate::activity::begin("lookup", "Fetching top tracks", artist);
    let mut got = None;
    if let Some(k) = lastfm_key.filter(|k| !k.trim().is_empty())
        && let Some(t) = from_lastfm(k.trim(), artist).await.filter(|t| !t.is_empty())
    {
        got = Some(("Last.fm".to_string(), t));
    }
    if got.is_none()
        && let Some(t) = from_deezer(artist).await
    {
        got = Some(("Deezer".to_string(), t));
    }
    let (source, tracks) = got?;
    let now = chrono::Utc::now().timestamp();
    let days = if tracks.is_empty() { 30 } else if recent { 7 } else { 30 };
    let _ = lib.db.write(|c| {
        c.execute(
            "INSERT OR REPLACE INTO artist_top(artist_fold, source, fetched, refresh_after, tracks) VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![fold(artist), source, now, now + days * 86400, serde_json::to_string(&tracks).unwrap_or_default()],
        )
    });
    Some((source, tracks))
}

/// The artist's top tracks: cached if fresh; stale ones are returned and
/// refreshed in the background; fetched now if never seen.
pub async fn top_tracks(lib: std::sync::Arc<Library>, lastfm_key: Option<String>, artist_id: u32) -> Option<(String, Vec<Item>)> {
    let name: String = lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?1", [artist_id], |r| r.get(0)).optional()).ok().flatten()?;
    let this_year = chrono::Utc::now().format("%Y").to_string().parse::<i64>().unwrap_or(2026);
    let newest: i64 = lib
        .db
        .read(|c| c.query_row("SELECT COALESCE(MAX(year), 0) FROM albums WHERE artist_id = ?1", [artist_id], |r| r.get(0)))
        .unwrap_or(0);
    let recent = newest >= this_year - 2;
    let (source, list) = match cached(&lib, &name) {
        Some((src, list, stale)) => {
            if stale {
                let (l2, k2, n2) = (lib.clone(), lastfm_key.clone(), name.clone());
                tokio::spawn(async move {
                    refresh(&l2, k2.as_deref(), &n2, recent).await;
                });
            }
            (src, list)
        }
        None => refresh(&lib, lastfm_key.as_deref(), &name, recent).await?,
    };
    let matched = tokio::task::spawn_blocking(move || match_library(&lib, artist_id, list)).await.ok()?;
    Some((source, matched))
}

/// Pair each top track with the library's best copy by this artist.
fn match_library(lib: &Library, artist_id: u32, list: Vec<TopTrack>) -> Vec<Item> {
    // Every track by the artist (as performer, or on their albums).
    let mine: Vec<(TrackId, String, u32, String, bool, u32, f64)> = lib
        .db
        .read(|c| {
            let mut st = c.prepare(
                "SELECT t.id, t.title, al.id, al.title, al.compilation OR lower(al.title) LIKE '%live%', al.year, t.duration_ms / 1000.0
                 FROM tracks t JOIN albums al ON al.id = t.album_id
                 WHERE t.kind = 0 AND (al.artist_id = ?1 OR EXISTS(SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id AND ta.artist_id = ?1 AND ta.role = 0))",
            )?;
            st.query_map([artist_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, i64>(5)? as u32, r.get(6)?)))?.collect()
        })
        .unwrap_or_default();
    let mut used = std::collections::HashSet::new();
    list.into_iter()
        .filter(|t| used.insert(norm_title(&t.title)))
        .map(|t| {
            let want = norm_title(&t.title);
            // Prefer a studio album over compilations and live records, then
            // the earliest release (the original).
            let best = mine
                .iter()
                .filter(|m| norm_title(&m.1) == want)
                .min_by_key(|m| (m.4, if m.5 == 0 { 9999 } else { m.5 }));
            Item {
                top: t,
                track_id: best.map(|b| b.0),
                album_id: best.map(|b| b.2),
                local_album: best.map(|b| b.3.clone()),
                duration: best.map(|b| b.6),
            }
        })
        .collect()
}

// ------------------------------------------------------------------ bios & related artists

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Info {
    /// A short biography (plain text).
    pub bio: Option<String>,
    pub bio_source: Option<String>,
    /// Where to read more.
    pub bio_url: Option<String>,
    /// Similar artists, most similar first.
    pub related: Vec<String>,
    pub related_source: Option<String>,
    /// A photo (from the bio's Wikipedia article).
    #[serde(default)]
    pub image: Option<String>,
    /// Cache format: older entries are refetched (e.g. to add photos).
    #[serde(default)]
    pub v: u8,
}

const INFO_VERSION: u8 = 2;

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

async fn lastfm_info(key: &str, artist: &str) -> Option<Info> {
    let v = json(client().get("https://ws.audioscrobbler.com/2.0/").query(&[
        ("method", "artist.getinfo"),
        ("artist", artist),
        ("api_key", key),
        ("format", "json"),
        ("autocorrect", "1"),
    ]))
    .await?;
    let a = &v["artist"];
    // Last.fm appends "<a href=...>Read more on Last.fm</a>" to summaries.
    let bio = a["bio"]["summary"].as_str().map(|s| s.split("<a href").next().unwrap_or(s)).map(strip_tags).filter(|s| s.len() > 20);
    Some(Info {
        bio_source: bio.as_ref().map(|_| "Last.fm".to_string()),
        bio_url: a["url"].as_str().map(|s| s.to_string()),
        bio,
        related: a["similar"]["artist"].as_array().into_iter().flatten().filter_map(|x| x["name"].as_str().map(|s| s.to_string())).collect(),
        related_source: Some("Last.fm".into()),
        image: None,
        v: INFO_VERSION,
    })
}

/// Wikipedia's summary for a musician or band of this name.
/// Wikipedia's summary (text, link, photo) for a musician or band, or for
/// a writer (`author`).
async fn wikipedia_bio(artist: &str, author: bool) -> Option<(String, String, Option<String>)> {
    let music: &[&str] = if author {
        &["author", "novelist", "writer", "poet", "journalist", "playwright", "screenwriter", "historian", "comedian", "broadcaster", "illustrator", "biographer", "essayist", "columnist", "actor", "actress", "presenter"]
    } else {
        &["band", "singer", "musician", "rapper", "group", "dj", "composer", "songwriter", "duo", "artist", "producer", "orchestra", "guitarist", "pianist", "musical"]
    };
    wikipedia_summary(artist, music).await
}

/// Wikipedia's summary (text, link, image) for the article titled `name`
/// (or "name (…)") whose description has one of `words`.
async fn wikipedia_summary(name: &str, music: &[&str]) -> Option<(String, String, Option<String>)> {
    let artist = name;
    let r = json(client().get("https://en.wikipedia.org/w/rest.php/v1/search/title").query(&[("q", artist), ("limit", "8")])).await?;
    let want = fold(artist);
    let page = r["pages"].as_array()?.iter().find(|p| {
        let title = p["title"].as_str().unwrap_or("");
        let desc = p["description"].as_str().unwrap_or("").to_lowercase();
        // "Muse (band)" or "Muse" described as a band, not the Greek Muses.
        let base = title.split(" (").next().unwrap_or(title);
        fold(base) == want && music.iter().any(|w| desc.split(|c: char| !c.is_alphanumeric()).any(|x| x == *w) || title.to_lowercase().contains(&format!("({w}")))
    })?;
    let key = page["key"].as_str()?;
    let sum = json(client().get(format!("https://en.wikipedia.org/api/rest_v1/page/summary/{key}"))).await?;
    let text = sum["extract"].as_str()?.to_string();
    let url = sum["content_urls"]["desktop"]["page"].as_str().map(|s| s.to_string()).unwrap_or_else(|| format!("https://en.wikipedia.org/wiki/{key}"));
    let image = sum["thumbnail"]["source"].as_str().map(|s| s.to_string());
    (text.len() > 20).then_some((text, url, image))
}

async fn deezer_related(artist: &str) -> Option<Vec<String>> {
    let id = deezer_artist(artist).await?;
    let v = json(client().get(format!("https://api.deezer.com/artist/{id}/related")).query(&[("limit", "20")])).await?;
    Some(v["data"].as_array()?.iter().filter_map(|a| a["name"].as_str().map(|s| s.to_string())).collect())
}

async fn fetch_info(lastfm_key: Option<&str>, artist: &str, author: bool) -> Info {
    let _busy = crate::activity::begin("lookup", if author { "Looking up an author" } else { "Looking up an artist" }, artist);
    let mut info = Info { v: INFO_VERSION, ..Default::default() };
    if !author
        && let Some(k) = lastfm_key.filter(|k| !k.trim().is_empty())
        && let Some(i) = lastfm_info(k.trim(), artist).await
    {
        info = i;
    }
    if info.bio.is_none() || info.image.is_none() {
        if let Some((text, url, image)) = wikipedia_bio(artist, author).await {
            if info.bio.is_none() {
                info.bio = Some(text);
                info.bio_url = Some(url);
                info.bio_source = Some("Wikipedia".into());
            }
            info.image = image;
        }
    }
    info.v = INFO_VERSION;
    if !author && info.related.is_empty()
        && let Some(r) = deezer_related(artist).await
    {
        info.related = r;
        info.related_source = Some("Deezer".into());
    }
    info
}

/// An artist's bio and related artists (cached for a month; refreshed in the
/// background when stale). Related artists we have are linked.
pub async fn artist_info(lib: std::sync::Arc<Library>, lastfm_key: Option<String>, artist_id: u32, author: bool) -> Option<(Info, Vec<Related>)> {
    let real: String = lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?1", [artist_id], |r| r.get(0)).optional()).ok().flatten()?;
    // Authors are cached separately ("Stephen Fry" the writer vs the narrator's credits).
    let cache_name = if author { format!("author:{real}") } else { real.clone() };
    let name = real.clone();
    let now = chrono::Utc::now().timestamp();
    let row: Option<(String, i64)> = lib
        .db
        .read(|c| c.query_row("SELECT info, refresh_after FROM artist_info WHERE artist_fold = ?1", [fold(&cache_name)], |r| Ok((r.get(0)?, r.get(1)?))).optional())
        .ok()
        .flatten();
    let store = |lib: &Library, name: &str, info: &Info| {
        let now = chrono::Utc::now().timestamp();
        let _ = lib.db.write(|c| {
            c.execute(
                "INSERT OR REPLACE INTO artist_info(artist_fold, fetched, refresh_after, info) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![fold(name), now, now + 30 * 86400, serde_json::to_string(info).unwrap_or_default()],
            )
        });
    };
    // Entries from an older format (e.g. before photos) are fetched again now.
    let cached = row.and_then(|(j, after)| Some((serde_json::from_str::<Info>(&j).ok()?, after))).filter(|(i, _)| i.v >= INFO_VERSION);
    let info: Info = match cached {
        Some((info, after)) => {
            if now >= after {
                let (l2, k2, n2, c2) = (lib.clone(), lastfm_key.clone(), name.clone(), cache_name.clone());
                tokio::spawn(async move {
                    let fresh = fetch_info(k2.as_deref(), &n2, author).await;
                    store(&l2, &c2, &fresh);
                });
            }
            info
        }
        None => {
            let fresh = fetch_info(lastfm_key.as_deref(), &name, author).await;
            store(&lib, &cache_name, &fresh);
            fresh
        }
    };
    let names = info.related.clone();
    let related = tokio::task::spawn_blocking(move || {
        names
            .into_iter()
            .map(|n| {
                let id: Option<u32> = lib
                    .db
                    .read(|c| c.query_row("SELECT id FROM artists WHERE fold = ?1 AND (roles & 1) != 0", [fold(&n)], |r| r.get(0)).optional())
                    .ok()
                    .flatten();
                Related { name: n, artist_id: id }
            })
            .collect::<Vec<_>>()
    })
    .await
    .ok()?;
    Some((info, related))
}

/// A few paragraphs about a book series (Wikipedia), cached for a month.
pub async fn series_info(lib: std::sync::Arc<Library>, name: &str) -> Option<(String, String)> {
    let key = format!("series:{}", fold(name));
    let now = chrono::Utc::now().timestamp();
    let row: Option<(String, i64)> = lib
        .db
        .read(|c| c.query_row("SELECT info, refresh_after FROM artist_info WHERE artist_fold = ?1", [&key], |r| Ok((r.get(0)?, r.get(1)?))).optional())
        .ok()
        .flatten();
    if let Some((j, after)) = row
        && now < after
    {
        let v: serde_json::Value = serde_json::from_str(&j).ok()?;
        return Some((v["text"].as_str()?.to_string(), v["url"].as_str()?.to_string()));
    }
    let _busy = crate::activity::begin("lookup", "Looking up a series", name);
    let words = ["series", "novels", "books", "franchise", "sitcom", "comedy", "trilogy", "saga"];
    // "Harry Potter (Full-Cast Edition)" is about "Harry Potter";
    // "Classic Goosebumps" about "Goosebumps".
    let base = name.split(" (").next().unwrap_or(name).trim();
    let mut tries = vec![name.to_string(), base.to_string()];
    if let Some(rest) = base.strip_prefix("Classic ") {
        tries.push(rest.to_string());
    }
    tries.dedup();
    let mut found = None;
    for t in &tries {
        if let Some((text, url, _)) = wikipedia_summary(t, &words).await {
            found = Some((text, url));
            break;
        }
    }
    let v = match &found {
        Some((text, url)) => serde_json::json!({"text": text, "url": url}),
        None => serde_json::json!({}),
    };
    // Found: keep a month; not found: try again in a week.
    let after = now + if found.is_some() { 30 } else { 7 } * 86400;
    let _ = lib.db.write(|c| {
        c.execute(
            "INSERT OR REPLACE INTO artist_info(artist_fold, fetched, refresh_after, info) VALUES(?1, ?2, ?3, ?4)",
            rusqlite::params![key, now, after, v.to_string()],
        )
    });
    found
}

/// A book's synopsis from Apple's audiobook catalogue, for books whose files
/// have none (cached; misses are retried after a month).
pub async fn book_synopsis(lib: std::sync::Arc<Library>, album: u32) -> Option<String> {
    let al = lib.album(album)?;
    let key: String = lib.db.read(|c| c.query_row("SELECT key FROM albums WHERE id = ?1", [album], |r| r.get(0)).optional()).ok().flatten()?;
    let now = chrono::Utc::now().timestamp();
    let row: Option<(Option<String>, i64)> = lib
        .db
        .read(|c| c.query_row("SELECT synopsis, fetched FROM book_extra WHERE album_key = ?1", [&key], |r| Ok((r.get(0)?, r.get(1)?))).optional())
        .ok()
        .flatten();
    if let Some((syn, fetched)) = row
        && (syn.is_some() || now - fetched < 30 * 86400)
    {
        return syn;
    }
    let _busy = crate::activity::begin("lookup", "Looking up a book", al.title.clone());
    let want = crate::artfetch_norm(&al.title);
    let term = format!("{} {}", al.artist, al.title);
    let v = json(client().get("https://itunes.apple.com/search").query(&[("term", term.as_str()), ("media", "audiobook"), ("entity", "audiobook"), ("limit", "10")])).await;
    let syn = v.and_then(|v| {
        v["results"].as_array()?.iter().find(|r| crate::artfetch_norm(r["collectionName"].as_str().unwrap_or("")) == want).and_then(|r| r["description"].as_str()).map(|d| {
            strip_tags(&d.replace("<br />", "\n").replace("<br>", "\n").replace("</p>", "\n"))
        })
    });
    let _ = lib.db.write(|c| {
        c.execute("INSERT OR REPLACE INTO book_extra(album_key, synopsis, source, fetched) VALUES(?1, ?2, 'Apple', ?3)", rusqlite::params![key, syn, now])
    });
    syn
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn titles() {
        assert_eq!(norm_title("Dreams - 2004 Remaster"), "dreams");
        assert_eq!(norm_title("Go Your Own Way (Live)"), "go your own way");
        assert_eq!(norm_title("Shape of You [feat. X]"), "shape of you");
        assert_eq!(norm_title("Rock & Roll"), "rock and roll");
    }
}
