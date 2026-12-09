//! Tours: prewritten guides to an album or an artist, played from the
//! library with writing and photos for each song, shown on Now Playing in
//! place of the lyrics.
//!
//! A tour is one JSON file (`<id>.tour.json`, its photos inside it as
//! `data:` URLs) so it can be shared as it is. Tours also load from a folder
//! (`<id>/tour.json` with its photos beside it), which is easier to write.
//! Some come with Trill; more go in the data folder's `tours`. It's the
//! Tours plugin that turns all of this on and off. See `plugins/tours/README.md`.

use crate::access::Caller;
use crate::library::{Library, TrackId};
use crate::server::Server;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The plugin that switches tours on.
pub const PLUGIN: &str = "tours";
const BUNDLED: &[&[u8]] = &[
    include_bytes!("../plugins/tours/tours/ok-computer.tour.json"),
    include_bytes!("../plugins/tours/tours/britpop.tour.json"),
    include_bytes!("../plugins/tours/tours/beatles-1965-1967.tour.json"),
    include_bytes!("../plugins/tours/tours/bob-dylan-1963-1966.tour.json"),
    include_bytes!("../plugins/tours/tours/springsteen-1975-1984.tour.json"),
    include_bytes!("../plugins/tours/tours/josh-ritter-2001-2007.tour.json"),
];
const SESSIONS_KEY: &str = "tours:sessions";
const MAX_FILE: usize = 40 << 20;
const MAX_IMAGE: usize = 6 << 20;

#[derive(Clone, Deserialize, Serialize)]
struct Image {
    src: String,
    #[serde(default)]
    caption: String,
    /// Who made it, for the credit line.
    #[serde(default)]
    credit: String,
    #[serde(default)]
    licence: String,
    /// Where it came from (its page, with the full licence).
    #[serde(default)]
    link: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Song {
    artist: String,
    title: String,
    /// The album to prefer when the library has the song on several.
    #[serde(default)]
    album: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Quote {
    text: String,
    #[serde(default)]
    by: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Stop {
    song: Song,
    /// The stop's heading.
    #[serde(default)]
    title: String,
    /// Paragraphs, separated by blank lines.
    #[serde(default)]
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quote: Option<Quote>,
    #[serde(default)]
    images: Vec<Image>,
    /// A song from outside the tour's subject (an influence, a sequel).
    #[serde(default)]
    detour: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct Source {
    title: String,
    url: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Doc {
    trill_tour: u32,
    id: String,
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    author: String,
    /// A sentence or two for the list of tours.
    #[serde(default)]
    summary: String,
    /// Shown before the tour starts, and with its first stop.
    #[serde(default)]
    intro: String,
    /// Shown with the last stop, after its own text.
    #[serde(default)]
    outro: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cover: Option<Image>,
    stops: Vec<Stop>,
    #[serde(default)]
    sources: Vec<Source>,
    /// How the writing may be shared.
    #[serde(default)]
    licence: String,
}

struct Tour {
    /// Its images' `src` are their numbers in `images`.
    doc: Doc,
    images: Vec<(&'static str, Bytes)>,
    bundled: bool,
    /// Where an added tour is kept.
    path: Option<PathBuf>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Session {
    tour: String,
    /// (stop number, track) for each song that was queued.
    stops: Vec<(usize, TrackId)>,
    #[serde(skip, default = "Instant::now")]
    started: Instant,
}

struct Tours {
    dir: PathBuf,
    list: RwLock<Vec<Arc<Tour>>>,
    sessions: Mutex<HashMap<String, Session>>,
}

static TOURS: OnceLock<Tours> = OnceLock::new();

fn tours() -> &'static Tours {
    TOURS.get().expect("tours started")
}

pub fn start(server: Arc<Server>) {
    let dir = server.cfg.data_dir.join("tours");
    let sessions: HashMap<String, Session> = server.lib.db.read(|c| {
        use rusqlite::OptionalExtension;
        c.query_row("SELECT value FROM settings WHERE key = ?1", [SESSIONS_KEY], |r| r.get::<_, String>(0)).optional()
    }).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let tours = Tours { list: RwLock::new(load_all(&dir)), dir, sessions: Mutex::new(sessions) };
    let _ = TOURS.set(tours);
    // Look up every stop now, so the first list of tours is as quick as the rest.
    let lib = server.lib.clone();
    tokio::task::spawn_blocking(move || {
        for t in self::tours().list.read().iter() {
            for s in &t.doc.stops {
                find(&lib, &s.song);
            }
        }
    });
    tokio::spawn(watch(server));
}

fn enabled(server: &Server) -> bool {
    server.plugins.get(PLUGIN).is_some_and(|p| p.active())
}

// ------------------------------------------------------------------ files

fn load_all(dir: &std::path::Path) -> Vec<Arc<Tour>> {
    let mut list: Vec<Arc<Tour>> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') { continue; }
            let (file, folder) = if path.is_dir() {
                (path.join("tour.json"), Some(path.clone()))
            } else if name.ends_with(".tour.json") {
                (path.clone(), None)
            } else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&file) else { continue };
            match parse(&bytes, folder.as_deref()) {
                Ok((doc, images)) if !list.iter().any(|t| t.doc.id == doc.id) => {
                    list.push(Arc::new(Tour { doc, images, bundled: false, path: Some(path) }));
                }
                Ok((doc, _)) => tracing::warn!("tour in {}: the id {} is already taken", path.display(), doc.id),
                Err(e) => tracing::warn!("tour in {}: {e}", path.display()),
            }
        }
    }
    // A tour in the data folder replaces one that comes with Trill.
    for bytes in BUNDLED {
        match parse(bytes, None) {
            Ok((doc, images)) if !list.iter().any(|t| t.doc.id == doc.id) => {
                list.push(Arc::new(Tour { doc, images, bundled: true, path: None }));
            }
            Ok(_) => {}
            Err(e) => tracing::error!("bundled tour: {e}"),
        }
    }
    list.sort_by(|a, b| a.doc.title.to_lowercase().cmp(&b.doc.title.to_lowercase()));
    list
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 60 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Read a tour, taking its images out (their `src` become their numbers).
fn parse(bytes: &[u8], folder: Option<&std::path::Path>) -> Result<(Doc, Vec<(&'static str, Bytes)>), String> {
    if bytes.len() > MAX_FILE { return Err("The tour is too large".into()); }
    let mut doc: Doc = serde_json::from_slice(bytes).map_err(|e| format!("Not a tour file: {e}"))?;
    if doc.trill_tour != 1 { return Err("Made for a different version of Trill".into()); }
    if !valid_id(&doc.id) { return Err("A tour's id is lower-case letters, numbers and dashes".into()); }
    if doc.title.trim().is_empty() || doc.stops.is_empty() { return Err("A tour needs a title and at least one song".into()); }
    if doc.stops.len() > 300 { return Err("Too many stops".into()); }
    let mut images = Vec::new();
    let mut take = |image: &mut Image| -> Result<(), String> {
        let data = if let Some(rest) = image.src.strip_prefix("data:") {
            let (_, b64) = rest.split_once(";base64,").ok_or("Images inside a tour are base64 data: URLs")?;
            base64_decode(b64).ok_or("An image isn't valid base64")?
        } else {
            let folder = folder.ok_or("Images in a single-file tour must be inside it")?;
            let name = &image.src;
            if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
                return Err(format!("Image {name}: only a file beside tour.json"));
            }
            std::fs::read(folder.join(name)).map_err(|e| format!("Image {name}: {e}"))?
        };
        if data.len() > MAX_IMAGE { return Err("An image is too large".into()); }
        let mime = sniff(&data).ok_or("Images must be JPEG, PNG or WebP")?;
        image.src = images.len().to_string();
        images.push((mime, Bytes::from(data)));
        Ok(())
    };
    if let Some(cover) = doc.cover.as_mut() { take(cover)?; }
    for stop in &mut doc.stops {
        for image in &mut stop.images { take(image)?; }
    }
    Ok((doc, images))
}

fn sniff(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) { Some("image/jpeg") }
    else if data.starts_with(b"\x89PNG") { Some("image/png") }
    else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" { Some("image/webp") }
    else { None }
}

/// The tour as one file to share, its images inside it.
fn pack(tour: &Tour) -> Vec<u8> {
    let mut doc = tour.doc.clone();
    let inline = |image: &mut Image| {
        if let Some((mime, data)) = image.src.parse::<usize>().ok().and_then(|n| tour.images.get(n)) {
            image.src = format!("data:{mime};base64,{}", base64_encode(data));
        }
    };
    if let Some(cover) = doc.cover.as_mut() { inline(cover); }
    for stop in &mut doc.stops {
        stop.images.iter_mut().for_each(inline);
    }
    serde_json::to_vec_pretty(&doc).unwrap_or_default()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

// ------------------------------------------------------------------ the library

#[derive(Clone)]
struct Found {
    id: TrackId,
    title: String,
    album: String,
    duration: f64,
}

/// The library's copy of a tour's song: by the artist, with the same title,
/// on the album named if there is one, else a studio album, the earliest.
/// Found songs, kept until the library or an artist's aliases change: every
/// list of tours looks up every stop, so this makes it a few map lookups.
static FOUND: Mutex<Option<((u64, u64), HashMap<(String, String, String), Option<Found>>)>> = Mutex::new(None);

fn find(lib: &Library, song: &Song) -> Option<Found> {
    let version = (lib.generation(), crate::library::aliases::version());
    let key = (song.artist.clone(), song.title.clone(), song.album.clone());
    {
        let mut memo = FOUND.lock();
        if memo.as_ref().is_none_or(|(v, _)| *v != version) {
            *memo = Some((version, HashMap::new()));
        }
        if let Some(found) = memo.as_ref().and_then(|(_, m)| m.get(&key)) {
            return found.clone();
        }
    }
    let found = look_up(lib, song);
    if let Some((v, m)) = FOUND.lock().as_mut() && *v == version {
        m.insert(key, found.clone());
    }
    found
}

fn look_up(lib: &Library, song: &Song) -> Option<Found> {
    let artist = crate::library::aliases::artist_named(lib, &song.artist, None)?;
    let want = crate::toplists::norm_title(&song.title);
    let album = crate::toplists::norm_title(&song.album);
    let rows: Vec<(TrackId, String, String, bool, i64, f64)> = lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT t.id, t.title, al.title, al.compilation OR lower(al.title) LIKE '%live%', al.year, t.duration_ms / 1000.0
             FROM tracks t JOIN albums al ON al.id = t.album_id
             WHERE t.kind = 0
               AND t.id IN (SELECT track_id FROM track_artists WHERE artist_id = ?1 AND role = 0
                            UNION SELECT t2.id FROM albums a2 JOIN tracks t2 ON t2.album_id = a2.id WHERE a2.artist_id = ?1)",
        )?;
        st.query_map([artist], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect()
    }).unwrap_or_default();
    rows.into_iter()
        .filter(|r| crate::toplists::norm_title(&r.1) == want)
        .min_by_key(|r| {
            let named = !album.is_empty() && crate::toplists::norm_title(&r.2) == album;
            (!named, r.3, if r.4 == 0 { 9999 } else { r.4 }, r.0)
        })
        .map(|r| Found { id: r.0, title: r.1, album: r.2, duration: r.5 })
}

fn image_view(tour: &Tour, image: &Image) -> Value {
    json!({
        "url": format!("/imageproxy/tours/{}/{}", tour.doc.id, image.src),
        "caption": image.caption, "credit": image.credit, "licence": image.licence, "link": image.link,
    })
}

fn stop_view(tour: &Tour, i: usize, found: Option<&Found>) -> Value {
    let stop = &tour.doc.stops[i];
    json!({
        "n": i, "title": stop.title, "text": stop.text, "quote": stop.quote, "detour": stop.detour,
        "song": stop.song,
        "images": stop.images.iter().map(|im| image_view(tour, im)).collect::<Vec<_>>(),
        "track": found.map(|f| json!({"id": f.id, "title": f.title, "album": f.album, "duration": f.duration})),
    })
}

fn summary_view(tour: &Tour, found: &[Option<Found>]) -> Value {
    let first = found.iter().flatten().next();
    json!({
        "id": tour.doc.id, "title": tour.doc.title, "subtitle": tour.doc.subtitle, "author": tour.doc.author,
        "summary": tour.doc.summary, "bundled": tour.bundled,
        "cover": tour.doc.cover.as_ref().map(|c| image_view(tour, c)),
        "cover_track": first.map(|f| f.id),
        "total": tour.doc.stops.len(), "have": found.iter().flatten().count(),
        "minutes": (found.iter().flatten().map(|f| f.duration).sum::<f64>() / 60.0).round(),
    })
}

fn get_tour(id: &str) -> Option<Arc<Tour>> {
    tours().list.read().iter().find(|t| t.doc.id == id).cloned()
}

// ------------------------------------------------------------------ sessions

fn save_sessions(server: &Server) {
    let encoded = serde_json::to_string(&*tours().sessions.lock()).unwrap_or_default();
    let _ = server.lib.db.write(|c| c.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value=excluded.value",
        [SESSIONS_KEY, &encoded],
    ));
}

fn end(server: &Server, pid: &str) {
    if tours().sessions.lock().remove(pid).is_some() {
        save_sessions(server);
        server.emit(Some(pid), &["tours", "end"]);
    }
}

/// A tour ends when its queue is replaced or cleared.
async fn watch(server: Arc<Server>) {
    let mut bus = server.events.subscribe();
    loop {
        let event = match bus.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        let Some(pid) = event.player else { continue };
        let replaced = event.cmd.first().is_some_and(|c| c == "playlist") && event.cmd.get(1).is_some_and(|c| c == "load" || c == "clear");
        if !replaced { continue; }
        // The tour's own load arrives just after it starts.
        let ours = tours().sessions.lock().get(&pid).is_some_and(|s| s.started.elapsed() < Duration::from_secs(5));
        if !ours { end(&server, &pid); }
    }
}

// ------------------------------------------------------------------ the API

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/tours", get(api_list).post(api_add).layer(axum::extract::DefaultBodyLimit::max(MAX_FILE)))
        .route("/api/tours/now", get(api_now))
        .route("/api/tours/stop", post(api_stop))
        .route("/api/tours/{id}", get(api_tour).delete(api_remove))
        .route("/api/tours/{id}/play", post(api_play))
        .route("/api/tours/{id}/download", get(api_download))
        .route("/api/tours/{id}/images/{n}", get(api_image))
        // Where the phone app lets pages load images from.
        .route("/imageproxy/tours/{id}/{n}", get(api_image))
}

type S = State<Arc<Server>>;

fn fail(status: StatusCode, error: &str) -> Response {
    (status, axum::Json(json!({"error": error}))).into_response()
}

fn off() -> Response {
    fail(StatusCode::NOT_FOUND, "Tours are switched off")
}

async fn api_list(State(server): S) -> Response {
    if !enabled(&server) { return axum::Json(json!({"enabled": false, "tours": []})).into_response(); }
    let list: Vec<Arc<Tour>> = tours().list.read().clone();
    let lib = server.lib.clone();
    let views = tokio::task::spawn_blocking(move || list.iter().map(|t| {
        let found: Vec<_> = t.doc.stops.iter().map(|s| find(&lib, &s.song)).collect();
        summary_view(t, &found)
    }).collect::<Vec<_>>()).await.unwrap_or_default();
    axum::Json(json!({"enabled": true, "tours": views})).into_response()
}

async fn api_tour(State(server): S, Path(id): Path<String>) -> Response {
    if !enabled(&server) { return off(); }
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such tour") };
    let lib = server.lib.clone();
    let view = tokio::task::spawn_blocking(move || {
        let found: Vec<_> = tour.doc.stops.iter().map(|s| find(&lib, &s.song)).collect();
        let mut v = summary_view(&tour, &found);
        v["intro"] = json!(tour.doc.intro);
        v["outro"] = json!(tour.doc.outro);
        v["sources"] = json!(tour.doc.sources);
        v["licence"] = json!(tour.doc.licence);
        v["stops"] = json!((0..tour.doc.stops.len()).map(|i| stop_view(&tour, i, found[i].as_ref())).collect::<Vec<_>>());
        v
    }).await.unwrap_or_default();
    axum::Json(view).into_response()
}

async fn api_image(State(server): S, Path((id, n)): Path<(String, usize)>) -> Response {
    if !enabled(&server) { return off(); }
    let Some((mime, data)) = get_tour(&id).and_then(|t| t.images.get(n).cloned()) else { return StatusCode::NOT_FOUND.into_response() };
    ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=86400")], data).into_response()
}

async fn api_download(State(server): S, Path(id): Path<String>) -> Response {
    if !enabled(&server) { return off(); }
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such tour") };
    let body = tokio::task::spawn_blocking(move || pack(&tour)).await.unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json".to_string()),
      (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{id}.tour.json\""))], body).into_response()
}

#[derive(Deserialize)]
struct PlayRequest {
    player: String,
    /// Start at this stop (or the next one the library has).
    #[serde(default)]
    from: usize,
}

async fn api_play(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>,
    axum::Json(r): axum::Json<PlayRequest>,
) -> Response {
    if !enabled(&server) { return off(); }
    let me: Caller = crate::http::identify_http(&server, addr, &headers, crate::access::Via::Web).await;
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such tour") };
    let lib = server.lib.clone();
    let songs: Vec<Song> = tour.doc.stops.iter().map(|s| s.song.clone()).collect();
    let found: Vec<Option<TrackId>> = tokio::task::spawn_blocking(move || songs.iter().map(|s| find(&lib, s).map(|f| f.id)).collect())
        .await.unwrap_or_default();
    let stops: Vec<(usize, TrackId)> = found.iter().enumerate().filter_map(|(i, t)| t.map(|t| (i, t))).collect();
    if stops.is_empty() { return fail(StatusCode::NOT_FOUND, "The library has none of this tour's songs"); }
    let start = stops.iter().position(|(i, _)| *i >= r.from).unwrap_or(0);
    let ids = stops.iter().map(|(_, t)| t.to_string()).collect::<Vec<_>>().join(",");
    tours().sessions.lock().insert(r.player.clone(), Session { tour: id.clone(), stops: stops.clone(), started: Instant::now() });
    let run = |cmd: Vec<String>| { let (server, me, player) = (server.clone(), me.clone(), r.player.clone()); async move { crate::commands::execute(&server, &me, Some(&player), &cmd).await } };
    // A tour is heard in its order.
    let _ = run(vec!["playlist".into(), "shuffle".into(), "0".into()]).await;
    let loaded = run(vec!["playlistcontrol".into(), "cmd:load".into(), format!("track_id:{ids}"), format!("play_index:{start}")]).await;
    if let Err(e) = loaded {
        tours().sessions.lock().remove(&r.player);
        return fail(StatusCode::BAD_REQUEST, &e);
    }
    save_sessions(&server);
    server.emit(Some(&r.player), &["tours", "start"]);
    server.audit("tour.play", me.user.as_ref(), Some(&r.player), format!("{} from stop {}", tour.doc.title, stops[start].0 + 1));
    axum::Json(json!({"ok": true, "queued": stops.len(), "missing": tour.doc.stops.len() - stops.len()})).into_response()
}

#[derive(Deserialize)]
struct PlayerQuery {
    player: String,
    #[serde(default)]
    track: Option<TrackId>,
}

/// What a player's tour says about the song it's playing.
async fn api_now(State(server): S, Query(q): Query<PlayerQuery>) -> Response {
    if !enabled(&server) { return axum::Json(json!({})).into_response(); }
    let Some(session) = tours().sessions.lock().get(&q.player).cloned() else { return axum::Json(json!({})).into_response() };
    let Some(tour) = get_tour(&session.tour) else { return axum::Json(json!({})).into_response() };
    let here = q.track.and_then(|t| session.stops.iter().position(|(_, id)| *id == t));
    let tour_info = json!({"id": tour.doc.id, "title": tour.doc.title, "subtitle": tour.doc.subtitle, "total": tour.doc.stops.len(),
        "queued": session.stops.len()});
    let Some(k) = here else { return axum::Json(json!({"tour": tour_info})).into_response() };
    let (i, track) = session.stops[k];
    let lib = server.lib.clone();
    let song = tour.doc.stops[i].song.clone();
    let found = tokio::task::spawn_blocking(move || find(&lib, &song)).await.ok().flatten().filter(|f| f.id == track);
    let mut stop = stop_view(&tour, i, found.as_ref());
    if k == 0 && !tour.doc.intro.is_empty() { stop["intro"] = json!(tour.doc.intro); }
    if k + 1 == session.stops.len() && !tour.doc.outro.is_empty() {
        stop["outro"] = json!(tour.doc.outro);
        stop["sources"] = json!(tour.doc.sources);
        stop["licence"] = json!(tour.doc.licence);
    }
    let next = session.stops.get(k + 1).map(|(j, _)| json!({"title": tour.doc.stops[*j].title, "song": tour.doc.stops[*j].song}));
    axum::Json(json!({"tour": tour_info, "stop": stop, "position": k + 1, "next": next})).into_response()
}

#[derive(Deserialize)]
struct StopRequest {
    player: String,
}

async fn api_stop(State(server): S, axum::Json(r): axum::Json<StopRequest>) -> Response {
    end(&server, &r.player);
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_add(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    let me = match crate::http::check_admin(&server, addr, &headers).await { Ok(me) => me, Err(r) => return r };
    if !enabled(&server) { return off(); }
    let (doc, _) = match parse(&body, None) { Ok(t) => t, Err(e) => return fail(StatusCode::BAD_REQUEST, &e) };
    let dir = &tours().dir;
    let path = dir.join(format!("{}.tour.json", doc.id));
    let written = std::fs::create_dir_all(dir).and_then(|_| {
        let part = dir.join(format!(".{}.part", doc.id));
        std::fs::write(&part, &body)?;
        std::fs::rename(&part, &path)
    });
    if let Err(e) = written { return fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()); }
    *tours().list.write() = load_all(dir);
    server.audit("tour.add", me.user.as_ref(), None, doc.title.clone());
    axum::Json(json!({"ok": true, "id": doc.id})).into_response()
}

/// Take away a tour that was added. It goes to the data folder's
/// `.to-be-deleted`, not away for good.
async fn api_remove(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let me = match crate::http::check_admin(&server, addr, &headers).await { Ok(me) => me, Err(r) => return r };
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such tour") };
    let Some(path) = tour.path.clone() else { return fail(StatusCode::BAD_REQUEST, "Tours that come with Trill can't be removed") };
    let bin = server.cfg.data_dir.join(".to-be-deleted").join("tours");
    let moved = std::fs::create_dir_all(&bin).and_then(|_| {
        let name = format!("{}-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"), path.file_name().and_then(|n| n.to_str()).unwrap_or("tour"));
        std::fs::rename(&path, bin.join(name))
    });
    if let Err(e) = moved { return fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()); }
    *tours().list.write() = load_all(&tours().dir);
    server.audit("tour.remove", me.user.as_ref(), None, tour.doc.title.clone());
    axum::Json(json!({"ok": true})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0, 255, 128, 7]] {
            assert_eq!(base64_decode(&base64_encode(data)).as_deref(), Some(data));
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
    }

    #[test]
    fn bundled_tours_parse() {
        for bytes in BUNDLED {
            let (doc, images) = parse(bytes, None).expect("bundled tour");
            assert!(!images.is_empty() && !doc.stops.is_empty());
        }
    }
}
