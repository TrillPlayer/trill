//! BBC Sounds: live radio and podcasts (no sign-in, no catch-up).
//!
//! * Station list and "on now" come from the public BBC Sounds API.
//! * Live streams are the BBC's openly published HLS streams, looked up in
//!   the community radio directory (radio-browser.info); ffmpeg turns HLS
//!   into a plain stream the players understand.
//! * Podcasts are the BBC's public RSS feeds (plain MP3 downloads).
//!
//! Live items are queued as `bbc:live:<network id>` and resolved when played.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const RMS: &str = "https://rms.api.bbc.co.uk/v2";

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .timeout(Duration::from_secs(15))
        .build()
        .expect("http client")
}

async fn get_json(url: &str) -> Result<serde_json::Value, String> {
    let r = client().get(url).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("BBC returned {}", r.status()));
    }
    serde_json::from_slice(&r.bytes().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn logo(v: &serde_json::Value) -> Option<String> {
    v.as_str().map(|s| s.replace("{type}", "colour").replace("{size}", "450x450").replace("{format}", "png"))
}

fn image(v: &serde_json::Value) -> Option<String> {
    v.as_str().map(|s| s.replace("{recipe}", "320x320"))
}

#[derive(Serialize, Clone, Debug)]
pub struct Station {
    pub id: String,
    /// The broadcast service's id, which stream addresses use (e.g. Radio 4's
    /// network is `bbc_radio_four`, its service `bbc_radio_fourfm`).
    pub service: String,
    pub title: String,
    /// Programme on now.
    pub on_now: String,
    /// e.g. "06:30 - 09:30"
    pub slot: String,
    pub synopsis: String,
    /// e.g. "46 mins left"
    pub left: String,
    pub logo: Option<String>,
    /// The programme's own artwork.
    pub image: Option<String>,
    /// When the programme started and ends (unix seconds, broadcast time).
    pub started: i64,
    pub ends: i64,
}

static STATIONS: LazyLock<Mutex<Option<(Instant, Vec<Station>)>>> = LazyLock::new(|| Mutex::new(None));

/// A station from the last fetched list, without waiting on the network.
pub fn cached_station(id: &str) -> Option<Station> {
    STATIONS.lock().as_ref()?.1.iter().find(|s| s.id == id).cloned()
}

/// National and local BBC radio stations with what's on now (cached 60 s).
pub async fn stations() -> Result<Vec<Station>, String> {
    if let Some((t, s)) = STATIONS.lock().as_ref() {
        if t.elapsed() < Duration::from_secs(60) {
            return Ok(s.clone());
        }
    }
    let d = get_json(&format!("{RMS}/networks/playable")).await?;
    let list: Vec<Station> = d["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    let id = n["network"]["id"].as_str()?.to_string();
                    let service = n["id"].as_str().unwrap_or(&id).to_string();
                    let s = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
                    let on_now = s(&n["titles"]["primary"]);
                    let title = s(&n["network"]["short_title"]);
                    Some(Station {
                        // Some music-only stations repeat the station name as the "programme".
                        on_now: if on_now == title { String::new() } else { on_now },
                        title: if title.is_empty() { id.clone() } else { title },
                        slot: s(&n["titles"]["secondary"]),
                        synopsis: s(&n["synopses"]["short"]),
                        left: s(&n["progress"]["label"]),
                        logo: logo(&n["network"]["logo_url"]),
                        image: image(&n["image_url"]),
                        // progress.value is seconds elapsed in the programme.
                        service,
                        started: chrono::Utc::now().timestamp() - n["progress"]["value"].as_i64().unwrap_or(0),
                        ends: chrono::Utc::now().timestamp() - n["progress"]["value"].as_i64().unwrap_or(0) + n["duration"]["value"].as_i64().unwrap_or(0),
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    *STATIONS.lock() = Some((Instant::now(), list.clone()));
    Ok(list)
}

#[derive(Serialize, Clone, Debug)]
pub struct Track {
    pub artist: String,
    pub title: String,
    pub image: Option<String>,
    /// Broadcast start and expected end (unix seconds), when known.
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub now_playing: bool,
}

static TRACKS: LazyLock<Mutex<HashMap<String, (Instant, Option<Track>)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The most recent song on a music station (cached 15 s).
pub async fn latest_track(id: &str) -> Option<Track> {
    if let Some((t, v)) = TRACKS.lock().get(id) {
        if t.elapsed() < Duration::from_secs(15) {
            return v.clone();
        }
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let started = stations().await.ok().and_then(|s| s.into_iter().find(|x| x.id == id)).map(|s| s.started);
    let track = get_json(&format!("{RMS}/services/{id}/segments/latest?limit=1")).await.ok().and_then(|d| {
        let s = d["data"].as_array()?.first()?.clone();
        let off = &s["offset"];
        Some(Track {
            artist: s["titles"]["primary"].as_str().unwrap_or("").to_string(),
            title: s["titles"]["secondary"].as_str().unwrap_or("").to_string(),
            image: image(&s["image_url"]),
            start: started.zip(off["start"].as_i64()).map(|(a, b)| a + b),
            end: started.zip(off["end"].as_i64()).map(|(a, b)| a + b),
            now_playing: off["now_playing"].as_bool().unwrap_or(false),
        })
    });
    TRACKS.lock().insert(id.to_string(), (Instant::now(), track.clone()));
    track
}

/// The song on air right now, if the BBC publishes one.
pub async fn now_track(id: &str) -> Option<Track> {
    latest_track(id).await.filter(|t| t.now_playing)
}

/// What a listener hears now on a station, allowing for the stream delay:
/// the song (if one is playing) and the programme.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    pub artist: String,
    pub title: String,
    pub programme: String,
    pub station: String,
    pub image: Option<String>,
    /// When the song started, as heard (unix ms).
    pub song_start_ms: Option<i64>,
    pub synopsis: String,
    /// The programme's span as heard (unix ms).
    pub prog_start_ms: i64,
    pub prog_end_ms: i64,
}

impl Heard {
    /// "Radio 2, The Sara Cox Breakfast Show", or just the station when the
    /// programme is named after it.
    pub fn album(&self) -> String {
        if self.programme.is_empty() || self.programme == self.station { self.station.clone() } else { format!("{}, {}", self.station, self.programme) }
    }
}

/// What's on at `heard_ms`: the moment of the broadcast the listener is
/// hearing now (unix ms, on the BBC's timeline).
pub async fn heard(id: &str, heard_ms: i64) -> Option<Heard> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    // Broadcast time -> the wall-clock time the listener hears it.
    let wall = |b_ms: i64| now_ms - (heard_ms - b_ms);
    let st = stations().await.ok()?.into_iter().find(|x| x.id == id)?;
    let mut h = Heard {
        programme: if st.on_now.is_empty() { st.title.clone() } else { st.on_now.clone() },
        station: st.title.clone(),
        image: st.image.clone().or(st.logo.clone()),
        synopsis: st.synopsis.clone(),
        prog_start_ms: wall(st.started * 1000),
        prog_end_ms: wall(st.ends * 1000),
        ..Default::default()
    };
    if let Some(t) = latest_track(id).await {
        let from = t.start.map(|s| s * 1000);
        // A song still "now playing" may overrun its expected end.
        let to = if t.now_playing { None } else { t.end.map(|e| e * 1000) };
        let on = from.map(|f| heard_ms >= f).unwrap_or(t.now_playing) && to.map(|e| heard_ms < e).unwrap_or(true);
        if on {
            h.artist = t.artist;
            h.title = t.title;
            h.image = t.image.or(h.image);
            h.song_start_ms = from.map(wall);
        }
    }
    Some(h)
}

/// How far the BBC's stream timestamps run ahead of the broadcast, in ms.
/// Tuned by ear from Now Playing ("lyrics early/late"); one household value.
pub fn sync_offset_ms(server: &crate::server::Server) -> i64 {
    server.lib.db.get_setting("radio_sync_ms").and_then(|v| v.parse().ok()).unwrap_or(35_000)
}

static LIVE_URLS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The HLS stream for a BBC network id, e.g. `bbc_radio_two`.
pub async fn live_url(id: &str) -> Result<String, String> {
    if let Some(u) = LIVE_URLS.lock().get(id) {
        return Ok(u.clone());
    }
    let st = stations().await.ok().and_then(|s| s.into_iter().find(|x| x.id == id));
    let name = st.as_ref().map(|x| x.title.clone()).unwrap_or_else(|| id.replace('_', " "));
    let service = st.map(|x| x.service).unwrap_or_else(|| id.to_string());
    let q = format!("BBC {}", name.trim_start_matches("BBC ").trim());
    let r = client()
        .get("https://de1.api.radio-browser.info/json/stations/search")
        .query(&[("name", q.as_str()), ("limit", "40"), ("hidebroken", "true")])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let list: serde_json::Value = serde_json::from_slice(&r.bytes().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let needle = format!("/{service}/");
    let mut best: Option<(i32, String)> = None;
    for s in list.as_array().into_iter().flatten() {
        let Some(u) = s["url_resolved"].as_str().or(s["url"].as_str()) else { continue };
        if !u.contains(&needle) && !u.ends_with(&format!("/{service}.m3u8")) {
            continue;
        }
        // Prefer the worldwide 96k-128k HLS variants (smaller, reliable).
        let score = (u.contains("as-hls-ww-live") as i32) * 4 + (u.contains("96000") as i32) * 2 + (u.contains("norewind") as i32);
        if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
            best = Some((score, u.to_string()));
        }
    }
    let url = best.map(|b| b.1).ok_or_else(|| format!("No stream found for {name}"))?;
    LIVE_URLS.lock().insert(id.to_string(), url.clone());
    Ok(url)
}

#[derive(Serialize, Clone, Debug)]
pub struct Show {
    pub id: String,
    pub title: String,
    pub network: String,
    pub synopsis: String,
    pub image: Option<String>,
}

/// Search BBC shows (podcast candidates).
pub async fn search(q: &str) -> Result<Vec<Show>, String> {
    let url = reqwest::Url::parse_with_params(&format!("{RMS}/experience/inline/search"), &[("q", q)]).map_err(|e| e.to_string())?;
    let d = get_json(url.as_str()).await?;
    let mut out = Vec::new();
    for sec in d["data"].as_array().into_iter().flatten() {
        if sec["id"].as_str() != Some("container_search") {
            continue;
        }
        for it in sec["data"].as_array().into_iter().flatten() {
            let Some(id) = it["id"].as_str() else { continue };
            out.push(Show {
                id: id.to_string(),
                title: it["titles"]["primary"].as_str().unwrap_or("").to_string(),
                network: it["network"]["short_title"].as_str().unwrap_or("").to_string(),
                synopsis: it["synopses"]["short"].as_str().unwrap_or("").to_string(),
                image: image(&it["image_url"]),
            });
        }
    }
    Ok(out)
}

#[derive(Serialize, Clone, Debug)]
pub struct Episode {
    pub title: String,
    pub url: String,
    pub published: String,
    pub duration: String,
    pub description: String,
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let i = s.find(&open)?;
    let rest = &s[i + open.len()..];
    let gt = rest.find('>')?;
    if rest[..gt].ends_with('/') {
        return None;
    }
    let body = &rest[gt + 1..];
    let end = body.find(&format!("</{name}>"))?;
    Some(body[..end].trim())
}

fn attr<'a>(s: &'a str, el: &str, name: &str) -> Option<&'a str> {
    let i = s.find(&format!("<{el}"))?;
    let rest = &s[i..];
    let end = rest.find('>')?;
    let el = &rest[..end];
    let k = format!("{name}=\"");
    let j = el.find(&k)? + k.len();
    let v = &el[j..];
    Some(&v[..v.find('"')?])
}

/// Feed descriptions are often HTML: keep just the text.
fn strip_html(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => { in_tag = false; out.push(' '); }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unescape(s: &str) -> String {
    let s = s.trim().trim_start_matches("<![CDATA[").trim_end_matches("]]>");
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'")
}

/// Parse an RSS podcast feed: (feed title, episodes newest first).
pub fn parse_rss(xml: &str) -> (String, Vec<Episode>) {
    let channel_title = xml.split("<item").next().and_then(|head| tag(head, "title")).map(unescape).unwrap_or_default();
    let mut eps = Vec::new();
    for chunk in xml.split("<item").skip(1) {
        let item = chunk.split("</item>").next().unwrap_or(chunk);
        let Some(url) = attr(item, "enclosure", "url") else { continue };
        eps.push(Episode {
            title: tag(item, "title").map(unescape).unwrap_or_default(),
            url: unescape(url),
            published: tag(item, "pubDate").map(unescape).unwrap_or_default(),
            duration: tag(item, "itunes:duration").map(unescape).unwrap_or_default(),
            description: tag(item, "description").map(|d| strip_html(&unescape(d))).map(|d| d.chars().take(280).collect()).unwrap_or_default(),
        });
    }
    (channel_title, eps)
}

/// Episodes of a BBC programme with a podcast feed.
pub async fn episodes(pid: &str) -> Result<(String, Vec<Episode>), String> {
    if !pid.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("bad programme id".into());
    }
    let r = client().get(format!("https://podcasts.files.bbci.co.uk/{pid}.rss")).send().await.map_err(|e| e.to_string())?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("This programme isn't available as a podcast".into());
    }
    if !r.status().is_success() {
        return Err(format!("BBC returned {}", r.status()));
    }
    Ok(parse_rss(&r.text().await.map_err(|e| e.to_string())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rss() {
        let xml = r#"<rss><channel><title>Desert Island Discs</title>
<item><title>Max Richter &amp; friends</title><pubDate>Fri, 27 Nov 2026</pubDate>
<itunes:duration>2700</itunes:duration><enclosure url="http://example/p1.mp3" length="1" type="audio/mpeg"/></item>
<item><title><![CDATA[Second]]></title><enclosure url="http://example/p2.mp3"/></item></channel></rss>"#;
        let (t, e) = parse_rss(xml);
        assert_eq!(t, "Desert Island Discs");
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].title, "Max Richter & friends");
        assert_eq!(e[0].duration, "2700");
        assert_eq!(e[1].title, "Second");
        assert_eq!(e[1].url, "http://example/p2.mp3");
    }
}
