//! Trill's household catalogue of adopted internet radio stations.

use crate::library::Db;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const PREFIX: &str = "trill:station:";
const SETTINGS: &str = "internet_radio";

#[derive(Clone, Deserialize, Serialize)]
pub struct Station {
    pub id: String,
    pub title: String,
    pub stream: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    directory_id: Option<String>,
    /// What the card shows, kept from the directory when the station is added.
    #[serde(default)]
    pub details: Details,
}

/// A station's logo, country, genres and stream quality.
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Details {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub logo: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country_code: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codec: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bitrate: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub homepage: String,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Details {
    /// Keeps only what's safe and sensible to show.
    fn tidy(self) -> Self {
        let web = |url: String| {
            let url = url.trim();
            let ok = url.len() <= 500 && reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some());
            if ok { url.to_owned() } else { String::new() }
        };
        Details {
            logo: web(self.logo),
            country_code: Some(self.country_code.trim().to_ascii_uppercase())
                .filter(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase())).unwrap_or_default(),
            tags: tags(&self.tags.join(",")),
            codec: self.codec.trim().chars().take(16).collect(),
            bitrate: self.bitrate.min(10_000),
            homepage: web(self.homepage),
        }
    }
}

/// The catalogue as listeners see it, with a playable address for each station.
pub fn listing(station: &Station) -> serde_json::Value {
    let d = &station.details;
    serde_json::json!({
        "id": station.id, "title": station.title, "country": station.country,
        "country_code": d.country_code, "logo": d.logo, "tags": d.tags,
        "codec": d.codec, "bitrate": d.bitrate, "homepage": d.homepage,
        "directory_id": station.directory_id, "url": format!("{PREFIX}{}", station.id),
    })
}

#[derive(Default, Deserialize, Serialize)]
pub struct Catalogue {
    pub enabled: bool,
    pub stations: Vec<Station>,
}

fn load(conn: &rusqlite::Connection) -> rusqlite::Result<Catalogue> {
    let raw: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [SETTINGS], |row| row.get(0),
    ).optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
    })).transpose().map(Option::unwrap_or_default)
}

pub fn catalogue(db: &Db) -> Catalogue {
    db.read(load).unwrap_or_default()
}

pub fn station(db: &Db, id: &str) -> Option<Station> {
    let catalogue = catalogue(db);
    catalogue.stations.into_iter().find(|station| catalogue.enabled && station.id == id)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Edit {
    Enable { enabled: bool },
    Adopt {
        title: String, stream: String, country: Option<String>, directory_id: Option<String>,
        #[serde(flatten)]
        details: Details,
    },
    Remove { id: String },
}

pub fn edit(db: &Db, edit: Edit) -> Result<Catalogue, String> {
    let edit = match edit {
        Edit::Adopt { title, stream, country, directory_id, details } => {
            let title = clean_title(&title);
            let title = title.as_str();
            if title.is_empty() || title.chars().count() > 160 {
                return Err("Enter a station name of up to 160 characters".into());
            }
            let stream = reqwest::Url::parse(stream.trim()).map_err(|_| "Enter a valid stream URL")?;
            if !matches!(stream.scheme(), "http" | "https") || stream.host().is_none()
                || !stream.username().is_empty() || stream.password().is_some()
            {
                return Err("Enter an HTTP or HTTPS stream URL without credentials".into());
            }
            let directory_id = directory_id.filter(|id| id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
            Edit::Adopt { title: title.into(), stream: stream.into(), country, directory_id, details: details.tidy() }
        }
        edit => edit,
    };
    db.write(|conn| {
        let mut catalogue = load(conn)?;
        match edit {
            Edit::Enable { enabled } => catalogue.enabled = enabled,
            Edit::Adopt { title, stream, country, directory_id, details } => {
                if let Some(station) = catalogue.stations.iter_mut().find(|station| {
                    station.stream == stream || (directory_id.is_some() && station.directory_id == directory_id)
                }) {
                    station.stream = stream;
                    if directory_id.is_some() {
                        station.directory_id = directory_id;
                        station.details = details;
                    }
                } else {
                    catalogue.stations.push(Station {
                        id: format!("{:032x}", fastrand::u128(..)),
                        title, stream, country: country.unwrap_or_default().chars().take(80).collect(), directory_id, details,
                    });
                }
            }
            Edit::Remove { id } => catalogue.stations.retain(|station| station.id != id),
        }
        let data = serde_json::to_string(&catalogue).map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, ?2)", (SETTINGS, data))?;
        Ok(catalogue)
    }).map_err(|err| err.to_string())
}

/// A search of the Radio Browser directory, a page at a time.
#[derive(Default)]
pub struct DirectoryQuery {
    pub name: Option<String>,
    pub tag: Option<String>,
    pub country: Option<String>,
    pub language: Option<String>,
    pub codec: Option<String>,
    pub min_bitrate: Option<u32>,
    pub order: Option<String>,
    pub offset: u32,
}

pub const PAGE: u32 = 48;

#[derive(Deserialize)]
struct DirectoryRow {
    stationuuid: String,
    name: String,
    url_resolved: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    countrycode: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate: u32,
    #[serde(default)]
    favicon: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    homepage: String,
}

/// A page of stations: what each card needs, and whether there are more.
pub async fn directory(query: DirectoryQuery) -> Result<serde_json::Value, String> {
    let client = directory_client()?;
    let text = |value: &Option<String>| value.as_deref().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 100).map(str::to_owned);
    let order = match query.order.as_deref() {
        Some("trending") => "clicktrend",
        Some("listened") => "clickcount",
        Some("name") => "name",
        Some("bitrate") => "bitrate",
        _ => "votes",
    };
    // One more than a page says whether there's another page.
    let limit = (PAGE + 1).to_string();
    let next = query.offset.min(5_000) + PAGE;
    let offset = query.offset.min(5_000).to_string();
    let min_bitrate = query.min_bitrate.unwrap_or(0).min(1_000).to_string();
    let mut args: Vec<(&str, String)> = vec![
        ("hidebroken", "true".into()), ("limit", limit), ("offset", offset), ("order", order.into()),
        ("reverse", (order != "name").to_string()), ("bitrateMin", min_bitrate),
        // Above CD quality is a mislabelled stream, which would top "best quality".
        ("bitrateMax", "1411".into()),
    ];
    if let Some(name) = text(&query.name) {
        args.push(("name", name));
    }
    if let Some(tag) = text(&query.tag) {
        args.extend([("tag", tag.to_lowercase()), ("tagExact", "true".into())]);
    }
    if let Some(country) = text(&query.country).filter(|c| c.len() == 2) {
        args.extend([("countrycode", country.to_ascii_uppercase()), ("countrycodeExact", "true".into())]);
    }
    if let Some(language) = text(&query.language) {
        args.extend([("language", language.to_lowercase()), ("languageExact", "true".into())]);
    }
    if let Some(codec) = text(&query.codec) {
        args.extend([("codec", codec), ("codecExact", "true".into())]);
    }
    let args: Vec<(&str, &str)> = args.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut rows: Vec<DirectoryRow> = directory_get(&client, "stations/search", &args).await?;
    let more = rows.len() > PAGE as usize;
    rows.truncate(PAGE as usize);
    // A station is often listed once per stream format: keep its first, best-placed entry.
    let mut seen = std::collections::HashSet::new();
    let stations: Vec<_> = rows.into_iter()
        .filter(|row| row.url_resolved.starts_with("http://") || row.url_resolved.starts_with("https://"))
        .filter(|row| seen.insert((deunicode::deunicode(&clean_title(&row.name)).to_lowercase()
            .chars().filter(|c| c.is_alphanumeric()).collect::<String>(), row.countrycode.to_ascii_uppercase())))
        .map(|row| {
            let details = Details {
                logo: row.favicon, country_code: row.countrycode, tags: tags(&row.tags),
                codec: row.codec, bitrate: row.bitrate, homepage: row.homepage,
            }.tidy();
            let title = clean_title(&row.name);
            serde_json::json!({
                "id": row.stationuuid, "title": if title.is_empty() { row.name.trim().to_owned() } else { title },
                "stream": row.url_resolved, "country": row.country.trim(),
                "country_code": details.country_code, "logo": details.logo, "tags": details.tags,
                "codec": details.codec, "bitrate": details.bitrate, "homepage": details.homepage,
            })
        }).collect();
    Ok(serde_json::json!({"stations": stations, "more": more, "next": next}))
}

/// Genres, countries and languages to filter by, busiest first.
/// They change slowly, so they're kept for six hours.
pub async fn directory_filters() -> Result<serde_json::Value, String> {
    static CACHE: std::sync::OnceLock<parking_lot::Mutex<Option<(std::time::Instant, serde_json::Value)>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((at, value)) = cache.lock().as_ref() && at.elapsed() < std::time::Duration::from_secs(6 * 3600) {
        return Ok(value.clone());
    }
    #[derive(Deserialize)]
    struct Row {
        name: String,
        #[serde(default)]
        iso_3166_1: Option<String>,
        #[serde(default)]
        iso_639: Option<String>,
        #[serde(default)]
        stationcount: u32,
    }
    let client = directory_client()?;
    let busiest = [("hidebroken", "true"), ("order", "stationcount"), ("reverse", "true")];
    let tag_args = [("hidebroken", "true"), ("order", "stationcount"), ("reverse", "true"), ("limit", "1000")];
    let (countries, languages, genres) = tokio::join!(
        directory_get::<Vec<Row>>(&client, "countries", &busiest),
        directory_get::<Vec<Row>>(&client, "languages", &busiest),
        directory_get::<Vec<Row>>(&client, "tags", &tag_args),
    );
    let countries: Vec<_> = countries?.into_iter().filter_map(|row| {
        let code = row.iso_3166_1?.to_ascii_uppercase();
        (code.len() == 2 && row.stationcount > 0).then(|| serde_json::json!({"code": code, "name": row.name, "count": row.stationcount}))
    }).collect();
    let languages: Vec<_> = languages?.into_iter().filter(|row| row.stationcount > 0 && !row.name.trim().is_empty())
        .filter_map(|row| {
            let code = row.iso_639.filter(|code| code.len() == 2)?;
            Some(serde_json::json!({"code": code, "name": row.name, "count": row.stationcount}))
        }).collect();
    // The most-used tags, less the ones that say nothing about the music.
    let genres: Vec<_> = genres.unwrap_or_default().into_iter()
        .filter(|row| is_genre(&row.name)).take(48)
        .map(|row| serde_json::json!({"name": row.name, "count": row.stationcount})).collect();
    let value = serde_json::json!({"genres": genres, "countries": countries, "languages": languages});
    *cache.lock() = Some((std::time::Instant::now(), value.clone()));
    Ok(value)
}

/// Radio Browser's tags mix genres with places, languages and names, so the
/// chips come from this list, busiest first.
const GENRES: &[&str] = &[
    "pop", "rock", "news", "talk", "dance", "oldies", "classical", "jazz", "electronic", "country", "hits",
    "christian", "classic rock", "house", "80s", "90s", "70s", "60s", "chillout", "ambient", "lounge", "blues",
    "soul", "funk", "r&b", "hip hop", "rap", "reggae", "latin", "folk", "metal", "alternative", "indie",
    "punk", "techno", "trance", "disco", "gospel", "sports", "comedy", "world music", "easy listening",
    "smooth jazz", "top 40", "schlager", "salsa", "reggaeton", "k-pop", "j-pop", "soundtrack", "edm",
    "drum and bass", "hard rock", "kids", "public radio", "culture", "religion", "instrumental", "piano",
    "opera", "bollywood", "afrobeats", "lofi", "chill",
];

fn is_genre(tag: &str) -> bool {
    GENRES.contains(&tag.trim().to_lowercase().as_str())
}

/// A station's tags as a short list: lower case, distinct, a handful.
fn tags(raw: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    raw.split(',').map(|tag| tag.trim().to_lowercase())
        .filter(|tag| !tag.is_empty() && tag.chars().count() <= 30 && seen.insert(tag.clone()))
        .take(6).collect()
}

/// Directory names often end in the stream's format ("Jazz FM | MP3",
/// "Radio X (320k AAC)"): the card shows quality separately.
pub fn clean_title(raw: &str) -> String {
    fn is_format(part: &str) -> bool {
        let words: Vec<_> = part.split(|c: char| c.is_whitespace() || c == '/' || c == ',').filter(|w| !w.is_empty()).collect();
        !words.is_empty() && words.iter().all(|word| {
            let word = word.to_lowercase();
            let digits = word.trim_end_matches("kbps").trim_end_matches("kbit/s").trim_end_matches("kbit")
                .trim_end_matches("kb").trim_end_matches('k');
            matches!(word.as_str(), "mp3" | "aac" | "aac+" | "he-aac" | "heaac" | "aacp" | "ogg" | "opus" | "flac" | "hls"
                | "kbps" | "kbit/s" | "hq" | "hd" | "lq" | "stereo" | "mono" | "stream" | "high" | "low" | "quality" | "lossless")
                || (!digits.is_empty() && digits.len() <= 4 && digits.bytes().all(|b| b.is_ascii_digit()))
        })
    }
    let mut title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let trimmed = title.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '|' | '-' | '–' | '·' | ':'));
        let cut = if let Some(inner) = trimmed.strip_suffix(')').or_else(|| trimmed.strip_suffix(']')) {
            inner.rfind(['(', '[']).filter(|&at| is_format(&inner[at + 1..]))
        } else if let Some((at, sep)) = trimmed.char_indices().rev().find(|&(_, c)| matches!(c, '|' | '-' | '–' | '·'))
            && at > 0 && is_format(&trimmed[at + sep.len_utf8()..])
        {
            Some(at)
        } else {
            // A bare last word only goes when it's plainly a codec or a bit rate.
            trimmed.rfind(' ').filter(|&at| {
                let word = trimmed[at + 1..].to_lowercase();
                is_format(&word) && (word.bytes().any(|b| b.is_ascii_digit()) && word.bytes().any(|b| b.is_ascii_alphabetic())
                    || matches!(word.as_str(), "mp3" | "aac" | "aac+" | "he-aac" | "heaac" | "aacp" | "ogg" | "opus" | "flac"))
            })
        };
        match cut {
            Some(at) if !trimmed[..at].trim().is_empty() => title = trimmed[..at].trim_end().to_owned(),
            _ => return trimmed.to_owned(),
        }
    }
}

fn directory_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().user_agent(crate::USER_AGENT)
        .timeout(std::time::Duration::from_secs(8)).build().map_err(|err| err.to_string())
}

async fn directory_get<T: DeserializeOwned>(client: &reqwest::Client, path: &str, args: &[(&str, &str)]) -> Result<T, String> {
    let mut error = String::new();
    for host in ["all.api.radio-browser.info", "de1.api.radio-browser.info"] {
        let result = async {
            let response = client.get(format!("https://{host}/json/{path}"))
                .query(args).send().await.and_then(reqwest::Response::error_for_status)
                .map_err(|err| err.to_string())?;
            let body = response.bytes().await.map_err(|err| err.to_string())?;
            serde_json::from_slice(&body).map_err(|err| err.to_string())
        }.await;
        match result {
            Ok(rows) => return Ok(rows),
            Err(err) => error = err,
        }
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_lose_their_format() {
        assert_eq!(clean_title("Dance Wave! | MP3"), "Dance Wave!");
        assert_eq!(clean_title("Radio Paradise Main Mix (EU) 320k AAC"), "Radio Paradise Main Mix (EU)");
        assert_eq!(clean_title("Jazz FM - 128 kbps"), "Jazz FM");
        assert_eq!(clean_title("SomaFM Groove Salad [AAC 64k]"), "SomaFM Groove Salad");
        assert_eq!(clean_title("  BBC   World Service "), "BBC World Service");
        assert_eq!(clean_title("1LIVE"), "1LIVE");
        assert_eq!(clean_title("Radio 1"), "Radio 1");
        assert_eq!(clean_title("100% Hits"), "100% Hits");
        assert_eq!(clean_title("MP3"), "MP3");
        assert_eq!(clean_title("Heart 80s"), "Heart 80s");
        assert_eq!(clean_title("Radio Stereo"), "Radio Stereo");
        assert_eq!(clean_title("Classic – HQ"), "Classic");
        assert_eq!(clean_title("Hits – Wien"), "Hits – Wien");
    }

    #[test]
    fn genres_skip_filler() {
        assert!(is_genre("jazz"));
        assert!(!is_genre("radio"));
        assert!(is_genre("Smooth Jazz"));
        assert!(!is_genre("usa"));
        assert!(!is_genre("western-europe"));
        assert_eq!(tags("Jazz, jazz,  smooth jazz,,"), vec!["jazz", "smooth jazz"]);
    }
}
