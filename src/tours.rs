//! Listening Guides. Keep the original Tours plugin id, routes and event names
//! so installed clients, settings and hand-written guides keep working.
//! Each entry points at a whole album or one song. Only a player's session
//! expands the entries to track ids. See plugins/tours/README.md.

mod import;
pub use import::import_guide;

use crate::access::Caller;
use crate::library::{AlbumId, Library, TrackId};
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
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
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
const MAX_IMAGES: usize = 25 << 20;
const MAX_ENTRIES: usize = 1000;
type Pictures = Vec<(&'static str, Bytes)>;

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
struct Recording {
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
#[serde(rename_all = "lowercase")]
enum Item {
    Song(Recording),
    Album(Recording),
}

impl Item {
    fn recording(&self) -> &Recording {
        match self {
            Self::Album(m) | Self::Song(m) => m,
        }
    }

    fn album(&self) -> bool { matches!(self, Self::Album(_)) }
}

#[derive(Clone, Deserialize, Serialize)]
struct Stop {
    #[serde(flatten)]
    item: Item,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rank: Option<u32>,
    #[serde(default)]
    section: String,
    /// Release details such as the label and year.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    subtitle: String,
    #[serde(default)]
    url: String,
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
    #[serde(alias = "trill_tour")]
    trill_guide: u32,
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
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    section_intros: HashMap<String, String>,
    /// Shown with the last stop, after its own text.
    #[serde(default)]
    outro: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cover: Option<Image>,
    #[serde(alias = "entries")]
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
    images: Pictures,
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
    legacy: PathBuf,
    editing: Mutex<()>,
    list: RwLock<Vec<Arc<Tour>>>,
    sessions: Mutex<HashMap<String, Session>>,
}

static TOURS: OnceLock<Tours> = OnceLock::new();
/// Counts changes to the list of guides.
static LIST_VERSION: AtomicU64 = AtomicU64::new(0);

/// The list of guides changed: albums' links to them are out of date.
fn list_changed(server: &Server) {
    LIST_VERSION.fetch_add(1, Ordering::Relaxed);
    server.emit(None, &["tours", "list"]);
}

fn tours() -> &'static Tours {
    TOURS.get().expect("tours started")
}

pub fn start(server: Arc<Server>) {
    let dir = server.cfg.data_dir.join("guides");
    let legacy = server.cfg.data_dir.join("tours");
    let sessions: HashMap<String, Session> = server.lib.db.read(|c| {
        use rusqlite::OptionalExtension;
        c.query_row("SELECT value FROM settings WHERE key = ?1", [SESSIONS_KEY], |r| r.get::<_, String>(0)).optional()
    }).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let tours = Tours { list: RwLock::new(load_all(&dir, &legacy)), dir, legacy, editing: Mutex::new(()), sessions: Mutex::new(sessions) };
    let _ = TOURS.set(tours);
    // Look up every stop now, so the first list of tours is as quick as the rest.
    let lib = server.lib.clone();
    tokio::task::spawn_blocking(move || {
        for t in self::tours().list.read().iter() {
            for s in &t.doc.stops {
                find(&lib, &s.item);
            }
        }
    });
    tokio::spawn(watch(server));
}

fn enabled(server: &Server) -> bool {
    server.plugins.get(PLUGIN).is_some_and(|p| p.active())
}

// ------------------------------------------------------------------ files

fn load_all(dir: &std::path::Path, legacy: &std::path::Path) -> Vec<Arc<Tour>> {
    let mut list: Vec<Arc<Tour>> = Vec::new();
    for dir in [dir, legacy] {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || path.is_symlink() { continue; }
            let (file, folder) = if path.is_dir() {
                let guide = path.join("guide.json");
                (if guide.exists() { guide } else { path.join("tour.json") }, Some(path.clone()))
            } else if name.ends_with(".tour.json") || name.ends_with(".guide.json") {
                (path.clone(), None)
            } else {
                continue;
            };
            if file.is_symlink() || !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE as u64) { continue; }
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

fn validate(doc: &Doc) -> Result<(), String> {
    if doc.trill_guide != 1 { return Err("Unsupported guide version".into()); }
    if !valid_id(&doc.id) { return Err("Use lowercase letters, numbers and dashes for the guide id".into()); }
    if doc.title.trim().is_empty() || doc.stops.is_empty() { return Err("A guide needs a title and at least one album or song".into()); }
    if doc.stops.len() > MAX_ENTRIES { return Err(format!("A guide can have up to {MAX_ENTRIES} entries")); }
    let link = |s: &str| s.is_empty() || reqwest::Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "https" | "http"));
    for (i, stop) in doc.stops.iter().enumerate() {
        let m = stop.item.recording();
        if m.artist.trim().is_empty() || m.title.trim().is_empty() || stop.rank == Some(0) {
            return Err(format!("Check the artist, title and rank at entry {}", i + 1));
        }
    }
    if doc.sources.iter().any(|s| !link(&s.url)) || doc.stops.iter().any(|s| !link(&s.url))
        || doc.cover.iter().chain(doc.stops.iter().flat_map(|s| &s.images)).any(|im| !link(&im.link)) {
        return Err("Guide links must be HTTP or HTTPS".into());
    }
    Ok(())
}

/// Image references become indices, so a client never needs the original files or URLs.
fn parse(bytes: &[u8], folder: Option<&std::path::Path>) -> Result<(Doc, Pictures), String> {
    if bytes.len() > MAX_FILE { return Err("The guide is too large".into()); }
    let mut doc: Doc = serde_json::from_slice(bytes).map_err(|e| format!("Invalid guide file: {e}"))?;
    validate(&doc)?;
    let mut images = Vec::new();
    let mut total = 0;
    let mut take = |image: &mut Image| -> Result<(), String> {
        let data = if let Some(rest) = image.src.strip_prefix("data:") {
            let (_, b64) = rest.split_once(";base64,").ok_or("Images inside a guide are base64 data: URLs")?;
            base64_decode(b64).ok_or("An image isn't valid base64")?
        } else {
            let folder = folder.ok_or("Images in a single-file guide must be inside it")?;
            let name = &image.src;
            if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
                return Err(format!("Image {name}: only a file beside guide.json"));
            }
            let path = folder.join(name);
            if path.is_symlink() || !path.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_IMAGE as u64) {
                return Err(format!("Invalid or oversized image {name}"));
            }
            std::fs::read(path).map_err(|e| format!("Image {name}: {e}"))?
        };
        total += data.len();
        if data.len() > MAX_IMAGE || total > MAX_IMAGES { return Err("Guide images are too large".into()); }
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

pub(crate) fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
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
    album_id: AlbumId,
    title: String,
    album: String,
    duration: f64,
}

/// The library's copy of a tour's song: by the artist, with the same title,
/// on the album named if there is one, else a studio album, the earliest.
/// Found songs, kept until the library or an artist's aliases change: every
/// list of tours looks up every stop, so this makes it a few map lookups.
static FOUND: Mutex<Option<((u64, u64), HashMap<(bool, String, String, String), Option<Found>>)>> = Mutex::new(None);

fn find(lib: &Library, item: &Item) -> Option<Found> {
    let song = item.recording();
    let version = (lib.generation(), crate::library::aliases::version());
    let key = (item.album(), song.artist.clone(), song.title.clone(), song.album.clone());
    {
        let mut memo = FOUND.lock();
        if memo.as_ref().is_none_or(|(v, _)| *v != version) {
            *memo = Some((version, HashMap::new()));
        }
        if let Some(found) = memo.as_ref().and_then(|(_, m)| m.get(&key)) {
            return found.clone();
        }
    }
    let found = look_up(lib, item);
    if let Some((v, m)) = FOUND.lock().as_mut() && *v == version {
        m.insert(key, found.clone());
    }
    found
}

/// Prefer the precise release, then common cataloguing differences. A sequel
/// that shares its predecessor's title prefix must not count as a match.
fn album_score(wanted: &str, actual: &str) -> Option<u8> {
    use crate::toplists::{bare_title, norm_title};
    if wanted.eq_ignore_ascii_case(actual) { return Some(0); }
    let want = norm_title(wanted);
    if want.is_empty() { return None; }
    let name = norm_title(actual);
    if name == want { return Some(1); }
    if bare_title(&name) == bare_title(&want) { return Some(2); }
    let first = actual.split_once(" / ").map(|(title, _)| norm_title(title));
    if first.as_deref().is_some_and(|title| bare_title(title) == bare_title(&want)) { return Some(3); }
    let suffix = bare_title(&name).strip_prefix(bare_title(&want))?.strip_prefix(' ')?;
    matches!(suffix, "the remaster" | "remastered" | "deluxe" | "deluxe edition" | "dlx").then_some(3)
}

/// An album in the library whose title and artist match a guide's entry.
struct Match {
    /// Lowest is closest.
    score: (u8, bool),
    id: AlbumId,
    title: String,
    duration: f64,
    year: i64,
}

fn album_matches(lib: &Library, music: &Recording) -> Vec<Match> {
    use crate::library::aliases::{artist_named, match_key};
    // A library can contain both spellings as separate artists, in which
    // case artist_named's exact match alone can hide the desired album.
    let Some(artist) = artist_named(lib, &music.artist, None) else { return Vec::new() };
    let folded = crate::library::fold(&music.artist);
    let alternative = folded.strip_prefix("the ").map(str::to_owned).unwrap_or_else(|| format!("the {folded}"));
    let alternate = if match_key(&alternative) == match_key(&music.artist) {
        artist_named(lib, &alternative, None).unwrap_or(artist)
    } else { artist };
    let rows: Vec<(AlbumId, String, f64, u32, i64)> = lib.db.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT id, title, duration_ms / 1000.0, artist_id, year FROM albums
             WHERE kind = 0 AND artist_id IN (?1, ?2) AND tracks > 0 ORDER BY id")?;
        st.query_map([artist, alternate], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect()
    }).unwrap_or_default();
    rows.into_iter().filter_map(|(id, title, duration, by, year)| {
        let score = (album_score(&music.title, &title)?, by != artist);
        Some(Match { score, id, title, duration, year })
    }).collect()
}

fn find_album(lib: &Library, music: &Recording) -> Option<Found> {
    let Match { id: album_id, title, duration, .. } = album_matches(lib, music).into_iter().min_by_key(|m| m.score)?;
    let id = *lib.album_track_ids(album_id).first()?;
    Some(Found { id, album_id, title: title.clone(), album: title, duration })
}

/// The album a guide's entry was matched to, with the library's other copies
/// of it. A matching title isn't enough, as an artist can use one twice
/// (Weezer's and Peter Gabriel's albums named after themselves): another copy
/// has the same title and year (an album in two parts), or the same songs.
fn editions(lib: &Library, music: &Recording, chosen: AlbumId) -> Vec<AlbumId> {
    let matches = album_matches(lib, music);
    let mut ids = vec![chosen];
    let Some(first) = matches.iter().find(|m| m.id == chosen).filter(|_| matches.len() > 1) else { return ids };
    let songs = |id: AlbumId| -> std::collections::HashSet<String> {
        lib.db.read(|c| c.prepare_cached("SELECT title FROM tracks WHERE album_id = ?1")?
            .query_map([id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default().iter().map(|t| crate::toplists::norm_title(t)).filter(|t| !t.is_empty()).collect()
    };
    let other_take = |title: &str| title.to_lowercase().split(|c: char| !c.is_alphanumeric())
        .any(|w| matches!(w, "live" | "demo" | "demos" | "instrumental" | "instrumentals"));
    let theirs = songs(chosen);
    for m in matches.iter().filter(|m| m.id != chosen) {
        let halves = m.year == first.year && m.title.eq_ignore_ascii_case(&first.title);
        let same_songs = || {
            let ours = songs(m.id);
            let fewer = ours.len().min(theirs.len());
            other_take(&m.title) == other_take(&first.title) && fewer >= 5 && ours.intersection(&theirs).count() * 5 >= fewer * 4
        };
        if halves || same_songs() { ids.push(m.id); }
    }
    ids
}

/// What one guide says about an album: the album's own entry, or else the
/// best placed of its songs.
#[derive(Serialize)]
struct Mention {
    /// Its number in the list of guides sent with it.
    guide: usize,
    n: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    rank: Option<u32>,
    /// The song's title, when only songs from the album are in the guide.
    #[serde(skip_serializing_if = "Option::is_none")]
    song: Option<String>,
    /// How many of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    songs: Option<usize>,
}

impl Mention {
    fn order(&self) -> (bool, u32) { (self.song.is_some(), self.rank.unwrap_or(u32::MAX)) }
}

/// Every library album that's in a guide, with one mention for each guide.
/// Albums come before songs, and ranked entries before the rest.
fn mentions(lib: &Library, list: &[Arc<Tour>]) -> BTreeMap<AlbumId, Vec<Mention>> {
    let mut albums: BTreeMap<AlbumId, Vec<Mention>> = BTreeMap::new();
    for (guide, tour) in list.iter().enumerate() {
        for (n, stop) in tour.doc.stops.iter().enumerate() {
            let Some(found) = find(lib, &stop.item) else { continue };
            let whole = stop.item.album();
            let ids = if whole { editions(lib, stop.item.recording(), found.album_id) } else { vec![found.album_id] };
            for id in ids {
                let new = Mention { guide, n, rank: stop.rank, song: (!whole).then(|| found.title.clone()), songs: (!whole).then_some(1) };
                let all = albums.entry(id).or_default();
                match all.iter_mut().find(|m| m.guide == guide) {
                    Some(old) => {
                        let songs = old.songs.zip(new.songs).map(|(a, b)| a + b);
                        if new.order() < old.order() { *old = new; }
                        if songs.is_some() { old.songs = songs; }
                    }
                    None => all.push(new),
                }
            }
        }
    }
    for all in albums.values_mut() { all.sort_by_key(Mention::order); }
    albums
}

fn look_up(lib: &Library, item: &Item) -> Option<Found> {
    let song = item.recording();
    if item.album() { return find_album(lib, song); }
    let artist = crate::library::aliases::artist_named(lib, &song.artist, None)?;
    let want = crate::toplists::norm_title(&song.title);
    // Titles made entirely of punctuation or parentheses need an exact match.
    let matches = |title: &str| title.eq_ignore_ascii_case(&song.title)
        || (!want.is_empty() && crate::toplists::norm_title(title) == want);
    let album = crate::toplists::norm_title(&song.album);
    let rows: Vec<(TrackId, String, String, bool, i64, f64, AlbumId)> = lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT t.id, t.title, al.title, al.compilation OR lower(al.title) LIKE '%live%', al.year, t.duration_ms / 1000.0, al.id
             FROM tracks t JOIN albums al ON al.id = t.album_id
             WHERE t.kind = 0
               AND t.id IN (SELECT track_id FROM track_artists WHERE artist_id = ?1 AND role = 0
                            UNION SELECT t2.id FROM albums a2 JOIN tracks t2 ON t2.album_id = a2.id WHERE a2.artist_id = ?1)",
        )?;
        st.query_map([artist], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?.collect()
    }).unwrap_or_default();
    rows.into_iter()
        .filter(|r| matches(&r.1))
        .min_by_key(|r| {
            let named = !album.is_empty() && crate::toplists::norm_title(&r.2) == album;
            (!named, r.3, if r.4 == 0 { 9999 } else { r.4 }, r.0)
        })
        .map(|r| Found { id: r.0, title: r.1, album: r.2, duration: r.5, album_id: r.6 })
}

fn image_view(tour: &Tour, image: &Image) -> Value {
    json!({
        // Adding a cover shifts the indices of all previously cached artwork.
        "url": format!("/imageproxy/tours/{}/{}?v={}", tour.doc.id, image.src, tour.images.len()),
        "caption": image.caption, "credit": image.credit, "licence": image.licence, "link": image.link,
    })
}

/// A credit split into the artists the library has, for links: the whole
/// name when it is one artist, else each part of "A & B", "A, B" or "A feat.
/// B". Parts are `{"name"}` with an `"id"` when found; separators are plain.
fn artist_links(lib: &Library, credit: &str) -> Vec<Value> {
    use crate::library::aliases::artist_named;
    if let Some(id) = artist_named(lib, credit, None) {
        return vec![json!({"name": credit, "id": id})];
    }
    const SEPARATORS: [&str; 7] = [" & ", ", ", " and ", " feat. ", " featuring ", " ft. ", " x "];
    let mut parts = Vec::new();
    let mut rest = credit;
    while let Some((at, sep)) = SEPARATORS.iter().filter_map(|s| rest.find(s).map(|at| (at, *s))).min() {
        parts.push(&rest[..at]);
        parts.push(&rest[at..at + sep.len()]);
        rest = &rest[at + sep.len()..];
    }
    parts.push(rest);
    if parts.len() == 1 { return vec![json!({"name": credit})]; }
    parts.into_iter().enumerate().map(|(n, part)| match (n % 2 == 0).then(|| artist_named(lib, part, None)).flatten() {
        Some(id) => json!({"name": part, "id": id}),
        None => json!({"name": part}),
    }).collect()
}

fn stop_view(tour: &Tour, i: usize, found: Option<&Found>) -> Value {
    let stop = &tour.doc.stops[i];
    json!({
        "n": i, "title": stop.title, "text": stop.text, "quote": stop.quote, "detour": stop.detour,
        "song": stop.item.recording(), "kind": if stop.item.album() { "album" } else { "song" },
        "rank": stop.rank, "section": stop.section, "url": stop.url, "subtitle": stop.subtitle,
        "images": stop.images.iter().map(|im| image_view(tour, im)).collect::<Vec<_>>(),
        "track": found.map(|f| json!({"id": f.id, "album_id": f.album_id, "title": f.title, "album": f.album, "duration": f.duration})),
    })
}

fn summary_view(tour: &Tour, found: &[Option<Found>]) -> Value {
    let first = found.iter().flatten().next();
    json!({
        "id": tour.doc.id, "title": tour.doc.title, "subtitle": tour.doc.subtitle, "author": tour.doc.author,
        "summary": tour.doc.summary, "bundled": tour.bundled,
        "albums": tour.doc.stops.iter().filter(|s| s.item.album()).count(),
        "cover": tour.doc.cover.as_ref().or_else(|| tour.doc.stops.iter().find_map(|s| s.images.first())).map(|c| image_view(tour, c)),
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
        .route("/api/guides/import", post(import::api_import).get(import::api_status))
        .route("/api/tours/now", get(api_now))
        .route("/api/tours/albums", get(api_albums))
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
    fail(StatusCode::NOT_FOUND, "Listening Guides are switched off")
}

async fn api_list(State(server): S) -> Response {
    if !enabled(&server) { return axum::Json(json!({"enabled": false, "tours": []})).into_response(); }
    let list: Vec<Arc<Tour>> = tours().list.read().clone();
    let lib = server.lib.clone();
    let views = tokio::task::spawn_blocking(move || list.iter().map(|t| {
        let found: Vec<_> = t.doc.stops.iter().map(|s| find(&lib, &s.item)).collect();
        summary_view(t, &found)
    }).collect::<Vec<_>>()).await.unwrap_or_default();
    axum::Json(json!({"enabled": true, "tours": views})).into_response()
}

/// Which guides each of the library's albums is in, for the mark on its cover
/// and the links on its page. One answer for the whole library, the same for
/// everyone: a guide already shows the ids of the albums it matched.
async fn api_albums(State(server): S, headers: HeaderMap) -> Response {
    type Version = (u64, u64, u64);
    static BODY: Mutex<Option<(Version, Bytes)>> = Mutex::new(None);
    if !enabled(&server) { return axum::Json(json!({"guides": [], "albums": {}})).into_response(); }
    let body = tokio::task::spawn_blocking(move || {
        let version = (server.lib.generation(), crate::library::aliases::version(), LIST_VERSION.load(Ordering::Relaxed));
        // Held while working it out, so several browsers asking at once wait for one answer.
        let mut memo = BODY.lock();
        if let Some((v, body)) = memo.as_ref() && *v == version { return body.clone(); }
        let list: Vec<Arc<Tour>> = tours().list.read().clone();
        let guides: Vec<_> = list.iter().map(|t| json!({"id": t.doc.id, "title": t.doc.title, "total": t.doc.stops.len(),
            "albums": t.doc.stops.iter().filter(|s| s.item.album()).count()})).collect();
        let body = Bytes::from(json!({"guides": guides, "albums": mentions(&server.lib, &list)}).to_string());
        *memo = Some((version, body.clone()));
        body
    }).await.unwrap_or_default();
    crate::http::tagged_response(&headers, body, "application/json", "private, no-cache")
}

async fn api_tour(State(server): S, Path(id): Path<String>) -> Response {
    if !enabled(&server) { return off(); }
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such guide") };
    let lib = server.lib.clone();
    let view = tokio::task::spawn_blocking(move || {
        let found: Vec<_> = tour.doc.stops.iter().map(|s| find(&lib, &s.item)).collect();
        let mut v = summary_view(&tour, &found);
        v["has_cover"] = json!(tour.doc.cover.is_some());
        v["intro"] = json!(tour.doc.intro);
        v["section_intros"] = json!(tour.doc.section_intros);
        v["outro"] = json!(tour.doc.outro);
        v["sources"] = json!(tour.doc.sources);
        v["licence"] = json!(tour.doc.licence);
        v["stops"] = json!((0..tour.doc.stops.len()).map(|i| {
            let mut stop = stop_view(&tour, i, found[i].as_ref());
            stop["artists"] = json!(artist_links(&lib, &tour.doc.stops[i].item.recording().artist));
            stop
        }).collect::<Vec<_>>());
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
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such guide") };
    let body = tokio::task::spawn_blocking(move || pack(&tour)).await.unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json".to_string()),
      (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{id}.guide.json\""))], body).into_response()
}

#[derive(Deserialize)]
struct PlayRequest {
    player: String,
    /// Start at this stop (or the next one the library has).
    #[serde(default)]
    from: usize,
    /// Play this entry alone, preserving normal album resume tracking.
    #[serde(default)]
    single: bool,
    revision: Option<String>,
}

type PlayPlan = (Vec<(usize, TrackId)>, usize, Option<AlbumId>, usize);

fn play_plan(lib: &Library, doc: &Doc, from: usize, single: bool) -> Option<PlayPlan> {
    let mut stops = Vec::new();
    let mut album = None;
    let mut missing = 0;
    for (i, entry) in doc.stops.iter().enumerate() {
        if single && i != from { continue; }
        let Some(found) = find(lib, &entry.item) else { missing += 1; continue };
        if entry.item.album() {
            if single { album = Some(found.album_id); }
            stops.extend(lib.album_track_ids(found.album_id).into_iter().map(|id| (i, id)));
        } else {
            stops.push((i, found.id));
        }
    }
    let start = stops.iter().position(|(i, _)| *i >= from)?;
    Some((stops, start, album, missing))
}

async fn api_play(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>,
    axum::Json(r): axum::Json<PlayRequest>,
) -> Response {
    if !enabled(&server) { return off(); }
    let me: Caller = crate::http::identify_http(&server, addr, &headers, crate::access::Via::Web).await;
    let Some(tour) = get_tour(&id) else { return fail(StatusCode::NOT_FOUND, "No such guide") };
    if !me.may_control(&r.player) { return fail(StatusCode::FORBIDDEN, "Player unavailable"); }
    let lib = server.lib.clone();
    let source = tour.clone();
    let plan = tokio::task::spawn_blocking(move || {
        play_plan(&lib, &source.doc, r.from, r.single)
    }).await.unwrap_or_default();
    let Some((stops, start, album, missing)) = plan else {
        return fail(StatusCode::NOT_FOUND, "No playable music at this position");
    };
    let mut command = vec!["playlistcontrol".into(), "cmd:load".into(), "order:natural".into(), format!("source:{}", tour.doc.title)];
    if let Some(revision) = r.revision { command.push(format!("queue_revision:{revision}")); }
    if let Some(album) = album {
        command.push(format!("album_id:{album}"));
    } else {
        let ids = stops.iter().map(|(_, t)| t.to_string()).collect::<Vec<_>>().join(",");
        command.extend([format!("track_id:{ids}"), format!("play_index:{start}")]);
    }
    let run = |cmd: Vec<String>| { let (server, me, player) = (server.clone(), me.clone(), r.player.clone()); async move { crate::commands::execute(&server, &me, Some(&player), &cmd).await } };
    if let Err(e) = run(command).await { return fail(StatusCode::BAD_REQUEST, &e); }
    tours().sessions.lock().insert(r.player.clone(), Session { tour: id.clone(), stops: stops.clone(), started: Instant::now() });
    save_sessions(&server);
    server.emit(Some(&r.player), &["tours", "start"]);
    server.audit("guide.play", me.user.as_ref(), Some(&r.player), format!("{} from stop {}", tour.doc.title, stops[start].0 + 1));
    axum::Json(json!({"ok": true, "queued": stops.len(), "missing": missing})).into_response()
}

#[derive(Deserialize)]
struct PlayerQuery {
    player: String,
    #[serde(default)]
    track: Option<TrackId>,
    index: Option<usize>,
}

/// What a player's tour says about the song it's playing.
async fn api_now(State(server): S, Query(q): Query<PlayerQuery>) -> Response {
    if !enabled(&server) { return axum::Json(json!({})).into_response(); }
    let Some(session) = tours().sessions.lock().get(&q.player).cloned() else { return axum::Json(json!({})).into_response() };
    let Some(tour) = get_tour(&session.tour) else { return axum::Json(json!({})).into_response() };
    // The same recording may appear both on an album and as a ranked song.
    let here = q.track.and_then(|t| {
        q.index.filter(|&k| session.stops.get(k).is_some_and(|(_, id)| *id == t))
            .or_else(|| session.stops.iter().position(|(_, id)| *id == t))
    });
    // A saved queue may predate a guide update. Never index into a different edition.
    if session.stops.iter().any(|(i, _)| *i >= tour.doc.stops.len()) { return axum::Json(json!({})).into_response(); }
    let mut entries: Vec<usize> = session.stops.iter().map(|(i, _)| *i).collect();
    entries.dedup();
    let tour_info = json!({"id": tour.doc.id, "title": tour.doc.title, "subtitle": tour.doc.subtitle, "total": tour.doc.stops.len(),
        "queued": entries.len()});
    let Some(k) = here else { return axum::Json(json!({"tour": tour_info})).into_response() };
    let i = session.stops[k].0;
    let pos = entries.partition_point(|&n| n < i);
    let lib = server.lib.clone();
    let item = tour.doc.stops[i].item.clone();
    let found = tokio::task::spawn_blocking(move || find(&lib, &item)).await.ok().flatten();
    let mut stop = stop_view(&tour, i, found.as_ref());
    if pos == 0 && !tour.doc.intro.is_empty() { stop["intro"] = json!(tour.doc.intro); }
    if pos + 1 == entries.len() && !tour.doc.outro.is_empty() {
        stop["outro"] = json!(tour.doc.outro);
        stop["sources"] = json!(tour.doc.sources);
        stop["licence"] = json!(tour.doc.licence);
    }
    let next = entries.get(pos + 1).map(|j| json!({"title": tour.doc.stops[*j].title, "song": tour.doc.stops[*j].item.recording()}));
    axum::Json(json!({"tour": tour_info, "stop": stop, "position": pos + 1, "next": next})).into_response()
}

#[derive(Deserialize)]
struct StopRequest {
    player: String,
}

async fn api_stop(State(server): S, axum::Json(r): axum::Json<StopRequest>) -> Response {
    end(&server, &r.player);
    axum::Json(json!({"ok": true})).into_response()
}

/// Save an unpacked copy. Never expose a partial guide or overwrite a user's directory.
fn write_dir(dir: &std::path::Path, doc: &Doc, images: &Pictures) -> Result<PathBuf, String> {
    let path = dir.join(&doc.id);
    let part = dir.join(format!(".{}-{:016x}", doc.id, fastrand::u64(..)));
    let mut manifest = doc.clone();
    for image in manifest.cover.iter_mut().chain(manifest.stops.iter_mut().flat_map(|s| &mut s.images)) {
        let n = image.src.parse::<usize>().map_err(|_| "Invalid image reference")?;
        let (mime, _) = images.get(n).ok_or("Unknown guide image")?;
        image.src = picture_name(n, mime);
    }
    let json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    if json.len() > 5 << 20 { return Err("Guide text is too large".into()); }
    std::fs::create_dir_all(dir).and_then(|_| std::fs::create_dir(&part)).map_err(|e| e.to_string())?;
    let save = || -> std::io::Result<()> {
        std::fs::write(part.join("guide.json"), json)?;
        for (n, (mime, bytes)) in images.iter().enumerate() {
            std::fs::write(part.join(picture_name(n, mime)), bytes)?;
        }
        if path.try_exists()? { return Err(std::io::ErrorKind::AlreadyExists.into()); }
        std::fs::rename(&part, &path)
    };
    if let Err(e) = save() {
        let _ = std::fs::remove_dir_all(&part);
        return Err(format!("Could not save guide: {e}"));
    }
    Ok(path)
}

fn picture_name(n: usize, mime: &str) -> String {
    let ext = match mime { "image/png" => "png", "image/webp" => "webp", _ => "jpg" };
    format!("art-{n:04}.{ext}")
}

fn install(server: &Server, me: &Caller, doc: Doc, images: Pictures) -> Result<Value, String> {
    validate(&doc)?;
    let _edit = tours().editing.lock();
    if get_tour(&doc.id).is_some_and(|t| !t.bundled) {
        return Err(format!("A guide named {} already exists. Remove it first or use another id.", doc.id));
    }
    let path = write_dir(&tours().dir, &doc, &images)?;
    let found: Vec<_> = doc.stops.iter().map(|s| find(&server.lib, &s.item)).collect();
    let result = json!({"ok": true, "id": doc.id, "title": doc.title, "total": doc.stops.len(),
        "albums": doc.stops.iter().filter(|s| s.item.album()).count(),
        "have": found.iter().flatten().count(), "images": images.len(), "link": format!("#/guide/{}", doc.id)});
    server.audit("guide.add", me.user.as_ref(), None, doc.title.clone());
    let mut list = tours().list.write();
    list.retain(|t| t.doc.id != doc.id);
    list.push(Arc::new(Tour { doc, images, bundled: false, path: Some(path) }));
    list.sort_by_key(|t| t.doc.title.to_lowercase());
    drop(list);
    list_changed(server);
    Ok(result)
}

async fn api_add(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    let me = match crate::http::check_admin(&server, addr, &headers).await { Ok(me) => me, Err(r) => return r };
    if !enabled(&server) { return off(); }
    match tokio::task::spawn_blocking(move || {
        let (doc, images) = parse(&body, None)?;
        install(&server, &me, doc, images)
    }).await {
        Ok(Ok(saved)) => axum::Json(saved).into_response(),
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, &e),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not save the guide"),
    }
}

/// Take away a tour that was added. It goes to the data folder's
/// `.to-be-deleted`, not away for good.
async fn api_remove(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let me = match crate::http::check_admin(&server, addr, &headers).await { Ok(me) => me, Err(r) => return r };
    if !enabled(&server) { return off(); }
    match tokio::task::spawn_blocking(move || remove(&server, &me, &id)).await {
        Ok(r) => r,
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not remove the guide"),
    }
}

fn remove(server: &Server, me: &Caller, id: &str) -> Response {
    let _edit = tours().editing.lock();
    let Some(tour) = get_tour(id) else { return fail(StatusCode::NOT_FOUND, "No such guide") };
    let Some(path) = tour.path.clone() else { return fail(StatusCode::BAD_REQUEST, "Built-in guides cannot be removed") };
    let bin = server.cfg.data_dir.join(".to-be-deleted").join("guides");
    let moved = std::fs::create_dir_all(&bin).and_then(|_| {
        let name = format!("{}-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"), path.file_name().and_then(|n| n.to_str()).unwrap_or("tour"));
        std::fs::rename(&path, bin.join(name))
    });
    if let Err(e) = moved { return fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()); }
    let list = load_all(&tours().dir, &tours().legacy);
    *tours().list.write() = list;
    list_changed(server);
    let players: Vec<_> = tours().sessions.lock().iter().filter(|(_, s)| s.tour == id).map(|(p, _)| p.clone()).collect();
    for pid in players { end(server, &pid); }
    server.audit("guide.remove", me.user.as_ref(), None, tour.doc.title.clone());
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

    #[test]
    fn mixed_guide_round_trip_and_playback() {
        let root = std::env::temp_dir().join(format!("trill-guide-{:016x}", fastrand::u64(..)));
        let raw = json!({"trill_guide":1, "id":"a-list", "title":"A list", "stops":[
            {"rank":3, "album":{"artist":"A Band", "title":"One"}, "images":[{"src":"data:image/png;base64,iVBORw=="}]},
            {"rank":2, "album":{"artist":"A Band", "title":"Other"}},
            {"rank":1, "song":{"artist":"A Band", "title":"One"}}
        ]});
        let (doc, images) = parse(&serde_json::to_vec(&raw).unwrap(), None).unwrap();
        let dir = write_dir(&root, &doc, &images).unwrap();
        assert!(write_dir(&root, &doc, &images).is_err());
        let (doc, images) = parse(&std::fs::read(dir.join("guide.json")).unwrap(), Some(&dir)).unwrap();
        let tour = Tour { doc, images, bundled: false, path: Some(dir) };
        let (doc, images) = parse(&pack(&tour), None).unwrap();
        assert_eq!(images.len(), 1);
        assert!(doc.stops[0].item.album());
        assert_eq!(doc.stops[2].rank, Some(1));

        let lib = Library::open(&root.join("test.db")).unwrap();
        lib.db.write(|c| c.execute_batch("
            INSERT INTO artists (id, name, sort, fold, roles) VALUES (1,'A Band','band','a band',1);
            INSERT INTO albums (id, key, kind, title, sort, artist_id, tracks, duration_ms)
              VALUES (11,'a',0,'One','one',1,2,300000), (12,'b',1,'Other','other',1,1,1000);
            INSERT INTO tracks (id, dir_id, file, kind, title, sort, album_id, disc, track_no)
              VALUES (7,1,'end',0,'One','one',11,2,1), (9,1,'start',0,'Two','two',11,1,2),
                     (10,1,'book',1,'Other','other',12,1,1);")).unwrap();
        let (tracks, start, album, missing) = play_plan(&lib, &doc, 1, false).unwrap();
        assert_eq!(tracks, [(0, 9), (0, 7), (2, 7)]);
        assert_eq!((start, album, missing), (2, None, 1));
        assert_eq!(play_plan(&lib, &doc, 0, true), Some((vec![(0, 9), (0, 7)], 0, Some(11), 0)));
        assert_eq!(play_plan(&lib, &doc, 2, true), Some((vec![(2, 7)], 0, None, 0)));
        assert!(play_plan(&lib, &doc, 1, true).is_none());
        lib.db.write(|c| c.execute("INSERT INTO artists(id,name,sort,fold,roles)
            VALUES(2,'The A Band','a band','the a band',1)", [])).unwrap();
        assert_eq!(find_album(&lib, &Recording { artist: "The A Band".into(), title: "One".into(),
            album: String::new() }).unwrap().album_id, 11);
        let ids = |credit: &str| artist_links(&lib, credit).iter().map(|p| p["id"].as_u64()).collect::<Vec<_>>();
        assert_eq!(ids("A Band"), [Some(1)]);
        assert_eq!(ids("A Band & Nobody"), [Some(1), None, None]);
        assert_eq!(ids("Nobody"), [None]);
        drop(lib);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn albums_know_their_guides() {
        let guide = |v: Value| {
            let (doc, images) = parse(&serde_json::to_vec(&v).unwrap(), None).unwrap();
            Arc::new(Tour { doc, images, bundled: false, path: None })
        };
        let album = |title: &str, rank: Option<u32>| json!({"rank": rank, "album": {"artist": "Band", "title": title}});
        let song = |title: &str| json!({"song": {"artist": "Band", "title": title}});
        let list = [
            guide(json!({"trill_guide":1, "id":"story", "title":"A story", "stops":[album("Red", None), song("Red 1"), song("Blue 2"), song("Blue 1")]})),
            guide(json!({"trill_guide":1, "id":"best", "title":"The best", "stops":[
                album("Halves", Some(4)), album("Band", Some(3)), album("Red", Some(2)), album("Missing", Some(1))]})),
        ];
        let root = std::env::temp_dir().join(format!("trill-mentions-{:016x}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let lib = Library::open(&root.join("test.db")).unwrap();
        lib.db.write(|c| {
            c.execute("INSERT INTO artists (id, name, sort, fold, roles) VALUES (1,'Band','band','band',1)", [])?;
            // id, title, year, the songs' names, how many
            for (id, title, year, songs, count) in [
                (1, "Red", 1990, "Red", 6), (2, "Red (Deluxe Edition)", 2010, "Red", 9), (3, "Red 2", 1995, "Red", 6),
                (4, "Red (Live)", 1991, "Red", 6), (5, "Band", 1980, "First", 6), (6, "Band (Green Album)", 1985, "Second", 6),
                (7, "Halves", 2000, "Side one", 3), (8, "Halves", 2000, "Side two", 3), (9, "Blue", 2001, "Blue", 6),
                (10, "Red [Single]", 1990, "Red", 1),
            ] {
                c.execute("INSERT INTO albums (id, key, kind, title, sort, artist_id, year, tracks) VALUES (?1, ?1, 0, ?2, ?2, 1, ?3, ?4)",
                    (id, title, year, count))?;
                for n in 1..=count {
                    c.execute("INSERT INTO tracks (dir_id, file, kind, title, sort, album_id, track_no) VALUES (?1, ?2, 0, ?3, ?3, ?1, ?2)",
                        (id, n, format!("{songs} {n}")))?;
                }
            }
            Ok(())
        }).unwrap();
        let found = mentions(&lib, &list);
        // The deluxe edition counts. The sequel, live set, single and other album called Band don't.
        assert_eq!(found.keys().copied().collect::<Vec<_>>(), [1, 2, 5, 7, 8, 9]);
        let places = |id: AlbumId| found[&id].iter().map(|m| (m.guide, m.n, m.rank)).collect::<Vec<_>>();
        // Ranked first, and the album's own entry stands for its songs.
        assert_eq!(places(1), [(1, 2, Some(2)), (0, 0, None)]);
        assert_eq!(places(2), places(1));
        assert!(found[&1].iter().all(|m| m.song.is_none()));
        assert_eq!((places(5), places(7), places(8)), (vec![(1, 1, Some(3))], vec![(1, 0, Some(4))], vec![(1, 0, Some(4))]));
        assert_eq!(json!(found[&9]), json!([{"guide": 0, "n": 2, "song": "Blue 2", "songs": 2}]));
        drop(lib);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn album_editions_do_not_match_sequels() {
        assert_eq!(album_score("The Record", "Record"), Some(2));
        assert!(album_score("The Record", "The Record: The Remaster").is_some());
        assert!(album_score("The Record", "The Record / B-Sides").is_some());
        assert!(album_score("The Record", "The Record 2").is_none());
        assert!(album_score("!!!", "???").is_none());
    }

    #[test]
    fn large_guide_and_invalid_inputs() {
        let mut v = json!({"trill_guide":1, "id":"records", "title":"Records",
            "stops":vec![json!({"album":{"artist":"Band", "title":"Name"}});500]});
        let check = |v: &Value| parse(&serde_json::to_vec(v).unwrap(), None).is_ok();
        assert!(check(&v));
        v["stops"][0]["url"] = json!("javascript:alert(1)");
        assert!(!check(&v));
        v["stops"][0] = json!({"rank":1});
        assert!(!check(&v));
        v["stops"][0] = json!({"album":{"artist":"Band","title":"   "}});
        assert!(!check(&v));
    }
}
