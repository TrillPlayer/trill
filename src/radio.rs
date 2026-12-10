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
    Adopt { title: String, stream: String, country: Option<String>, directory_id: Option<String> },
    Remove { id: String },
}

pub fn edit(db: &Db, edit: Edit) -> Result<Catalogue, String> {
    let edit = match edit {
        Edit::Adopt { title, stream, country, directory_id } => {
            let title = title.trim();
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
            Edit::Adopt { title: title.into(), stream: stream.into(), country, directory_id }
        }
        edit => edit,
    };
    db.write(|conn| {
        let mut catalogue = load(conn)?;
        match edit {
            Edit::Enable { enabled } => catalogue.enabled = enabled,
            Edit::Adopt { title, stream, country, directory_id } => {
                if let Some(station) = catalogue.stations.iter_mut().find(|station| {
                    station.stream == stream || (directory_id.is_some() && station.directory_id == directory_id)
                }) {
                    station.stream = stream;
                    if directory_id.is_some() {
                        station.directory_id = directory_id;
                    }
                } else {
                    catalogue.stations.push(Station {
                        id: format!("{:032x}", fastrand::u128(..)),
                        title, stream, country: country.unwrap_or_default().chars().take(80).collect(), directory_id,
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

#[derive(Deserialize)]
pub struct DirectoryQuery {
    name: Option<String>,
    country: Option<String>,
    language: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct DirectoryStation {
    #[serde(rename(deserialize = "stationuuid"))]
    id: String,
    #[serde(rename(deserialize = "name"))]
    title: String,
    #[serde(rename(deserialize = "url_resolved"))]
    stream: String,
    country: String,
    codec: String,
    bitrate: u32,
    #[serde(default)]
    favicon: String,
    #[serde(default, skip_serializing)]
    votes: i64,
}

pub async fn directory(query: DirectoryQuery) -> Result<Vec<DirectoryStation>, String> {
    let client = directory_client()?;
    let mut args = vec![("hidebroken", "true"), ("limit", "30"), ("order", "votes"), ("reverse", "true")];
    if let Some(name) = query.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(("name", name));
    }
    if let Some(country) = query.country.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(("countrycode", country));
    }
    let languages: std::collections::BTreeSet<_> = query.language.as_deref().unwrap_or("")
        .split(',').map(str::trim).filter(|s| !s.is_empty() && s.len() <= 64).collect();
    if languages.is_empty() {
        return directory_get(&client, "stations/search", &args).await;
    }
    let searches = languages.into_iter().take(12).map(|language| {
        let client = &client;
        let mut args = args.clone();
        args.push(("language", language));
        async move { directory_get::<Vec<DirectoryStation>>(client, "stations/search", &args).await }
    });
    let mut stations = Vec::new();
    let mut errors = Vec::new();
    let mut succeeded = false;
    for result in futures_util::future::join_all(searches).await {
        match result {
            Ok(rows) => {
                succeeded = true;
                stations.extend(rows);
            }
            Err(error) => errors.push(error),
        }
    }
    if !succeeded {
        return Err(errors.join(", "));
    }
    stations.sort_by_key(|row| std::cmp::Reverse(row.votes));
    let mut seen = std::collections::HashSet::new();
    stations.retain(|row| seen.insert(row.id.clone()));
    stations.truncate(60);
    Ok(stations)
}

#[derive(Deserialize, Serialize)]
pub struct DirectoryOption {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    iso_639: Option<String>,
}

pub async fn directory_filters() -> Result<serde_json::Value, String> {
    let client = directory_client()?;
    let args = [("hidebroken", "true")];
    let (countries, languages) = tokio::join!(
        directory_get::<Vec<DirectoryOption>>(&client, "countrycodes", &args),
        directory_get::<Vec<DirectoryOption>>(&client, "languages", &args),
    );
    let mut languages = languages?;
    languages.retain(|row| row.iso_639.as_ref().is_some_and(|code| code.len() == 2));
    Ok(serde_json::json!({"countries": countries?, "languages": languages}))
}

fn directory_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().user_agent(crate::USER_AGENT)
        .timeout(std::time::Duration::from_secs(5)).build().map_err(|err| err.to_string())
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
            Ok(stations) => return Ok(stations),
            Err(err) => error = err,
        }
    }
    Err(error)
}
