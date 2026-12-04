//! Podcasts: find shows in Apple's podcast directory (no account or key
//! needed), subscribe to their RSS feeds, and keep episode lists in the
//! database.
//!
//! Content advisories: Apple's directory rates each show explicit or clean,
//! and feeds mark shows and episodes with `<itunes:explicit>`. A show or
//! episode marked explicit by either is hidden from, and never played on,
//! players whose parental rules block explicit content.
//!
//! Episodes are queued as `podcast:ep:<episode id>` and resolved to the
//! enclosure URL when played.

use crate::library::Library;
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS podcasts(id INTEGER PRIMARY KEY, feed_url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, author TEXT NOT NULL DEFAULT '',
  image TEXT, description TEXT NOT NULL DEFAULT '', explicit INTEGER NOT NULL DEFAULT 0, added INTEGER NOT NULL, refreshed INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS podcast_episodes(id INTEGER PRIMARY KEY, podcast_id INTEGER NOT NULL, guid TEXT NOT NULL, title TEXT NOT NULL,
  url TEXT NOT NULL, published INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0, explicit INTEGER NOT NULL DEFAULT 0,
  description TEXT NOT NULL DEFAULT '', UNIQUE(podcast_id, guid));
CREATE INDEX IF NOT EXISTS podcast_episodes_by_date ON podcast_episodes(podcast_id, published DESC);
CREATE TABLE IF NOT EXISTS podcast_subs(player TEXT NOT NULL, podcast_id INTEGER NOT NULL, added INTEGER NOT NULL, PRIMARY KEY(player, podcast_id));
CREATE TABLE IF NOT EXISTS podcast_progress(player TEXT NOT NULL, episode_id INTEGER NOT NULL, position_ms INTEGER NOT NULL,
  finished INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL, PRIMARY KEY(player, episode_id));
"#;

/// Apple's podcast categories (ids for its charts).
pub const GENRES: &[(u32, &str)] = &[
    (1301, "Arts"), (1321, "Business"), (1303, "Comedy"), (1304, "Education"), (1483, "Fiction"), (1511, "Government"),
    (1512, "Health & Fitness"), (1487, "History"), (1305, "Kids & Family"), (1502, "Leisure"), (1310, "Music"), (1489, "News"),
    (1314, "Religion & Spirituality"), (1533, "Science"), (1324, "Society & Culture"), (1545, "Sports"), (1318, "Technology"),
    (1488, "True Crime"), (1309, "TV & Film"),
];

#[derive(Serialize, Clone, Debug)]
pub struct ChartEntry {
    pub apple_id: String,
    pub rank: usize,
    pub title: String,
    pub author: String,
    pub image: Option<String>,
    pub genre: String,
    pub feed_url: Option<String>,
    pub explicit: bool,
}

static CHARTS: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, (std::time::Instant, Vec<ChartEntry>)>>> =
    std::sync::LazyLock::new(Default::default);

/// Apple's top podcasts in a country, overall or in one category (cached
/// for an hour). Each show is looked up once more to get its feed address
/// and explicit rating.
pub async fn chart(country: &str, genre: Option<u32>) -> Result<Vec<ChartEntry>, String> {
    let key = format!("{country}/{}", genre.unwrap_or(0));
    if let Some((t, v)) = CHARTS.lock().get(&key)
        && t.elapsed() < Duration::from_secs(3600)
    {
        return Ok(v.clone());
    }
    let cc: String = country.chars().filter(|c| c.is_ascii_alphabetic()).take(2).collect::<String>().to_lowercase();
    let url = match genre {
        Some(g) => format!("https://itunes.apple.com/{cc}/rss/toppodcasts/limit=60/genre={g}/json"),
        None => format!("https://itunes.apple.com/{cc}/rss/toppodcasts/limit=60/json"),
    };
    let v: serde_json::Value = serde_json::from_slice(&client().get(&url).send().await.map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let entries = match &v["feed"]["entry"] {
        serde_json::Value::Array(a) => a.clone(),
        e @ serde_json::Value::Object(_) => vec![e.clone()],
        _ => vec![],
    };
    let label = |x: &serde_json::Value| x["label"].as_str().unwrap_or("").to_string();
    let mut out: Vec<ChartEntry> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            Some(ChartEntry {
                apple_id: e["id"]["attributes"]["im:id"].as_str()?.to_string(),
                rank: i + 1,
                title: label(&e["im:name"]),
                author: label(&e["im:artist"]),
                image: e["im:image"].as_array().and_then(|a| a.last()).map(label).map(|u| u.replace("170x170", "600x600")),
                genre: e["category"]["attributes"]["label"].as_str().unwrap_or("").to_string(),
                feed_url: None,
                explicit: false,
            })
        })
        .collect();
    // Feed addresses and content ratings, in one request.
    let ids = out.iter().map(|e| e.apple_id.clone()).collect::<Vec<_>>().join(",");
    if !ids.is_empty()
        && let Ok(r) = client().get("https://itunes.apple.com/lookup").query(&[("id", ids.as_str()), ("country", cc.as_str())]).send().await
        && let Ok(b) = r.bytes().await
        && let Ok(l) = serde_json::from_slice::<serde_json::Value>(&b)
    {
        for r in l["results"].as_array().into_iter().flatten() {
            let id = r["collectionId"].as_i64().map(|i| i.to_string()).unwrap_or_default();
            if let Some(e) = out.iter_mut().find(|e| e.apple_id == id) {
                e.feed_url = r["feedUrl"].as_str().map(|s| s.to_string());
                e.explicit = r["collectionExplicitness"].as_str() == Some("explicit") || r["contentAdvisoryRating"].as_str() == Some("Explicit");
                if let Some(img) = r["artworkUrl600"].as_str() {
                    e.image = Some(img.to_string());
                }
            }
        }
    }
    out.retain(|e| e.feed_url.is_some());
    CHARTS.lock().insert(key, (std::time::Instant::now(), out.clone()));
    Ok(out)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
}

#[derive(Serialize, Clone, Debug)]
pub struct Found {
    pub title: String,
    pub author: String,
    pub feed_url: String,
    pub image: Option<String>,
    pub explicit: bool,
    pub genre: String,
}

/// Search Apple's podcast directory.
pub async fn search(term: &str) -> Result<Vec<Found>, String> {
    let r = client()
        .get("https://itunes.apple.com/search")
        .query(&[("media", "podcast"), ("entity", "podcast"), ("limit", "30"), ("term", term)])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_slice(&r.bytes().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let s = |x: &serde_json::Value| x.as_str().unwrap_or("").to_string();
    Ok(v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let feed = p["feedUrl"].as_str()?.to_string();
            Some(Found {
                title: s(&p["collectionName"]),
                author: s(&p["artistName"]),
                feed_url: feed,
                image: p["artworkUrl600"].as_str().or(p["artworkUrl100"].as_str()).map(|x| x.to_string()),
                explicit: p["collectionExplicitness"].as_str() == Some("explicit") || p["contentAdvisoryRating"].as_str() == Some("Explicit"),
                genre: s(&p["primaryGenreName"]),
            })
        })
        .collect())
}

#[derive(Debug, Default)]
pub struct Feed {
    pub title: String,
    pub author: String,
    pub image: Option<String>,
    pub description: String,
    pub explicit: bool,
    pub episodes: Vec<FeedEpisode>,
}

#[derive(Debug, Default, Clone)]
pub struct FeedEpisode {
    pub guid: String,
    pub title: String,
    pub url: String,
    pub published: i64,
    pub duration_ms: u64,
    pub explicit: bool,
    pub description: String,
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    loop {
        let i = s[from..].find(&open)? + from;
        let rest = &s[i + open.len()..];
        // Exact element name: next char ends the name.
        if !rest.starts_with(['>', ' ', '/', '\t', '\n', '\r']) {
            from = i + open.len();
            continue;
        }
        let gt = rest.find('>')?;
        if rest[..gt].ends_with('/') {
            return None;
        }
        let body = &rest[gt + 1..];
        let end = body.find(&format!("</{name}>"))?;
        return Some(body[..end].trim());
    }
}

fn attr<'a>(s: &'a str, el: &str, name: &str) -> Option<&'a str> {
    let open = format!("<{el}");
    let i = s.find(&open)?;
    let rest = &s[i..];
    let end = rest.find('>')?;
    let el = &rest[..end];
    let k = format!("{name}=\"");
    let j = el.find(&k)? + k.len();
    let v = &el[j..];
    Some(&v[..v.find('"')?])
}

fn unescape(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix("<![CDATA[").and_then(|x| x.strip_suffix("]]>")).unwrap_or(s);
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'")
}

/// Strip HTML tags from a description and shorten it.
fn plain(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in unescape(s).chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > max { format!("{}…", out.chars().take(max).collect::<String>()) } else { out }
}

fn is_explicit(s: Option<&str>) -> bool {
    matches!(s.map(|x| x.trim().to_ascii_lowercase()).as_deref(), Some("yes" | "true" | "explicit"))
}

/// "1:02:03", "62:03" or "3723" -> milliseconds.
fn duration_ms(s: &str) -> u64 {
    let parts: Vec<u64> = s.trim().split(':').filter_map(|p| p.trim().parse::<f64>().ok()).map(|f| f as u64).collect();
    let secs = parts.iter().fold(0u64, |acc, p| acc * 60 + p);
    secs * 1000
}

pub fn parse_feed(xml: &str) -> Feed {
    let head = xml.split("<item").next().unwrap_or("");
    let mut f = Feed {
        title: tag(head, "title").map(unescape).unwrap_or_default(),
        author: tag(head, "itunes:author").map(unescape).unwrap_or_default(),
        image: attr(head, "itunes:image", "href").map(unescape).or_else(|| tag(head, "image").and_then(|i| tag(i, "url")).map(unescape)),
        description: tag(head, "description").or(tag(head, "itunes:summary")).map(|d| plain(d, 600)).unwrap_or_default(),
        explicit: is_explicit(tag(head, "itunes:explicit")),
        episodes: vec![],
    };
    for chunk in xml.split("<item").skip(1) {
        let item = chunk.split("</item>").next().unwrap_or(chunk);
        let Some(url) = attr(item, "enclosure", "url").map(unescape) else { continue };
        let published = tag(item, "pubDate").and_then(|d| chrono::DateTime::parse_from_rfc2822(unescape(d).trim()).ok()).map(|d| d.timestamp()).unwrap_or(0);
        f.episodes.push(FeedEpisode {
            guid: tag(item, "guid").map(unescape).filter(|g| !g.is_empty()).unwrap_or_else(|| url.clone()),
            title: tag(item, "title").map(unescape).unwrap_or_default(),
            url,
            published,
            duration_ms: tag(item, "itunes:duration").map(|d| duration_ms(&unescape(d))).unwrap_or(0),
            explicit: is_explicit(tag(item, "itunes:explicit")),
            description: tag(item, "description").or(tag(item, "itunes:summary")).map(|d| plain(d, 400)).unwrap_or_default(),
        });
    }
    f
}

async fn fetch_feed(url: &str) -> Result<Feed, String> {
    let r = client().get(url).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("the feed returned {}", r.status()));
    }
    let text = r.text().await.map_err(|e| e.to_string())?;
    let f = parse_feed(&text);
    if f.title.is_empty() && f.episodes.is_empty() {
        return Err("that address isn't a podcast feed".into());
    }
    Ok(f)
}

fn store(lib: &Library, feed_url: &str, f: &Feed, directory_explicit: bool) -> rusqlite::Result<i64> {
    let now = chrono::Utc::now().timestamp();
    lib.db.write(|c| {
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO podcasts(feed_url, title, author, image, description, explicit, added, refreshed) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(feed_url) DO UPDATE SET title = ?2, author = ?3, image = COALESCE(?4, image), description = ?5,
               explicit = MAX(explicit, ?6), refreshed = ?7",
            rusqlite::params![feed_url, f.title, f.author, f.image, f.description, (f.explicit || directory_explicit) as i64, now],
        )?;
        let id: i64 = tx.query_row("SELECT id FROM podcasts WHERE feed_url = ?1", [feed_url], |r| r.get(0))?;
        for e in &f.episodes {
            tx.execute(
                "INSERT INTO podcast_episodes(podcast_id, guid, title, url, published, duration_ms, explicit, description) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(podcast_id, guid) DO UPDATE SET title = ?3, url = ?4, published = ?5, duration_ms = ?6, explicit = ?7, description = ?8",
                rusqlite::params![id, e.guid, e.title, e.url, e.published, e.duration_ms as i64, e.explicit as i64, e.description],
            )?;
        }
        tx.commit()?;
        Ok(id)
    })
}

/// A show's id, fetching its feed if it's new to us (so it can be looked
/// at before subscribing).
pub async fn ensure(lib: &Library, feed_url: &str, directory_explicit: bool) -> Result<i64, String> {
    let known: Option<i64> =
        lib.db.read(|c| c.query_row("SELECT id FROM podcasts WHERE feed_url = ?1", [feed_url], |r| r.get(0)).optional()).ok().flatten();
    match known {
        Some(id) => Ok(id),
        None => {
            let f = fetch_feed(feed_url).await?;
            store(lib, feed_url, &f, directory_explicit).map_err(|e| e.to_string())
        }
    }
}

/// Subscribe a player to a show (fetching the feed if it's new to us).
pub async fn subscribe(lib: &Library, player: &str, feed_url: &str, directory_explicit: bool) -> Result<i64, String> {
    let id = ensure(lib, feed_url, directory_explicit).await?;
    let now = chrono::Utc::now().timestamp();
    lib.db
        .write(|c| c.execute("INSERT OR IGNORE INTO podcast_subs(player, podcast_id, added) VALUES(?1, ?2, ?3)", rusqlite::params![player, id, now]))
        .map_err(|e| e.to_string())?;
    Ok(id)
}

pub fn unsubscribe(lib: &Library, player: &str, id: i64) {
    let _ = lib.db.write(|c| c.execute("DELETE FROM podcast_subs WHERE player = ?1 AND podcast_id = ?2", rusqlite::params![player, id]));
}

/// Remember how far a player got through an episode. Within the last
/// minute (or 3%), it counts as played.
pub fn save_progress(lib: &Library, player: &str, episode: i64, position_ms: u64) {
    let dur: u64 = lib
        .db
        .read(|c| c.query_row("SELECT duration_ms FROM podcast_episodes WHERE id = ?1", [episode], |r| r.get::<_, i64>(0)).optional())
        .ok()
        .flatten()
        .unwrap_or(0) as u64;
    let finished = dur > 0 && position_ms + (60_000u64).min(dur * 3 / 100).max(15_000) >= dur;
    let now = chrono::Utc::now().timestamp();
    let _ = lib.db.write(|c| {
        c.execute(
            "INSERT INTO podcast_progress(player, episode_id, position_ms, finished, updated) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(player, episode_id) DO UPDATE SET position_ms = ?3, finished = MAX(finished, ?4), updated = ?5",
            rusqlite::params![player, episode, position_ms as i64, finished as i64, now],
        )
    });
}

pub fn set_played(lib: &Library, player: &str, episode: i64, played: bool) {
    let now = chrono::Utc::now().timestamp();
    let _ = lib.db.write(|c| {
        if played {
            c.execute(
                "INSERT INTO podcast_progress(player, episode_id, position_ms, finished, updated) VALUES(?1, ?2, 0, 1, ?3)
                 ON CONFLICT(player, episode_id) DO UPDATE SET finished = 1, position_ms = 0, updated = ?3",
                rusqlite::params![player, episode, now],
            )
        } else {
            c.execute("DELETE FROM podcast_progress WHERE player = ?1 AND episode_id = ?2", rusqlite::params![player, episode])
        }
    });
}

/// Where to start an episode on this player: its saved place, unless it
/// was finished (then from the start).
pub fn resume_ms(lib: &Library, player: &str, episode: i64) -> u32 {
    lib.db
        .read(|c| {
            c.query_row(
                "SELECT CASE WHEN finished = 1 THEN 0 ELSE position_ms END FROM podcast_progress WHERE player = ?1 AND episode_id = ?2",
                rusqlite::params![player, episode],
                |r| r.get::<_, i64>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .unwrap_or(0)
        .max(0) as u32
}

/// Re-read a feed if it hasn't been checked for a while.
pub async fn refresh(lib: &Library, id: i64, max_age_secs: i64) {
    let row: Option<(String, i64)> = lib
        .db
        .read(|c| c.query_row("SELECT feed_url, refreshed FROM podcasts WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional())
        .ok()
        .flatten();
    let Some((url, refreshed)) = row else { return };
    if chrono::Utc::now().timestamp() - refreshed < max_age_secs {
        return;
    }
    let title: String = lib.db.read(|c| c.query_row("SELECT title FROM podcasts WHERE id = ?1", [id], |r| r.get(0)).optional()).ok().flatten().unwrap_or_default();
    let _busy = crate::activity::begin("podcast", "Checking a podcast", title);
    match fetch_feed(&url).await {
        Ok(f) => {
            let _ = store(lib, &url, &f, false);
        }
        Err(e) => tracing::info!("podcast feed {url}: {e}"),
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Show {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub image: Option<String>,
    pub description: String,
    pub explicit: bool,
    pub feed_url: String,
    pub latest: i64,
    pub episodes: i64,
    pub subscribed: bool,
    /// Recent episodes this player hasn't started.
    pub new_episodes: i64,
}

pub fn show_title(lib: &Library, id: i64) -> Option<(String, bool)> {
    lib.db.read(|c| {
        c.query_row("SELECT title, explicit FROM podcasts WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()
    }).ok().flatten()
}

/// Shows a player subscribes to (`only_subscribed`), or every known show.
pub fn shows(lib: &Library, player: &str, only_subscribed: bool, hide_explicit: bool) -> Vec<Show> {
    lib.db
        .read(|c| {
            let mut st = c.prepare(
                "SELECT p.id, p.title, p.author, p.image, p.description, p.explicit, p.feed_url,
                   COALESCE((SELECT MAX(published) FROM podcast_episodes e WHERE e.podcast_id = p.id), 0),
                   (SELECT COUNT(*) FROM podcast_episodes e WHERE e.podcast_id = p.id),
                   EXISTS(SELECT 1 FROM podcast_subs s WHERE s.player = ?2 AND s.podcast_id = p.id),
                   (SELECT COUNT(*) FROM podcast_episodes e WHERE e.podcast_id = p.id AND (?1 = 0 OR e.explicit = 0)
                      AND e.published > COALESCE((SELECT added FROM podcast_subs s WHERE s.player = ?2 AND s.podcast_id = p.id), 0) - 14 * 86400
                      AND NOT EXISTS(SELECT 1 FROM podcast_progress pr WHERE pr.player = ?2 AND pr.episode_id = e.id))
                 FROM podcasts p WHERE (?1 = 0 OR p.explicit = 0)
                   AND (?3 = 0 OR EXISTS(SELECT 1 FROM podcast_subs s WHERE s.player = ?2 AND s.podcast_id = p.id))
                 ORDER BY 8 DESC",
            )?;
            st.query_map(rusqlite::params![hide_explicit as i64, player, only_subscribed as i64], |r| {
                Ok(Show {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    author: r.get(2)?,
                    image: r.get(3)?,
                    description: r.get(4)?,
                    explicit: r.get::<_, i64>(5)? != 0,
                    feed_url: r.get(6)?,
                    latest: r.get(7)?,
                    episodes: r.get(8)?,
                    subscribed: r.get::<_, i64>(9)? != 0,
                    new_episodes: r.get(10)?,
                })
            })?
            .collect()
        })
        .unwrap_or_default()
}

#[derive(Serialize, Clone, Debug)]
pub struct Episode {
    pub id: i64,
    pub title: String,
    pub published: i64,
    pub duration_ms: u64,
    pub explicit: bool,
    pub description: String,
    /// This player's place in the episode.
    pub position_ms: Option<u64>,
    pub finished: bool,
    pub show: String,
    pub image: Option<String>,
}

pub fn episodes(lib: &Library, player: &str, podcast: i64, hide_explicit: bool, limit: usize) -> Vec<Episode> {
    lib.db
        .read(|c| {
            let mut st = c.prepare(
                "SELECT e.id, e.title, e.published, e.duration_ms, e.explicit, e.description, pr.position_ms, pr.finished, p.title, p.image
                 FROM podcast_episodes e JOIN podcasts p ON p.id = e.podcast_id
                 LEFT JOIN podcast_progress pr ON pr.player = ?4 AND pr.episode_id = e.id
                 WHERE e.podcast_id = ?1 AND (?2 = 0 OR e.explicit = 0) ORDER BY e.published DESC LIMIT ?3",
            )?;
            st.query_map(rusqlite::params![podcast, hide_explicit as i64, limit as i64, player], |r| {
                Ok(Episode {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    published: r.get(2)?,
                    duration_ms: r.get::<_, i64>(3)? as u64,
                    explicit: r.get::<_, i64>(4)? != 0,
                    description: r.get(5)?,
                    position_ms: r.get::<_, Option<i64>>(6)?.map(|x| x as u64),
                    finished: r.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0,
                    show: r.get(8)?,
                    image: r.get(9)?,
                })
            })?
            .collect()
        })
        .unwrap_or_default()
}

/// Episodes this player has started but not finished, most recent first.
pub fn in_progress(lib: &Library, player: &str, hide_explicit: bool) -> Vec<Episode> {
    lib.db
        .read(|c| {
            let mut st = c.prepare(
                "SELECT e.id, e.title, e.published, e.duration_ms, e.explicit, e.description, pr.position_ms, pr.finished, p.title, p.image
                 FROM podcast_progress pr JOIN podcast_episodes e ON e.id = pr.episode_id JOIN podcasts p ON p.id = e.podcast_id
                 WHERE pr.player = ?1 AND pr.finished = 0 AND pr.position_ms > 30000 AND (?2 = 0 OR (e.explicit = 0 AND p.explicit = 0))
                 ORDER BY pr.updated DESC LIMIT 20",
            )?;
            st.query_map(rusqlite::params![player, hide_explicit as i64], |r| {
                Ok(Episode {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    published: r.get(2)?,
                    duration_ms: r.get::<_, i64>(3)? as u64,
                    explicit: r.get::<_, i64>(4)? != 0,
                    description: r.get(5)?,
                    position_ms: r.get::<_, Option<i64>>(6)?.map(|x| x as u64),
                    finished: r.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0,
                    show: r.get(8)?,
                    image: r.get(9)?,
                })
            })?
            .collect()
        })
        .unwrap_or_default()
}

pub fn episode_duration_ms(lib: &Library, id: i64) -> u64 {
    lib.db
        .read(|c| c.query_row("SELECT duration_ms FROM podcast_episodes WHERE id = ?1", [id], |r| r.get::<_, i64>(0)).optional())
        .ok()
        .flatten()
        .unwrap_or(0) as u64
}

/// For playback: (enclosure URL, explicit (episode or show), episode title, show title, image).
pub fn episode_source(lib: &Library, id: i64) -> Option<(String, bool, String, String, Option<String>)> {
    lib.db
        .read(|c| {
            c.query_row(
                "SELECT e.url, e.explicit OR p.explicit, e.title, p.title, p.image FROM podcast_episodes e JOIN podcasts p ON p.id = e.podcast_id WHERE e.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })
        .ok()
        .flatten()
}

pub fn episode_id(url: &str) -> Option<i64> {
    url.strip_prefix("podcast:ep:")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn feed() {
        let xml = r#"<rss><channel><title>Some Show &amp; Co</title><itunes:author>Host</itunes:author>
<itunes:image href="http://x/img.jpg"/><itunes:explicit>yes</itunes:explicit><description><![CDATA[<p>About <b>it</b></p>]]></description>
<item><title>Ep 2</title><guid>g2</guid><pubDate>Mon, 30 Nov 2026 08:00:00 +0000</pubDate><itunes:duration>1:02:03</itunes:duration>
<itunes:explicit>false</itunes:explicit><enclosure url="http://x/2.mp3" type="audio/mpeg"/></item>
<item><title>Ep 1</title><enclosure url="http://x/1.mp3"/><itunes:duration>95</itunes:duration></item></channel></rss>"#;
        let f = parse_feed(xml);
        assert_eq!(f.title, "Some Show & Co");
        assert_eq!(f.author, "Host");
        assert_eq!(f.image.as_deref(), Some("http://x/img.jpg"));
        assert!(f.explicit);
        assert_eq!(f.description, "About it");
        assert_eq!(f.episodes.len(), 2);
        assert_eq!(f.episodes[0].duration_ms, 3723_000);
        assert!(!f.episodes[0].explicit);
        assert!(f.episodes[0].published > 0);
        assert_eq!(f.episodes[1].guid, "http://x/1.mp3");
        assert_eq!(f.episodes[1].duration_ms, 95_000);
    }
}
