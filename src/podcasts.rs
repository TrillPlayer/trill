//! RSS subscriptions, programme metadata and playback progress.
//!
//! Content advisories: Apple's directory rates each show explicit or clean,
//! and feeds mark shows and episodes with `<itunes:explicit>`. A show or
//! episode marked explicit by either is hidden from, and never played on,
//! players whose parental rules block explicit content.
//!
//! Episodes are queued as `podcast:ep:<episode id>` and resolved to the
//! enclosure URL when played.
//!
//! Shows are known outside the server (links, favourites) by a key that
//! survives a fresh database: `id<Apple collection id>` when Apple lists the
//! show, otherwise `feed:<feed URL>`. The local row id is still accepted
//! for links and favourites made before keys existed.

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
  finished INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL, listened_ms INTEGER, PRIMARY KEY(player, episode_id));
"#;

fn client() -> reqwest::Client {
    crate::outbound::client()
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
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

/// HTML entities left in text once tags are gone: feeds often escape their
/// HTML twice, leaving "&nbsp;" and "&rsquo;" behind.
fn entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest[1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map(|i| i + 1);
        let decoded = end.filter(|&e| rest[e..].starts_with(';') && e > 1).and_then(|e| {
            let name = &rest[1..e];
            let c = if let Some(n) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                u32::from_str_radix(n, 16).ok().and_then(char::from_u32)
            } else if let Some(n) = name.strip_prefix('#') {
                n.parse().ok().and_then(char::from_u32)
            } else {
                Some(match name {
                    "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'', "nbsp" => ' ',
                    "rsquo" => '’', "lsquo" => '‘', "rdquo" => '”', "ldquo" => '“', "ndash" => '–', "mdash" => '—',
                    "hellip" => '…', "copy" => '©', "reg" => '®', "trade" => '™', "eacute" => 'é', "pound" => '£', "euro" => '€',
                    _ => return None,
                })
            };
            c.map(|c| (c, e + 1))
        });
        match decoded {
            Some((c, len)) => { out.push(c); rest = &rest[len..]; }
            None => { out.push('&'); rest = &rest[1..]; }
        }
    }
    out.push_str(rest);
    out
}

/// Plain text from a description's HTML, shortened to `max` characters.
/// `paragraphs` keeps its paragraph breaks (as blank lines); otherwise it's
/// one line.
fn plain(s: &str, max: usize, paragraphs: bool) -> String {
    let html = unescape(s);
    let mut out = String::new();
    let mut tag: Option<String> = None;
    for c in html.chars() {
        match (&mut tag, c) {
            (None, '<') => tag = Some(String::new()),
            (Some(t), '>') => {
                let name = t.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("").to_ascii_lowercase();
                if matches!(name.as_str(), "p" | "br" | "li" | "div" | "h1" | "h2" | "h3" | "h4" | "ul" | "ol" | "blockquote") {
                    out.push('\n');
                }
                tag = None;
            }
            (Some(t), c) => t.push(c),
            (None, c) => out.push(c),
        }
    }
    let text = entities(&out);
    let lines: Vec<String> = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    let out = lines.join(if paragraphs { "\n\n" } else { " " });
    if out.chars().count() > max { format!("{}…", out.chars().take(max).collect::<String>().trim_end()) } else { out }
}

fn is_explicit(s: Option<&str>) -> bool {
    matches!(s.map(|x| x.trim().to_ascii_lowercase()).as_deref(), Some("yes" | "true" | "explicit"))
}

/// "1:02:03", "62:03" or "3723" -> milliseconds.
fn duration_ms(s: &str) -> u64 {
    let parts: Vec<u64> = s.trim().split(':').filter_map(|p| p.trim().parse::<f64>().ok()).map(|f| f as u64).collect();
    let secs = parts.iter().try_fold(0u64, |acc, p| acc.checked_mul(60)?.checked_add(*p));
    secs.and_then(|n| n.checked_mul(1000)).filter(|n| *n <= i64::MAX as u64).unwrap_or(0)
}

/// An episode's title without its show's name, which the show page and Now
/// Playing already give: "Sherlock Holmes Short Stories · A Study in
/// Scarlet" is "A Study in Scarlet", and so is "A Study in Scarlet | Sherlock
/// Holmes Short Stories". The name only goes when a separator (·, :, |, -,
/// – or —) divides it from the rest, and a title that is only the name stays.
pub fn without_show(title: &str, show: &str) -> String {
    const SEPARATORS: &[char] = &['·', ':', '|', '-', '–', '—', '/', ','];
    let (t, name) = (title.trim(), show.trim());
    if name.is_empty() || t.len() <= name.len() {
        return t.to_string();
    }
    let lower = t.to_lowercase();
    let name_lower = name.to_lowercase();
    let mut out = t;
    if lower.starts_with(&name_lower) && t.is_char_boundary(name.len()) {
        let rest = t[name.len()..].trim_start();
        if rest.starts_with(SEPARATORS) {
            out = rest.trim_start_matches(SEPARATORS).trim_start();
        }
    } else if lower.ends_with(&name_lower) && t.is_char_boundary(t.len() - name.len()) {
        let rest = t[..t.len() - name.len()].trim_end();
        if rest.ends_with(SEPARATORS) {
            out = rest.trim_end_matches(SEPARATORS).trim_end();
        }
    }
    if out.chars().any(char::is_alphanumeric) { out.to_string() } else { t.to_string() }
}

pub fn parse_feed(xml: &str) -> Feed {
    let head = xml.split("<item").next().unwrap_or("");
    let mut f = Feed {
        title: tag(head, "title").map(unescape).unwrap_or_default(),
        author: tag(head, "itunes:author").map(unescape).unwrap_or_default(),
        image: attr(head, "itunes:image", "href").map(unescape).or_else(|| tag(head, "image").and_then(|i| tag(i, "url")).map(unescape)),
        description: tag(head, "description").or(tag(head, "itunes:summary")).map(|d| plain(d, 1500, true)).unwrap_or_default(),
        explicit: is_explicit(tag(head, "itunes:explicit")),
        episodes: vec![],
    };
    for chunk in xml.split("<item").skip(1) {
        let item = chunk.split("</item>").next().unwrap_or(chunk);
        let Some(url) = attr(item, "enclosure", "url").map(unescape) else { continue };
        let published = tag(item, "pubDate").and_then(|d| chrono::DateTime::parse_from_rfc2822(unescape(d).trim()).ok()).map(|d| d.timestamp()).unwrap_or(0);
        f.episodes.push(FeedEpisode {
            guid: tag(item, "guid").map(unescape).filter(|g| !g.is_empty()).unwrap_or_else(|| url.clone()),
            title: without_show(&tag(item, "title").map(unescape).unwrap_or_default(), &f.title),
            url,
            published,
            duration_ms: tag(item, "itunes:duration").map(|d| duration_ms(&unescape(d))).unwrap_or(0),
            explicit: is_explicit(tag(item, "itunes:explicit")),
            description: tag(item, "description").or(tag(item, "itunes:summary")).map(|d| plain(d, 400, false)).unwrap_or_default(),
        });
    }
    f
}

async fn fetch_feed(url: &str) -> Result<Feed, String> {
    let r = client().get(crate::outbound::url(url)?).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("the feed returned {}", r.status()));
    }
    let body = crate::outbound::bounded(r, 16 << 20).await?;
    let text = String::from_utf8_lossy(&body);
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
        Some(id) => {
            if directory_explicit {
                lib.db.write(|conn| conn.execute("UPDATE podcasts SET explicit=1 WHERE id=?1 AND explicit=0", [id]))
                    .map_err(|e| e.to_string())?;
            }
            Ok(id)
        }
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
pub fn save_progress(lib: &Library, player: &str, episode: i64, position_ms: u64, listened_ms: u32) {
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
            "INSERT INTO podcast_progress(player, episode_id, position_ms, finished, updated, listened_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(player, episode_id) DO UPDATE SET position_ms = ?3, finished = MAX(finished, ?4), updated = ?5,
               listened_ms = COALESCE(podcast_progress.listened_ms, podcast_progress.position_ms) + ?6",
            rusqlite::params![player, episode, position_ms as i64, finished as i64, now, listened_ms],
        )
    });
}

pub fn set_played(lib: &Library, player: &str, episode: i64, played: bool) {
    let now = chrono::Utc::now().timestamp();
    let _ = lib.db.write(|c| {
        if played {
            c.execute(
                "INSERT INTO podcast_progress(player, episode_id, position_ms, finished, updated, listened_ms) VALUES(?1, ?2, 0, 1, ?3, 0)
                 ON CONFLICT(player, episode_id) DO UPDATE SET finished = 1, position_ms = 0, updated = ?3, listened_ms = 0",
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
        Err(_) => tracing::info!("podcast feed {id} refresh failed"),
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Show {
    pub id: i64,
    /// The show's lasting public key (see the module docs).
    pub key: String,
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

fn key_for(apple_id: Option<&str>, feed_url: &str) -> String {
    match apple_id {
        Some(id) => format!("id{id}"),
        None => format!("feed:{feed_url}"),
    }
}

/// A valid Apple collection id.
pub fn apple_id(text: &str) -> Option<&str> {
    (!text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit())).then_some(text)
}

/// The public key of a known show.
pub fn show_key(lib: &Library, id: i64) -> Option<String> {
    lib.db
        .read(|c| {
            c.query_row("SELECT apple_id, feed_url FROM podcasts WHERE id = ?1", [id], |r| {
                Ok(key_for(r.get::<_, Option<String>>(0)?.as_deref(), &r.get::<_, String>(1)?))
            })
            .optional()
        })
        .ok()
        .flatten()
}

/// The local id of a known show, from its key or (for old links) its local id.
pub fn find_show(lib: &Library, key: &str) -> Option<i64> {
    let (sql, value) = if let Some(apple) = key.strip_prefix("id").and_then(apple_id) {
        ("SELECT id FROM podcasts WHERE apple_id = ?1", apple.to_owned())
    } else if let Some(feed) = key.strip_prefix("feed:") {
        ("SELECT id FROM podcasts WHERE feed_url = ?1", feed.to_owned())
    } else if key.parse::<i64>().is_ok() {
        ("SELECT id FROM podcasts WHERE id = ?1", key.to_owned())
    } else {
        return None;
    };
    lib.db.read(|c| c.query_row(sql, [value], |r| r.get(0)).optional()).ok().flatten()
}

/// Record Apple's id for a show. Another row can't already hold it: if one
/// does (the same show under a different feed address), it keeps it.
pub fn set_apple_id(lib: &Library, id: i64, apple: &str) {
    if apple_id(apple).is_none() {
        return;
    }
    let _ = lib.db.write(|c| {
        c.execute(
            "UPDATE podcasts SET apple_id = ?2 WHERE id = ?1 AND apple_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM podcasts WHERE apple_id = ?2)",
            rusqlite::params![id, apple],
        )
    });
}

/// Shows Apple's id hasn't been found for yet: (id, title, feed URL).
pub fn shows_without_apple_id(lib: &Library) -> Vec<(i64, String, String)> {
    lib.db
        .read(|c| {
            let mut st = c.prepare("SELECT id, title, feed_url FROM podcasts WHERE apple_id IS NULL")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
        })
        .unwrap_or_default()
}

/// The show an episode belongs to.
pub fn episode_show(lib: &Library, episode: i64) -> Option<i64> {
    lib.db
        .read(|c| c.query_row("SELECT podcast_id FROM podcast_episodes WHERE id = ?1", [episode], |r| r.get(0)).optional())
        .ok()
        .flatten()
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
                "SELECT p.id, p.title, p.author, p.image, p.description, p.explicit, p.feed_url, p.apple_id,
                   COALESCE((SELECT MAX(published) FROM podcast_episodes e WHERE e.podcast_id = p.id), 0),
                   (SELECT COUNT(*) FROM podcast_episodes e WHERE e.podcast_id = p.id),
                   EXISTS(SELECT 1 FROM podcast_subs s WHERE s.player = ?2 AND s.podcast_id = p.id),
                   (SELECT COUNT(*) FROM podcast_episodes e WHERE e.podcast_id = p.id AND (?1 = 0 OR e.explicit = 0)
                      AND e.published > COALESCE((SELECT added FROM podcast_subs s WHERE s.player = ?2 AND s.podcast_id = p.id), 0) - 14 * 86400
                      AND NOT EXISTS(SELECT 1 FROM podcast_progress pr WHERE pr.player = ?2 AND pr.episode_id = e.id))
                 FROM podcasts p WHERE (?1 = 0 OR p.explicit = 0)
                   AND (?3 = 0 OR EXISTS(SELECT 1 FROM podcast_subs s WHERE s.player = ?2 AND s.podcast_id = p.id))
                 ORDER BY 9 DESC",
            )?;
            st.query_map(rusqlite::params![hide_explicit as i64, player, only_subscribed as i64], |r| {
                let feed_url: String = r.get(6)?;
                let apple_id: Option<String> = r.get(7)?;
                Ok(Show {
                    id: r.get(0)?,
                    key: key_for(apple_id.as_deref(), &feed_url),
                    title: r.get(1)?,
                    author: r.get(2)?,
                    image: r.get(3)?,
                    description: r.get(4)?,
                    explicit: r.get::<_, i64>(5)? != 0,
                    feed_url,
                    latest: r.get(8)?,
                    episodes: r.get(9)?,
                    subscribed: r.get::<_, i64>(10)? != 0,
                    new_episodes: r.get(11)?,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<i64>,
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
                    updated: None,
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
                "SELECT e.id, e.title, e.published, e.duration_ms, e.explicit OR p.explicit, e.description, pr.position_ms, pr.finished, p.title, p.image, pr.updated
                 FROM podcast_progress pr JOIN podcast_episodes e ON e.id = pr.episode_id JOIN podcasts p ON p.id = e.podcast_id
                 WHERE pr.player = ?1 AND pr.finished = 0 AND pr.position_ms > 0
                   AND COALESCE(pr.listened_ms,pr.position_ms) >= ?3 AND (?2 = 0 OR (e.explicit = 0 AND p.explicit = 0))
                 ORDER BY pr.updated DESC LIMIT 20",
            )?;
            st.query_map(rusqlite::params![player, hide_explicit as i64, crate::plugins::radio::CONTINUE_AFTER_MS], |r| {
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
                    updated: r.get(10)?,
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

pub fn episode_description(lib: &Library, id: i64) -> Option<String> {
    lib.db
        .read(|c| c.query_row("SELECT description FROM podcast_episodes WHERE id = ?1", [id], |r| r.get(0)).optional())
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

#[cfg(test)]
mod descriptions {
    use super::plain;

    #[test]
    fn cleans_html() {
        assert_eq!(plain("<![CDATA[<p>Why so fraught?&nbsp;Last week</p><p>It&rsquo;s &#8220;stuff&#x201D; &amp; more</p>]]>", 400, true), "Why so fraught? Last week\n\nIt’s “stuff” & more");
        assert_eq!(plain("&lt;p&gt;One&lt;/p&gt;&lt;p&gt;Two &amp;amp; three&lt;/p&gt;", 400, false), "One Two & three");
        assert_eq!(plain("AT&T & co; 5 &lt 6", 400, false), "AT&T & co; 5 &lt 6");
    }
}

#[cfg(test)]
mod show_names {
    use super::without_show;

    #[test]
    fn strips_the_show() {
        assert_eq!(without_show("Sherlock Holmes Short Stories · A Study in Scarlet", "Sherlock Holmes Short Stories"), "A Study in Scarlet");
        assert_eq!(without_show("The Rest Is History: 412. Napoleon", "The Rest Is History"), "412. Napoleon");
        assert_eq!(without_show("Napoleon | The Rest Is History", "The Rest Is History"), "Napoleon");
        assert_eq!(without_show("Taskmaster The Podcast", "Taskmaster"), "Taskmaster The Podcast");
        assert_eq!(without_show("Desert Island Discs", "Desert Island Discs"), "Desert Island Discs");
        assert_eq!(without_show("Desert Island Discs: ", "Desert Island Discs"), "Desert Island Discs:");
    }
}
