//! Spotify Web API catalogue access. Credentials and tokens stay in the host.

use super::Plugin;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Deserialize, PartialEq, Eq)]
struct Credentials {
    client_id: String,
    client_secret: String,
    market: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

struct Token {
    credentials: Credentials,
    value: String,
    expires: Instant,
}

pub struct Catalogue {
    path: Option<PathBuf>,
    pub paired: Arc<super::paired::Pairing>,
    token: tokio::sync::Mutex<Option<Token>>,
    client: reqwest::Client,
}

impl Catalogue {
    pub fn load(data: &std::path::Path) -> Self {
        let path = std::env::var_os("TRILL_SPOTIFY_CATALOGUE_FILE")
            .map(PathBuf::from)
            .or_else(|| {
                let config = std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|p| !p.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| std::env::home_dir().map(|home| home.join(".config")))?;
                Some(config.join("trill/spotify.toml"))
            });
        Self {
            path,
            paired: super::paired::Pairing::new(data),
            token: tokio::sync::Mutex::new(None),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()
                .expect("Spotify HTTP client"),
        }
    }

    pub fn configured(&self) -> bool {
        self.paired.configured() || self.credentials().is_some()
    }

    fn credentials(&self) -> Option<Credentials> {
        let path = self.path.as_ref()?;
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(4097)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > 4096 {
            return None;
        }
        // Parse errors can include the secret. The HTTP handler only reports whether setup is valid.
        let c = toml::from_str::<Credentials>(&text).ok()?;
        (!c.client_id.is_empty()
            && !c.client_secret.is_empty()
            && c.market.len() == 2
            && c.market.bytes().all(|b| b.is_ascii_uppercase()))
        .then_some(c)
    }

    async fn token(&self, credentials: &Credentials) -> Result<String, String> {
        let mut cached = self.token.lock().await;
        if let Some(token) = cached
            .as_ref()
            .filter(|t| t.credentials == *credentials && t.expires > Instant::now())
        {
            return Ok(token.value.clone());
        }
        let response = self
            .client
            .post("https://accounts.spotify.com/api/token")
            .basic_auth(&credentials.client_id, Some(&credentials.client_secret))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body("grant_type=client_credentials")
            .send()
            .await
            .map_err(|_| "Spotify sign-in service is unavailable")?;
        if !response.status().is_success() {
            return Err("Spotify refused the catalogue app credentials".into());
        }
        let token: TokenResponse = serde_json::from_value(read_json(response, 16 * 1024).await?)
            .map_err(|_| "Spotify sent an invalid access token")?;
        let value = token.access_token;
        *cached = Some(Token {
            credentials: credentials.clone(),
            value: value.clone(),
            expires: Instant::now()
                + Duration::from_secs(token.expires_in.saturating_sub(30).min(86400)),
        });
        Ok(value)
    }

    pub async fn search(
        &self,
        plugin: &Arc<Plugin>,
        generation: u64,
        term: &str,
    ) -> Result<Vec<Value>, String> {
        let term = term.trim();
        if !(2..=240).contains(&term.len()) {
            return Ok(vec![]);
        }
        if !plugin.authorized(generation, "queue_metadata") {
            return Err("Spotify is disabled".into());
        }
        let rows = if self.paired.configured() {
            self.paired.search(&self.client, term).await?
        } else {
            self.web_search(plugin, generation, term).await?
        };
        let items = plugin
            .call_with_grant(
                "queue_metadata",
                json!({"operation":"catalogue","items":rows}),
            )
            .await?;
        let mut items: Vec<Value> =
            serde_json::from_value(items).map_err(|_| "Invalid Spotify catalogue results")?;
        for item in &mut items {
            plugin.filter_artwork(item, "image");
        }
        Ok(items)
    }

    async fn web_search(
        &self,
        plugin: &Arc<Plugin>,
        generation: u64,
        term: &str,
    ) -> Result<Vec<Value>, String> {
        let credentials = self
            .credentials()
            .ok_or("Pair Spotify for search in the plugin settings")?;
        let term = term.trim();
        if !(2..=240).contains(&term.len()) {
            return Ok(vec![]);
        }
        if !plugin.authorized(generation, "queue_metadata") {
            return Err("Spotify is disabled".into());
        }
        let token = self.token(&credentials).await?;
        if !plugin.authorized(generation, "queue_metadata") {
            return Err("Spotify is disabled".into());
        }
        let response = self
            .client
            .get("https://api.spotify.com/v1/search")
            .bearer_auth(token)
            .query(&[
                ("q", term),
                ("market", &credentials.market),
                ("type", "track,album"),
                ("limit", "6"),
            ])
            .send()
            .await
            .map_err(|_| "Spotify catalogue is unavailable")?;
        match response.status().as_u16() {
            401 => {
                *self.token.lock().await = None;
                return Err("Spotify catalogue authorization expired. Try again".into());
            }
            403 => return Err("Spotify denied catalogue access for this app".into()),
            429 => return Err("Spotify catalogue search is temporarily rate limited".into()),
            200 => {}
            _ => return Err("Spotify catalogue search is unavailable".into()),
        }
        let raw = read_json(response, 512 * 1024).await?;
        let rows: Vec<_> = ["tracks", "albums"]
            .into_iter()
            .flat_map(|kind| {
                raw[kind]["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(6)
                    .map(move |row| {
                        let album = if kind == "albums" { row } else { &row["album"] };
                        let image = album["images"].as_array().and_then(|images| images.first());
                        let artists: Vec<_> = row["artists"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .take(4)
                            .map(|artist| short(&artist["name"], 140))
                            .collect();
                        json!({"uri": short(&row["uri"], 45), "title": short(&row["name"], 200),
                    "artists": artists, "album": short(&album["name"], 200),
                    "image": image.and_then(|image| short(&image["url"], 200)),
                    "duration_ms": row["duration_ms"], "explicit": row["explicit"]})
                    })
            })
            .collect();
        Ok(rows)
    }
}

fn short(value: &Value, cap: usize) -> Option<&str> {
    value.as_str().filter(|text| text.len() <= cap)
}

pub(super) async fn read_json(response: reqwest::Response, limit: usize) -> Result<Value, String> {
    serde_json::from_slice(&read_body(response, limit).await?)
        .map_err(|_| "Spotify returned invalid data".into())
}

pub(super) async fn read_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read the Spotify response")?
    {
        if body.len() + chunk.len() > limit {
            return Err("The Spotify response was too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
