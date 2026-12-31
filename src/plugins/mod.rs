//! Bundled plugin catalogue and the host contract for media providers.

mod commands;
mod runtime;
pub mod tracks;
pub(crate) mod radio;
mod bbc;
pub(crate) mod rss;

pub use commands::dispatch;

use crate::library::Db;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Semaphore, watch};

const API: u32 = 1;
const BBC_MANIFEST: &str = include_str!("../../plugins/bbc/manifest.json");
const BBC_BINARY: &[u8] = include_bytes!("../../plugins/bbc/bbc.wasm");
const BBC_ICON: &[u8] = include_bytes!("../../plugins/bbc/icon.png");
pub const APPLE_PODCASTS: &str = "apple-podcasts";
const APPLE_MANIFEST: &str = include_str!("../../plugins/apple-podcasts/manifest.json");
const APPLE_BINARY: &[u8] = include_bytes!("../../plugins/apple-podcasts/apple-podcasts.wasm");
const APPLE_ICON: &[u8] = include_bytes!("../../web/icons/podcasts.png");
const LRCLIB_MANIFEST: &str = include_str!("../../plugins/lrclib/manifest.json");
const LRCLIB_BINARY: &[u8] = include_bytes!("../../plugins/lrclib/lrclib.wasm");
const LRCLIB_ICON: &[u8] = include_bytes!("../../plugins/lrclib/icon.png");

/// Kinds of data a data provider can supply, with the names people see.
pub const DATA_KINDS: &[(&str, &str)] = &[
    ("lyrics", "Lyrics"),
    ("genres", "Genres"),
    ("artwork", "Covers"),
    ("top_tracks", "Top tracks"),
    ("best_tracks", "Best-known tracks of all time"),
    ("album_popularity", "How popular each song on an album is"),
    ("related_artists", "Similar artists"),
    ("artist_albums", "Artists' records (albums, EPs, singles)"),
    ("artist_search", "Finding artists the library doesn't have, in search"),
    ("artist_bio", "Artist and author introductions"),
    ("artist_photo", "Artist photos"),
    ("album_info", "Album introductions"),
    ("album_details", "Album facts and credits (label, release date, producers, players)"),
    ("series_info", "Book series introductions"),
    ("work_info", "Classical work introductions"),
    ("catalogue", "Editions and age recommendations, for importing"),
];

/// Who is asked first for each kind, on a new install or when a kind is new.
fn default_order(kind: &str) -> &'static [&'static str] {
    match kind {
        "lyrics" => &["lrclib"],
        "genres" => &["musicbrainz", "discogs", "deezer"],
        "album_details" => &["discogs", "musicbrainz"],
        "artwork" => &["apple-catalogue", "musicbrainz"],
        "top_tracks" | "album_popularity" => &["deezer"],
        "best_tracks" => &["openopus", "listenbrainz"],
        "related_artists" | "artist_albums" | "artist_search" => &["deezer"],
        "artist_bio" => &["wikipedia"],
        "artist_photo" | "album_info" | "series_info" | "work_info" => &["wikipedia"],
        "catalogue" => &["apple-catalogue"],
        _ => &[],
    }
}

macro_rules! bundled {
    ($dir:literal, $file:literal) => {
        (include_str!(concat!("../../plugins/", $dir, "/manifest.json")),
         include_bytes!(concat!("../../plugins/", $dir, "/", $file)) as &[u8],
         include_bytes!(concat!("../../plugins/", $dir, "/icon.png")) as &'static [u8])
    };
}

/// Data providers that come with Trill, on from the start (they replace
/// lookups Trill made itself).
fn bundled_providers() -> [(&'static str, &'static [u8], &'static [u8]); 7] {
    [
        bundled!("musicbrainz", "musicbrainz.wasm"),
        bundled!("apple-catalogue", "apple-catalogue.wasm"),
        bundled!("wikipedia", "wikipedia.wasm"),
        bundled!("deezer", "deezer.wasm"),
        bundled!("discogs", "discogs.wasm"),
        bundled!("openopus", "openopus.wasm"),
        bundled!("listenbrainz", "listenbrainz.wasm"),
    ]
}

#[derive(Deserialize)]
struct Permission {
    id: String,
    name: String,
    description: String,
}

#[derive(Deserialize, Serialize)]
pub struct Navigation {
    pub label: String,
    pub short_label: String,
    pub search_label: String,
    #[serde(default)]
    pub national_label: String,
    #[serde(default)]
    pub local_label: String,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub recorded: bool,
    #[serde(default)]
    pub rss: bool,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Settings {
    pub stations: bool,
    pub timing: bool,
}

/// A setting a plugin asks for (shown in Settings → Plugins).
#[derive(Clone, Deserialize, Serialize)]
pub struct Field {
    pub id: String,
    pub label: String,
    /// "text", "secret" (never sent back to the browser), "number", "toggle" or "choice".
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default: Value,
    /// For "choice": [value, label] pairs.
    #[serde(default)]
    pub choices: Vec<(String, String)>,
    /// A key built into Trill (`build.rs`) used while the field is empty.
    #[serde(default, skip_serializing)]
    pub builtin: Option<String>,
    /// Sent with every request when set, as this header ("Authorization:
    /// Token {}"; `{}` is the value).
    #[serde(default, skip_serializing)]
    pub header: Option<String>,
    /// Which of the plugin's hosts get that header (all when empty).
    #[serde(default, skip_serializing)]
    pub header_hosts: Vec<String>,
}

/// The value of a key built into Trill, if this build has it.
pub(crate) fn built_in_key(name: &str) -> Option<&'static str> {
    env!("TRILL_BUILT_IN_KEYS").split(';').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v)
}

#[derive(Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    version: String,
    api: u32,
    publisher: String,
    description: String,
    pub source_prefix: Option<String>,
    permissions: Vec<Permission>,
    pub navigation: Option<Navigation>,
    pub(super) http_hosts: Vec<String>,
    /// Of `http_hosts`, those allowed to be on the home network (private
    /// addresses). Everything else must resolve to a public address.
    #[serde(default)]
    pub lan_hosts: Vec<String>,
    #[serde(default)]
    media_hosts: Vec<String>,
    #[serde(default)]
    stream_hosts: Vec<String>,
    #[serde(default)]
    pub settings: Settings,
    /// Data providers: the kinds of data this plugin supplies (`DATA_KINDS`).
    #[serde(default)]
    pub provides: Vec<String>,
    /// What the provider's service learns from each lookup, for people deciding whether to trust it.
    #[serde(default)]
    pub sends: String,
    #[serde(default)]
    pub fields: Vec<Field>,
    /// The service's rate limit: Trill waits this long between requests.
    #[serde(default)]
    request_gap_ms: u64,
    /// Buttons this plugin adds to places in Trill's interface.
    #[serde(default)]
    pub actions: Vec<ActionDef>,
    /// Plays songs on demand (`plugin:<id>:track:<key>` sources), fetched
    /// with its `fetch` operation from `stream_hosts` (see `tracks`).
    #[serde(default)]
    pub tracks: bool,
    /// Where people can see one of those songs, with `{id}` for its key.
    #[serde(default)]
    track_page: Option<String>,
    /// Loaded from the data folder's `plugins` (not bundled with Trill).
    #[serde(skip)]
    pub local: bool,
}

/// Places in the interface plugins can add actions to, and what each
/// action is told about the item (its `context`).
pub const ACTION_PLACES: &[(&str, &str)] = &[
    ("top_track.missing", "An artist's top track that isn't in the library: artist, title, album"),
    ("related_artist.missing", "A similar artist who isn't in the library: artist"),
    ("album.missing", "One of an artist's records that isn't in the library: artist, album, year"),
    ("artist", "An artist's page: artist, artist_id"),
    ("album", "An album's page: artist, album, album_id, year"),
    ("book", "An audiobook's page: author, title, album_id, year"),
    ("search.empty", "A search that found nothing: query"),
];

/// A button a plugin adds to one or more places. Its form's defaults can
/// use the item's context, as in `"{artist} {album}"`; the person can change
/// the values before the plugin is asked to act.
#[derive(Clone, Deserialize, Serialize)]
pub struct ActionDef {
    pub id: String,
    pub places: Vec<String>,
    pub label: String,
    /// A plain icon name: "download", "add", "search", "send" or "star".
    #[serde(default)]
    pub icon: String,
    /// The form's heading and its button's label.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub submit: String,
    #[serde(default)]
    pub form: Vec<Field>,
    /// Only admins see and use it (the default).
    #[serde(default = "yes")]
    pub admin_only: bool,
    /// Plays what it finds: the action answers with `tracks` (songs from
    /// this plugin's `tracks` sources), and the first plays now.
    #[serde(default)]
    pub plays: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Installation {
    installed: bool,
    enabled: bool,
    grants: BTreeSet<String>,
    hidden: BTreeSet<String>,
    station_defaults_set: bool,
    timing_ms: Option<i64>,
    /// Values for the manifest's `fields`.
    values: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Change {
    Install,
    Enable {
        grants: BTreeSet<String>,
    },
    Disable,
    Remove,
    Settings {
        hidden: Option<Vec<String>>,
        timing_ms: Option<i64>,
        /// Field values; a secret sent as null is left as it is, "" clears it.
        #[serde(default)]
        values: Option<serde_json::Map<String, Value>>,
    },
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Broadcast {
    pub artist: String,
    pub title: String,
    pub programme: String,
    pub station: String,
    pub image: Option<String>,
    pub song_start_ms: Option<i64>,
    pub synopsis: String,
    pub prog_start_ms: i64,
    pub prog_end_ms: i64,
}

impl Broadcast {
    pub fn album(&self) -> String {
        if self.programme.is_empty() || self.programme == self.station {
            self.station.clone()
        } else {
            format!("{}, {}", self.station, self.programme)
        }
    }
}

pub struct Plugin {
    pub manifest: Manifest,
    pub icon: &'static [u8],
    runtime: Result<runtime::Runtime, String>,
    stream_client: Result<reqwest::Client, String>,
    state: Mutex<Installation>,
    revision: watch::Sender<u64>,
    calls: Semaphore,
    stations: Mutex<HashMap<String, Value>>,
    /// The plugin's last station list and when it came: it is worked out
    /// from a reply the plugin caches for a minute, so asking again within
    /// half that gives the same answer.
    listed: Mutex<Option<(std::time::Instant, Value)>>,
    bbc_session: Option<bbc::Account>,
    bbc_episode_images: Mutex<HashMap<String, bbc::EpisodeArt>>,
    /// A data provider's most recent failure (cleared by a success), for Settings.
    last_error: Mutex<Option<(String, i64)>>,
}

fn key(id: &str) -> String {
    format!("plugin:{id}")
}

impl Plugin {
    fn load(
        db: &Db,
        manifest: Manifest,
        wasm: &[u8],
        icon: &'static [u8],
        initial: Installation,
        bbc_session: Option<std::path::PathBuf>,
    ) -> Self {
        let saved: rusqlite::Result<Option<String>> = db.read(|conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [key(&manifest.id)],
                |row| row.get(0),
            )
            .optional()
        });
        let state = match saved {
            Ok(Some(data)) => serde_json::from_str(&data).unwrap_or_default(),
            Ok(None) => {
                // Record the first-boot state so later changes to a plugin's
                // defaults don't change existing installs.
                match Self::save(db, &manifest.id, &initial) {
                    Ok(()) => initial,
                    Err(error) => {
                        tracing::error!(%error, "initialising plugin settings");
                        Installation::default()
                    }
                }
            }
            Err(error) => {
                tracing::error!(%error, "reading plugin settings");
                Installation::default()
            }
        };
        let runtime = if manifest.api == API {
            runtime::Runtime::new(wasm, manifest.request_gap_ms, manifest.lan_hosts.iter().filter(|h| manifest.http_hosts.contains(h)).cloned().collect())
        } else {
            Err("Plugin requires a different API version".into())
        };
        if let Err(error) = &runtime {
            tracing::error!(plugin = manifest.id, %error, "plugin could not load");
        }
        let stream_client = runtime::stream_client(manifest.stream_hosts.clone());
        let bbc_episode_images = if manifest.navigation.as_ref().is_some_and(|nav| nav.recorded) {
            bbc::load_episode_images(db, &manifest.id)
        } else {
            HashMap::new()
        };
        Self {
            manifest,
            icon,
            runtime,
            stream_client,
            state: Mutex::new(state),
            revision: watch::channel(0).0,
            calls: Semaphore::new(16),
            stations: Mutex::new(HashMap::new()),
            listed: Mutex::new(None),
            bbc_session: bbc_session.map(bbc::Account::new),
            bbc_episode_images: Mutex::new(bbc_episode_images),
            last_error: Mutex::new(None),
        }
    }

    fn save(db: &Db, id: &str, state: &Installation) -> Result<(), String> {
        let encoded = serde_json::to_string(state).map_err(|e| e.to_string())?;
        db.write(|conn| conn.execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value=excluded.value",
            params![key(id), encoded],
        )).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn ready(&self, state: &Installation) -> bool {
        state.installed
            && state.enabled
            && self.runtime.is_ok()
            && self
                .manifest
                .permissions
                .iter()
                .all(|p| state.grants.contains(&p.id))
    }

    pub fn active(&self) -> bool {
        self.ready(&self.state.lock())
    }

    pub(super) fn authorized(&self, generation: u64, grant: &str) -> bool {
        let state = self.state.lock();
        self.ready(&state) && state.grants.contains(grant) && *self.revision.borrow() == generation
    }

    pub fn overview(&self) -> Value {
        let state = self.state.lock();
        let permissions: Vec<_> = self.manifest.permissions.iter().map(|p| json!({
            "id": p.id, "name": p.name, "description": p.description, "granted": state.grants.contains(&p.id),
        })).collect();
        json!({
            "id": self.manifest.id, "name": self.manifest.name, "publisher": self.manifest.publisher,
            "description": self.manifest.description, "version": self.manifest.version,
            "installed": state.installed, "active": self.ready(&state), "permissions": permissions,
            "error": self.runtime.as_ref().err(), "settings": self.manifest.settings,
            "timing_ms": state.timing_ms.unwrap_or(35_000), "navigation": self.manifest.navigation,
            "source_prefix": self.manifest.source_prefix,
            "bbc_authenticated": self.bbc_session.as_ref().is_some_and(bbc::Account::connected),
            "provides": self.manifest.provides, "sends": self.manifest.sends,
            "local": self.manifest.local, "actions": self.manifest.actions, "lan_hosts": self.manifest.lan_hosts,
            "last_error": self.last_error.lock().as_ref().map(|(e, at)| json!({"error": e, "at": at})),
            "fields": self.manifest.fields.iter().map(|f| {
                let mut field = json!(f);
                let value = state.values.get(&f.id);
                if f.kind == "secret" {
                    field["set"] = json!(value.and_then(Value::as_str).is_some_and(|s| !s.is_empty()));
                    field["built_in"] = json!(f.builtin.as_deref().and_then(built_in_key).is_some());
                } else {
                    field["value"] = value.cloned().unwrap_or_else(|| f.default.clone());
                }
                field
            }).collect::<Vec<_>>(),
        })
    }

    /// The field values a call is given (defaults filled in, secrets included).
    fn values(&self) -> Value {
        let state = self.state.lock();
        Value::Object(self.manifest.fields.iter().map(|f| {
            let value = state.values.get(&f.id).filter(|v| v.as_str() != Some("")).cloned()
                .or_else(|| f.builtin.as_deref().and_then(built_in_key).map(|k| json!(k)));
            (f.id.clone(), value.unwrap_or_else(|| f.default.clone()))
        }).collect())
    }

    /// Headers the plugin's fields ask to be sent ("Authorization: Token …").
    fn auth_headers(&self, url: &reqwest::Url) -> Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
        let values = self.values();
        let host = url.host_str().unwrap_or_default();
        self.manifest.fields.iter().filter(|f| f.header_hosts.is_empty() || f.header_hosts.iter().any(|h| h == host)).filter_map(|f| {
            let (name, value) = f.header.as_deref()?.split_once(':')?;
            let given = values[&f.id].as_str().map(str::trim).filter(|v| !v.is_empty())?;
            let mut value = reqwest::header::HeaderValue::from_str(&value.trim().replace("{}", given)).ok()?;
            value.set_sensitive(true);
            Some((reqwest::header::HeaderName::from_bytes(name.trim().as_bytes()).ok()?, value))
        }).collect()
    }

    pub fn provides(&self, kind: &str) -> bool {
        self.manifest.provides.iter().any(|k| k == kind)
    }

    /// Ask this data provider for one kind of data. `Ok(None)`: it has nothing.
    pub async fn provide(self: &Arc<Self>, kind: &str, mut input: Value) -> Result<Option<Value>, String> {
        if !self.provides(kind) {
            return Err(format!("{} doesn't provide {kind}", self.manifest.name));
        }
        input["operation"] = json!(kind);
        input["settings"] = self.values();
        match self.call(input).await {
            Ok(value) => {
                *self.last_error.lock() = None;
                Ok((!value.is_null()).then_some(value))
            }
            Err(error) => {
                if self.active() {
                    *self.last_error.lock() = Some((error.clone(), chrono::Utc::now().timestamp()));
                }
                Err(error)
            }
        }
    }

    pub fn change(&self, db: &Db, change: Change) -> Result<(), String> {
        *self.last_error.lock() = None;
        let mut current = self.state.lock();
        let mut next = current.clone();
        let access_changed = !matches!(change, Change::Settings { .. });
        match change {
            Change::Install => {
                next.installed = true;
            }
            Change::Enable { grants } => {
                if !next.installed {
                    return Err("Install the plugin first".into());
                }
                if !self
                    .manifest
                    .permissions
                    .iter()
                    .all(|permission| grants.contains(&permission.id))
                    || grants.len() != self.manifest.permissions.len()
                {
                    return Err("Review and grant the requested permissions before enabling".into());
                }
                self.runtime.as_ref().map_err(Clone::clone)?;
                next.grants = grants;
                next.enabled = true;
            }
            Change::Disable => {
                next.enabled = false;
                next.grants.clear();
            }
            Change::Remove => {
                next.installed = false;
                next.enabled = false;
                next.grants.clear();
            }
            Change::Settings { hidden, timing_ms, values } => {
                if !next.installed {
                    return Err("Install the plugin first".into());
                }
                for (id, value) in values.into_iter().flatten() {
                    let field = self.manifest.fields.iter().find(|f| f.id == id).ok_or_else(|| format!("Unknown setting {id}"))?;
                    let ok = match field.kind.as_str() {
                        "secret" if value.is_null() => continue,
                        "text" | "secret" => value.as_str().is_some_and(|s| s.len() <= 2000),
                        "number" => value.is_number(),
                        "toggle" => value.is_boolean(),
                        "choice" => value.as_str().is_some_and(|s| field.choices.iter().any(|(v, _)| v == s)),
                        _ => false,
                    };
                    if !ok {
                        return Err(format!("Invalid value for {}", field.label));
                    }
                    let value = match value.as_str() {
                        Some(s) => json!(s.trim()),
                        None => value,
                    };
                    next.values.insert(id, value);
                }
                if let Some(hidden) = hidden {
                    if !self.manifest.settings.stations
                        || hidden.len() > 512
                        || hidden.iter().any(|id| {
                            id.len() > 120
                                || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                        })
                    {
                        return Err("Invalid hidden station list".into());
                    }
                    next.hidden = hidden.into_iter().collect();
                    next.station_defaults_set = true;
                }
                if let Some(offset) = timing_ms {
                    if !self.manifest.settings.timing || !(-120_000..=120_000).contains(&offset) {
                        return Err("Timing adjustment must be between −120 and 120 seconds".into());
                    }
                    next.timing_ms = Some(offset);
                }
            }
        }
        Self::save(db, &self.manifest.id, &next)?;
        *current = next;
        if access_changed {
            self.revision.send_modify(|n| *n = n.wrapping_add(1));
            if !self.ready(&current) {
                self.stations.lock().clear();
            }
        }
        Ok(())
    }

    pub fn timing_ms(&self) -> i64 {
        self.state.lock().timing_ms.unwrap_or(35_000)
    }

    pub fn live_id<'a>(&self, source: &'a str) -> Option<&'a str> {
        source.strip_prefix(self.manifest.source_prefix.as_deref()?)
    }

    pub fn provides_live(&self) -> bool {
        self.manifest.navigation.as_ref().is_some_and(|nav| nav.live)
    }

    pub fn provides_recorded(&self) -> bool {
        self.manifest.navigation.as_ref().is_some_and(|nav| nav.recorded)
    }

    pub fn recorded_source(&self, source: &str) -> bool {
        self.provides_recorded() && self.owns(source) && self.live_id(source).is_none()
    }

    /// The web page for one of this plugin's songs.
    pub fn track_page(&self, source: &str) -> Option<String> {
        let page = self.manifest.track_page.as_deref().filter(|p| p.starts_with("https://"))?;
        let key = source.strip_prefix(&tracks::prefix(&self.manifest.id))?;
        Some(page.replace("{id}", &percent_encoding::utf8_percent_encode(key, percent_encoding::NON_ALPHANUMERIC).to_string()))
    }

    fn episode_prefix(&self) -> String {
        format!("plugin:{}:episode:", self.manifest.id)
    }

    pub fn owns(&self, source: &str) -> bool {
        self.manifest.tracks && source.starts_with(&tracks::prefix(&self.manifest.id))
            || self.manifest.navigation.is_some()
            && (self.live_id(source).is_some() || source.starts_with(&self.episode_prefix())
                || self.manifest.id == APPLE_PODCASTS && crate::podcasts::episode_id(source).is_some()
                || self.manifest.id == "bbc" && source.strip_prefix(bbc::CATCHUP).is_some_and(bbc::valid_pid))
    }

    pub fn stream_allowed(&self, url: &str) -> bool {
        runtime::allowed_url(url, &self.manifest.stream_hosts).is_some()
    }

    pub fn stream_client(&self) -> Result<&reqwest::Client, String> {
        self.stream_client.as_ref().map_err(Clone::clone)
    }

    pub async fn resolve(self: &Arc<Self>, source: &str) -> Result<String, String> {
        if !self.active() {
            return Err(format!("{} is disabled", self.manifest.name));
        }
        if self.manifest.id == "bbc" && let Some(pid) = source.strip_prefix(bbc::CATCHUP).filter(|pid| bbc::valid_pid(pid)) {
            let value = self.call(json!({"operation":"catchup", "id":pid})).await?;
            return runtime::allowed_url(value.as_str().unwrap_or(""), &self.manifest.stream_hosts)
                .map(String::from).ok_or_else(|| "BBC returned an unapproved catch-up stream".into());
        }
        if let Some(id) = self.live_id(source) {
            let mut resolved = self.call(json!({"operation": "resolve", "id": id})).await?;
            let url = resolved["urls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find_map(|url| {
                    runtime::allowed_url(url, &self.manifest.stream_hosts)
                        .filter(|u| u.path().ends_with(".m3u8"))
                })
                .ok_or("No approved live stream was found")?;
            if let Some(lookup) = resolved
                .get_mut("station")
                .filter(|value| value.is_object())
            {
                self.filter_artwork(lookup, "logo");
                self.filter_artwork(lookup, "image");
                self.stations.lock().insert(id.to_owned(), lookup.take());
            }
            return Ok(url.into());
        }
        let prefix = self.episode_prefix();
        let encoded = source
            .strip_prefix(&prefix)
            .ok_or("Unknown plugin source")?;
        let url = percent_encoding::percent_decode_str(encoded)
            .decode_utf8()
            .map_err(|_| "Invalid episode address")?;
        runtime::allowed_url(&url, &self.manifest.stream_hosts)
            .map(String::from)
            .ok_or_else(|| "Unapproved episode address".into())
    }

    pub fn media_url(&self, value: &Value) -> Option<reqwest::Url> {
        runtime::allowed_url(value.as_str()?, &self.manifest.media_hosts)
    }

    fn filter_artwork(&self, value: &mut Value, field: &str) {
        if self.media_url(&value[field]).is_none()
            && let Some(object) = value.as_object_mut()
        {
            object.insert(field.to_string(), Value::Null);
        }
    }

    pub async fn stations(self: &Arc<Self>, all: bool) -> Result<Vec<Value>, String> {
        let recent = self.listed.lock().as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(30)).map(|(_, v)| v.clone());
        let listed = match recent {
            Some(v) => v,
            None => {
                let v = self.call(json!({"operation": "stations"})).await?;
                *self.listed.lock() = Some((std::time::Instant::now(), v.clone()));
                v
            }
        };
        let mut list: Vec<Value> =
            serde_json::from_value(listed).map_err(|_| "Invalid station list")?;
        let state = self.state.lock();
        if !self.ready(&state) {
            return Err(format!("{} is disabled", self.manifest.name));
        }
        let mut stations = self.stations.lock();
        stations.clear();
        for row in &mut list {
            self.filter_artwork(row, "logo");
            self.filter_artwork(row, "image");
            if let Some(id) = row["id"].as_str().map(str::to_string) {
                row["hidden"] = json!(state.hidden.contains(&id));
                row["server_selected"] = json!(
                    row["hidden"] != true && (state.station_defaults_set || !state.hidden.is_empty()
                        || row["default"].as_bool().unwrap_or(true))
                );
                stations.insert(id, row.clone());
            }
        }
        if !all {
            list.retain(|v| v["server_selected"] == true);
        }
        Ok(list)
    }

    pub fn cached_station(&self, id: &str) -> Option<Value> {
        if !self.active() {
            return None;
        }
        self.stations.lock().get(id).cloned()
    }

    pub async fn track(self: &Arc<Self>, id: &str) -> Option<Value> {
        let mut value = self
            .call(json!({"operation": "track", "id": id}))
            .await
            .ok()?;
        self.filter_artwork(&mut value, "image");
        (!value.is_null()).then_some(value)
    }

    pub async fn heard(self: &Arc<Self>, id: &str, heard_ms: i64) -> Option<Broadcast> {
        let mut value = self
            .call(json!({"operation": "heard", "id": id, "heard_ms": heard_ms}))
            .await
            .ok()?;
        self.filter_artwork(&mut value, "image");
        serde_json::from_value(value).ok()
    }

    async fn shows(self: &Arc<Self>, query: &str) -> Result<Vec<Value>, String> {
        let data = self
            .call(json!({"operation": "search", "query": query}))
            .await?;
        let mut shows: Vec<Value> =
            serde_json::from_value(data).map_err(|_| "Invalid plugin search response")?;
        for show in &mut shows {
            self.filter_artwork(show, "image");
        }
        Ok(shows)
    }

    async fn programme_shelves(self: &Arc<Self>) -> Result<Vec<Value>, String> {
        let data = self.call(json!({"operation": "browse"})).await?;
        let mut shelves: Vec<Value> = serde_json::from_value(data).map_err(|_| "Invalid programme catalogue")?;
        for shelf in &mut shelves {
            for show in shelf["shows"].as_array_mut().into_iter().flatten() {
                self.filter_artwork(show, "image");
            }
        }
        Ok(shelves)
    }

    fn episode_source(&self, url: &str) -> Option<String> {
        let url = runtime::allowed_url(url, &self.manifest.stream_hosts)?;
        let encoded = percent_encoding::utf8_percent_encode(url.as_str(), percent_encoding::NON_ALPHANUMERIC);
        Some(format!("{}{encoded}", self.episode_prefix()))
    }

    async fn episodes(self: &Arc<Self>, db: &Db, id: &str) -> Result<(String, Vec<Value>), String> {
        let answer = self
            .call(json!({"operation": "episodes", "id": id}))
            .await?;
        let title = answer["title"].as_str().unwrap_or_default().to_string();
        let mut episodes: Vec<Value> = answer["episodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let mut item = item.clone();
                item["url"] = json!(self.episode_source(item["url"].as_str()?)?);
                Some(item)
            })
            .collect();
        if self.provides_recorded() {
            let needs_fallback = episodes.iter().any(|episode| self.media_url(&episode["image"]).is_none());
            let mut fallback = self.media_url(&answer["image"]).map(String::from);
            if fallback.is_none() && needs_fallback {
                fallback = self.bbc_programme_art(id).await;
            }
            for episode in &mut episodes {
                episode["programme_image"] = json!(fallback);
                episode["show"] = json!(title);
            }
            self.remember_bbc_episode_art(db, &mut episodes);
        }
        for episode in &mut episodes {
            if let Some(t) = episode["title"].as_str() {
                episode["title"] = json!(crate::podcasts::without_show(t, &title));
            }
        }
        Ok((title, episodes))
    }

    /// Carry out one of this plugin's actions on an item. The plugin replies
    /// with `{"message": "..."}` for the person who asked.
    /// Run an action; its whole answer (`message`, and `tracks` for one that plays).
    pub async fn act(self: &Arc<Self>, action: &str, context: Value, values: Value) -> Result<Value, String> {
        if !self.manifest.actions.iter().any(|a| a.id == action) {
            return Err(format!("{} has no action called {action}", self.manifest.name));
        }
        let reply = self.call(json!({"operation": "action", "action": action, "context": context, "values": values, "settings": self.values()})).await;
        match reply {
            Ok(v) => {
                *self.last_error.lock() = None;
                Ok(v)
            }
            Err(e) => {
                *self.last_error.lock() = Some((e.clone(), chrono::Utc::now().timestamp()));
                Err(e)
            }
        }
    }

    async fn call(self: &Arc<Self>, input: Value) -> Result<Value, String> {
        self.call_with_grant("network", input).await
    }

    async fn call_with_grant(self: &Arc<Self>, grant: &str, mut input: Value) -> Result<Value, String> {
        let generation = *self.revision.borrow();
        if !self.authorized(generation, grant) {
            return Err(format!("{} is disabled", self.manifest.name));
        }
        let plugin = self.clone();
        let permit = tokio::time::timeout(Duration::from_secs(5), self.calls.acquire())
            .await
            .map_err(|_| "The plugin is busy")?
            .map_err(|_| "The plugin is unavailable")?;
        input["now_ms"] = json!(chrono::Utc::now().timestamp_millis());
        let result = tokio::task::spawn_blocking(move || {
            runtime::Runtime::invoke(plugin, generation, input)
        })
        .await
        .map_err(|_| "The plugin stopped unexpectedly")?;
        drop(permit);
        if !self.authorized(generation, grant) {
            return Err(format!("{} is disabled", self.manifest.name));
        }
        result
    }
}

/// Which data providers Trill asks, in what order, for each kind of data.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct DataSettings {
    /// Off: no data provider is asked anything (what Trill already has still shows).
    pub online: bool,
    /// Kind -> provider ids, first asked first. A provider not listed is never asked.
    pub order: std::collections::BTreeMap<String, Vec<String>>,
    /// Where downloaded lyrics for library songs go: "sidecar" or "database".
    pub lyrics_storage: String,
    /// Look up the charts of every artist and album in the library in the
    /// background, rather than when someone opens their page.
    pub charts_ahead: bool,
}

impl Default for DataSettings {
    fn default() -> Self {
        Self { online: true, order: Default::default(), lyrics_storage: "sidecar".into(), charts_ahead: false }
    }
}

const DATA_KEY: &str = "data_providers";

pub struct Catalogue {
    plugins: Vec<Arc<Plugin>>,
    data: Mutex<DataSettings>,
}

impl Catalogue {
    pub fn recorded_resume(&self, lib: &crate::library::Library, listener: &str, url: &str) -> u32 {
        if let Some(id) = crate::podcasts::episode_id(url) {
            crate::podcasts::resume_ms(lib, listener, id)
        } else if self.source(url).is_some_and(|plugin| plugin.recorded_source(url)) {
            radio::resume_ms(&lib.db, listener, url)
        } else {
            0
        }
    }

    pub fn load(db: &Db, data: &std::path::Path, lyrics_fetch: bool) -> Self {
        let manifest: Manifest =
            serde_json::from_str(BBC_MANIFEST).expect("checked BBC plugin manifest");
        let apple: Manifest = serde_json::from_str(APPLE_MANIFEST).expect("checked Apple Podcasts manifest");
        // Podcasts work out of the box: Apple's directory starts enabled.
        let apple_default = Installation {
            installed: true, enabled: true,
            grants: apple.permissions.iter().map(|p| p.id.clone()).collect(),
            ..Installation::default()
        };
        let lrclib: Manifest = serde_json::from_str(LRCLIB_MANIFEST).expect("checked LRCLIB manifest");
        // Bundled data providers start on, as the lookups they replace were.
        let on = |m: &Manifest| Installation {
            installed: true, enabled: true,
            grants: m.permissions.iter().map(|p| p.id.clone()).collect(),
            ..Installation::default()
        };
        let lrclib_default = if lyrics_fetch { on(&lrclib) } else { Installation { installed: true, ..Installation::default() } };
        let mut plugins = vec![
            Arc::new(Plugin::load(db, manifest, BBC_BINARY, BBC_ICON, Installation::default(), Some(data.join("bbc-sounds.session")))),
            Arc::new(Plugin::load(db, apple, APPLE_BINARY, APPLE_ICON, apple_default, None)),
            Arc::new(Plugin::load(db, lrclib, LRCLIB_BINARY, LRCLIB_ICON, lrclib_default, None)),
        ];
        // Tours are Trill's own; the plugin is only their switch (its module is empty).
        let (manifest, binary, icon) = bundled!("tours", "tours.wasm");
        let tours: Manifest = serde_json::from_str(manifest).expect("checked Tours manifest");
        let tours_default = on(&tours);
        plugins.push(Arc::new(Plugin::load(db, tours, binary, icon, tours_default, None)));
        for (manifest, binary, icon) in bundled_providers() {
            let manifest: Manifest = serde_json::from_str(manifest).expect("checked bundled manifest");
            let initial = on(&manifest);
            plugins.push(Arc::new(Plugin::load(db, manifest, binary, icon, initial, None)));
        }
        // Private plugins: data/plugins/<id>/ with manifest.json, <id>.wasm
        // and icon.png. They start installed but off.
        if let Ok(dirs) = std::fs::read_dir(data.join("plugins")) {
            for dir in dirs.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                let Ok(text) = std::fs::read_to_string(dir.join("manifest.json")) else { continue };
                let mut manifest: Manifest = match serde_json::from_str(&text) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::warn!("plugin in {}: bad manifest.json: {e}", dir.display());
                        continue;
                    }
                };
                if plugins.iter().any(|p| p.manifest.id == manifest.id) {
                    tracing::warn!("plugin in {}: the id {} is already taken", dir.display(), manifest.id);
                    continue;
                }
                let Ok(wasm) = std::fs::read(dir.join(format!("{}.wasm", manifest.id))) else {
                    tracing::warn!("plugin in {}: no {}.wasm", dir.display(), manifest.id);
                    continue;
                };
                let icon: &'static [u8] = std::fs::read(dir.join("icon.png")).map(|b| &*Box::leak(b.into_boxed_slice())).unwrap_or(LRCLIB_ICON);
                manifest.local = true;
                tracing::info!("loaded private plugin {} from {}", manifest.id, dir.display());
                plugins.push(Arc::new(Plugin::load(db, manifest, &wasm, icon, Installation { installed: true, ..Installation::default() }, None)));
            }
        }
        let saved: Option<DataSettings> = db.read(|c| {
            c.query_row("SELECT value FROM settings WHERE key = ?1", [DATA_KEY], |r| r.get::<_, String>(0)).optional()
        }).ok().flatten().and_then(|s| serde_json::from_str(&s).ok());
        let mut data = saved.clone().unwrap_or_default();
        // Providers that are no longer bundled drop out of the orders.
        let mut dropped = false;
        for ids in data.order.values_mut() {
            let before = ids.len();
            ids.retain(|id| plugins.iter().any(|p| &p.manifest.id == id));
            dropped |= ids.len() != before;
        }
        // A kind Trill didn't know before gets its bundled providers. A kind
        // already set up is left alone: a new provider never joins by itself.
        for (kind, _) in DATA_KINDS {
            data.order.entry(kind.to_string()).or_insert_with(|| {
                default_order(kind).iter().filter(|id| plugins.iter().any(|p| p.manifest.id == **id)).map(|id| id.to_string()).collect()
            });
        }
        if (dropped || saved.as_ref().is_none_or(|s| s.order.len() != data.order.len()))
            && let Ok(encoded) = serde_json::to_string(&data)
        {
            let _ = db.write(|c| c.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, ?2)", params![DATA_KEY, encoded]));
        }
        Self { plugins, data: Mutex::new(data) }
    }

    /// The actions active plugins add to `place`.
    pub fn actions(&self, place: &str, admin: bool) -> Vec<Value> {
        self.plugins.iter().filter(|p| p.active()).flat_map(|p| {
            p.manifest.actions.iter().filter(move |a| a.places.iter().any(|x| x == place) && (admin || !a.admin_only))
                .map(move |a| json!({"plugin": p.manifest.id, "plugin_name": p.manifest.name, "id": a.id, "label": a.label,
                    "icon": a.icon, "title": a.title, "submit": a.submit, "form": a.form, "plays": a.plays}))
        }).collect()
    }

    pub fn get(&self, id: &str) -> Option<&Arc<Plugin>> {
        self.plugins.iter().find(|plugin| plugin.manifest.id == id)
    }

    pub fn source(&self, source: &str) -> Option<&Arc<Plugin>> {
        self.plugins.iter().find(|plugin| plugin.owns(source))
    }

    pub fn data_settings(&self) -> DataSettings {
        self.data.lock().clone()
    }

    pub fn set_data_settings(&self, db: &Db, mut next: DataSettings) -> Result<(), String> {
        if !matches!(next.lyrics_storage.as_str(), "sidecar" | "database") {
            return Err("Lyrics are saved next to the music or in the lyrics database".into());
        }
        for (kind, ids) in &mut next.order {
            if !DATA_KINDS.iter().any(|(k, _)| k == kind) {
                return Err(format!("Unknown kind of data: {kind}"));
            }
            let mut seen = BTreeSet::new();
            ids.retain(|id| seen.insert(id.clone()));
            if let Some(id) = ids.iter().find(|id| !self.get(id).is_some_and(|p| p.provides(kind))) {
                return Err(format!("{id} doesn't provide {kind}"));
            }
        }
        let encoded = serde_json::to_string(&next).map_err(|e| e.to_string())?;
        db.write(|c| c.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, ?2)", params![DATA_KEY, encoded]))
            .map_err(|e| e.to_string())?;
        *self.data.lock() = next;
        Ok(())
    }

    /// Ask the providers for `kind` in the chosen order; the first answer wins.
    /// Returns the provider's id with its answer.
    pub async fn provide(&self, kind: &str, input: Value) -> Option<(String, Value)> {
        let data = self.data_settings();
        if !data.online {
            return None;
        }
        for id in data.order.get(kind).into_iter().flatten() {
            let Some(plugin) = self.get(id) else { continue };
            if !plugin.active() {
                continue;
            }
            match plugin.provide(kind, input.clone()).await {
                Ok(Some(value)) => return Some((plugin.manifest.name.clone(), value)),
                Ok(None) => {}
                Err(error) => tracing::debug!("{id}: no {kind}: {error}"),
            }
        }
        None
    }

    /// One answer put together from every provider for `kind`: each field
    /// comes from the first provider in the chosen order that has it, so a
    /// lower provider fills in what a higher one lacks but never overrides
    /// it. `sources` names the provider behind each field, and `urls` each
    /// provider's page for the item.
    pub async fn provide_merged(&self, kind: &str, input: Value) -> Option<Value> {
        let mut merged = serde_json::Map::new();
        let (mut sources, mut urls) = (serde_json::Map::new(), serde_json::Map::new());
        for (name, answer) in self.provide_all(kind, input).await {
            let Value::Object(fields) = answer else { continue };
            for (key, value) in fields {
                let empty = value.is_null() || value.as_str() == Some("") || value.as_array().is_some_and(Vec::is_empty);
                if empty {
                    continue;
                }
                if key == "url" {
                    urls.entry(name.clone()).or_insert(value);
                } else if !merged.contains_key(&key) {
                    sources.insert(key.clone(), json!(name));
                    merged.insert(key, value);
                }
            }
        }
        if merged.is_empty() {
            return None;
        }
        merged.insert("sources".into(), Value::Object(sources));
        merged.insert("urls".into(), Value::Object(urls));
        Some(Value::Object(merged))
    }

    /// Every provider's answer for `kind`, in order (for choosing by hand,
    /// such as covers). Returns (provider name, answer) pairs.
    pub async fn provide_all(&self, kind: &str, input: Value) -> Vec<(String, Value)> {
        let data = self.data_settings();
        if !data.online {
            return Vec::new();
        }
        // Asked all at once; answers keep the chosen order.
        let asks = data.order.get(kind).into_iter().flatten().filter_map(|id| self.get(id).filter(|p| p.active()).map(|p| (id, p))).map(|(id, plugin)| {
            let input = input.clone();
            async move {
                match plugin.provide(kind, input).await {
                    Ok(Some(value)) => Some((plugin.manifest.name.clone(), value)),
                    Ok(None) => None,
                    Err(error) => {
                        tracing::debug!("{id}: no {kind}: {error}");
                        None
                    }
                }
            }
        });
        futures_util::future::join_all(asks).await.into_iter().flatten().collect()
    }

    /// Whether some data provider is allowed to have Trill download from this URL.
    pub fn media_allowed(&self, url: &str) -> bool {
        self.plugins.iter().any(|p| !p.manifest.media_hosts.is_empty() && runtime::allowed_url(url, &p.manifest.media_hosts).is_some())
    }

    /// Anyone who could answer for `kind` right now.
    pub fn can_provide(&self, kind: &str) -> bool {
        let data = self.data.lock();
        data.online && data.order.get(kind).into_iter().flatten().any(|id| self.get(id).is_some_and(|p| p.active()))
    }

    pub fn navigation(&self) -> impl Iterator<Item = (&Arc<Plugin>, &Navigation)> {
        self.plugins.iter().filter_map(|plugin| {
            let nav = plugin.manifest.navigation.as_ref()?;
            plugin.active().then_some((plugin, nav))
        })
    }

    pub fn overview(&self) -> Vec<Value> {
        self.plugins.iter().map(|plugin| plugin.overview()).collect()
    }
}

// Legacy references are retained in saved queues. New providers use a
// role-qualified URL namespace, independent of their actual network address.
pub fn is_source(url: &str) -> bool {
    url.starts_with("plugin:") || url.starts_with("bbc:live:")
}

// ------------------------------------------------------------------ asking from anywhere

static SERVER: std::sync::OnceLock<std::sync::Weak<crate::server::Server>> = std::sync::OnceLock::new();

/// Let the rest of Trill ask the data providers (set once at startup).
pub fn install(server: &Arc<crate::server::Server>) {
    let _ = SERVER.set(Arc::downgrade(server));
}

/// Ask the data providers for `kind`: (provider name, answer) from the first that has one.
pub async fn ask(kind: &str, input: Value) -> Option<(String, Value)> {
    let server = SERVER.get()?.upgrade()?;
    server.plugins.provide(kind, input).await
}

/// Every provider's answer for `kind` put together field by field, the
/// chosen order deciding which wins (see `Plugins::provide_merged`).
pub async fn ask_merged(kind: &str, input: Value) -> Option<Value> {
    let server = SERVER.get()?.upgrade()?;
    server.plugins.provide_merged(kind, input).await
}

/// The providers Trill would ask for `kind`, in order (for callers that
/// judge each answer themselves and move on when it isn't good enough).
pub fn providers(kind: &str) -> Vec<Arc<Plugin>> {
    let Some(server) = SERVER.get().and_then(|s| s.upgrade()) else { return Vec::new() };
    let data = server.plugins.data_settings();
    if !data.online {
        return Vec::new();
    }
    data.order.get(kind).into_iter().flatten().filter_map(|id| server.plugins.get(id).filter(|p| p.active()).cloned()).collect()
}

/// Whether a provider of any of `kinds` has failed (busy, offline) since `at`
/// (Unix seconds), so an answer from then may be missing something.
pub fn failed_since(kinds: &[&str], at: i64) -> bool {
    kinds.iter().flat_map(|k| providers(k)).any(|p| p.last_error.lock().as_ref().is_some_and(|(_, when)| *when >= at))
}

/// How long the busiest provider of any of `kinds` still asked to be left alone.
pub fn resting(kinds: &[&str]) -> Option<std::time::Duration> {
    kinds.iter().flat_map(|k| providers(k)).flat_map(|p| p.manifest.http_hosts.clone()).filter_map(|h| runtime::resting(&h)).max()
}

/// Whether the library's charts are looked up ahead of time.
pub fn charts_ahead() -> bool {
    SERVER.get().and_then(|s| s.upgrade()).is_some_and(|s| {
        let data = s.plugins.data_settings();
        data.online && data.charts_ahead
    })
}

/// Every provider's answer for `kind`, in the chosen order.
pub async fn ask_all(kind: &str, input: Value) -> Vec<(String, Value)> {
    let Some(server) = SERVER.get().and_then(|s| s.upgrade()) else { return Vec::new() };
    server.plugins.provide_all(kind, input).await
}

pub fn media_allowed(url: &str) -> bool {
    SERVER.get().and_then(|s| s.upgrade()).is_some_and(|s| s.plugins.media_allowed(url))
}
