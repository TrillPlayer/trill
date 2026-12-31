//! Sending announcements, and their settings.
//!
//! Sending needs a signed-in person who may announce, at home or away. An
//! address linked to someone isn't enough: anyone holding the device
//! would be speaking as them.
use super::settings::{Change, settings_of, tidy};
use super::{S, check_admin, session_token};
use crate::announce::{self, clips, pace, piper};
use crate::core::Force;
use crate::server::Server;
use crate::tours::{base64_decode, base64_encode};
use crate::users::{Role, User};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::{net::SocketAddr, sync::Arc, time::{Duration, Instant}};

const SETTINGS: &[&str] = &["announce.piper", "announce.voice", "announce.speaker", "announce.speed"];
/// Words a minute someone can choose, besides 0 for Piper's own speed.
const SPEEDS: std::ops::RangeInclusive<u64> = 100..=300;
/// Messages one person can send, and have spoken for them to check, a minute.
const SENDS: usize = 10;
/// Sounds are there to be mashed.
const SOUNDS: usize = 400;
/// Enough of them for Activity to say what was going on.
const SOUND_NOTES: usize = 20;
const SPOKEN: usize = 30;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        // A recording is base64, a third bigger than it is.
        .route("/api/announce", get(overview).post(send).layer(DefaultBodyLimit::max(announce::MAX_CLIP * 4 / 3 + 65_536)))
        .route("/api/announce/preview", post(preview).layer(DefaultBodyLimit::max(16_384)))
        .route("/api/settings/announce", get(settings).put(save_settings))
        .route("/api/settings/announce/voices", get(voices))
        .route("/api/settings/announce/preview", post(preview_voice).layer(DefaultBodyLimit::max(16_384)))
}

fn refuse(status: StatusCode, error: impl Into<String>) -> Response {
    (status, Json(json!({"error": error.into()}))).into_response()
}

/// The person asking, if they may announce.
fn sender(server: &Server, headers: &HeaderMap) -> Result<User, (StatusCode, &'static str)> {
    let user = session_token(headers).and_then(|t| crate::users::session_user(&server.lib.db, &t))
        .ok_or((StatusCode::UNAUTHORIZED, "Sign in to make announcements"))?;
    if !user.may_announce() {
        return Err((StatusCode::FORBIDDEN, "An admin can let you make announcements, in Settings → Security"));
    }
    Ok(user)
}

/// How far past the listening rules someone can choose to go.
fn may_force(user: &User) -> Force {
    match user.role { Role::Admin => Force::Admin, Role::Adult => Force::Adult, Role::Child => Force::Nobody }
}

/// Has `user` done `what` fewer than `limit` times in the last minute?
fn within_limit(user: i64, what: &'static str, limit: usize) -> bool {
    static RECENT: Mutex<Option<HashMap<(i64, &'static str), VecDeque<Instant>>>> = Mutex::new(None);
    let mut recent = RECENT.lock();
    let recent = recent.get_or_insert_default().entry((user, what)).or_default();
    recent.retain(|t| t.elapsed() < Duration::from_secs(60));
    let ok = recent.len() < limit;
    if ok { recent.push_back(Instant::now()); }
    ok
}

/// Speaking and decoding are heavy enough to take in turn.
static BUSY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

fn message_text(text: &str) -> Result<String, String> {
    let text = text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if text.is_empty() { return Err("Type a message first".into()); }
    if text.chars().count() > announce::MAX_TEXT { return Err(format!("Messages can be up to {} characters", announce::MAX_TEXT)); }
    Ok(text)
}

async fn speak(server: &Server, text: &str) -> Result<Vec<u8>, String> {
    let text = message_text(text)?;
    let cfg = server.announce.read().clone();
    if cfg.piper.is_empty() { return Err("Typed messages need Piper. An admin can set it up in Settings → Announcements.".into()); }
    let _turn = BUSY.acquire().await;
    pace::speak(&cfg.piper, &text, &cfg.voice, &cfg.speaker, cfg.speed).await
}

fn audio(wav: &[u8]) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({"audio": base64_encode(wav)}))).into_response()
}

/// Read a sound off the soundboard: its name and the file.
async fn sound(server: &Server, id: String) -> Result<(String, Vec<u8>), String> {
    let dir = clips::dir(&server.cfg.data_dir);
    tokio::task::spawn_blocking(move || clips::read(&dir, &id)).await.map_err(|_| "Trill couldn't read that sound".to_string())?
}

/// Sounds that have been played lately, ready to play again without a wait.
#[derive(Default)]
struct Ready(Vec<(u64, Instant, Arc<announce::Voice>)>);
static READY: Mutex<Ready> = Mutex::new(Ready(vec![]));
const READY_BYTES: usize = 48 << 20;
const READY_FOR: Duration = Duration::from_secs(600);

impl Ready {
    /// By what's in the file, so one that has been replaced is read again.
    fn key(clip: &[u8]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        clip.hash(&mut hasher);
        hasher.finish()
    }
    fn get(&mut self, key: u64) -> Option<Arc<announce::Voice>> {
        let at = self.0.iter().position(|(k, ..)| *k == key)?;
        let (_, _, voice) = self.0.remove(at);
        self.0.push((key, Instant::now(), voice.clone()));
        Some(voice)
    }
    fn put(&mut self, key: u64, voice: Arc<announce::Voice>) {
        self.0.retain(|(k, ..)| *k != key);
        self.0.push((key, Instant::now(), voice));
        while self.0.iter().map(|(_, _, v)| v.size()).sum::<usize>() > READY_BYTES { self.0.remove(0); }
    }
}

async fn ready_sound(clip: Vec<u8>) -> Result<Arc<announce::Voice>, String> {
    let key = Ready::key(&clip);
    if let Some(voice) = READY.lock().get(key) { return Ok(voice); }
    let voice = {
        let _turn = BUSY.acquire().await;
        announce::prepare(clip.into(), announce::MAX_SECS, true).await?
    };
    READY.lock().put(key, voice.clone());
    tokio::spawn(async {
        tokio::time::sleep(READY_FOR + Duration::from_secs(1)).await;
        READY.lock().0.retain(|(_, used, _)| used.elapsed() < READY_FOR);
    });
    Ok(voice)
}

async fn overview(State(server): S, headers: HeaderMap) -> Response {
    let out = match sender(&server, &headers) {
        Err((_, reason)) => json!({"allowed": false, "reason": reason}),
        Ok(user) => {
            let force = may_force(&user);
            let players = server.call(move |c| c.announce_players(force)).await;
            let dir = clips::dir(&server.cfg.data_dir);
            // Only an admin can do anything with where they go.
            let folder = (user.role == Role::Admin).then(|| dir.display().to_string());
            let sounds: Vec<Value> = tokio::task::spawn_blocking(move || clips::list(&dir)).await.unwrap_or_default().into_iter()
                .map(|c| json!({"id": c.id, "group": c.group, "name": c.name})).collect();
            json!({"allowed": true, "players": players, "sounds": sounds, "sounds_folder": folder, "typed": !server.announce.read().piper.is_empty(),
                "max_text": announce::MAX_TEXT, "max_secs": announce::MAX_SECS})
        }
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Announcement {
    /// Player ids; absent for every player that is on.
    players: Option<Vec<String>>,
    /// What to say...
    text: Option<String>,
    /// ...or a recording, in base64...
    audio: Option<String>,
    /// ...or a sound on the soundboard.
    sound: Option<String>,
    /// Announce where a bedtime book or timer (or, for admins, an off-time) says not to.
    #[serde(default)]
    force: bool,
}

async fn send(State(server): S, headers: HeaderMap, Json(a): Json<Announcement>) -> Response {
    let pressed = Instant::now();
    let user = match sender(&server, &headers) { Ok(user) => user, Err((status, error)) => return refuse(status, error) };
    if a.players.as_ref().is_some_and(|p| p.is_empty() || p.len() > 200) {
        return refuse(StatusCode::BAD_REQUEST, "Choose a player");
    }
    let is_sound = a.sound.is_some();
    let (what, limit) = if is_sound { ("sound", SOUNDS) } else { ("send", SENDS) };
    if !within_limit(user.id, what, limit) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "That's a lot of announcements. Try again in a minute.");
    }
    let from = format!("Announcement from {}", user.name);
    let (clip, kind, title, max_secs) = match (a.text, a.audio, a.sound) {
        (Some(text), None, None) => match speak(&server, &text).await {
            Ok(clip) => (clip, "A typed message".to_string(), from, announce::MAX_SPOKEN_SECS),
            Err(error) => return refuse(StatusCode::BAD_REQUEST, error),
        },
        (None, Some(audio), None) => match base64_decode(&audio) {
            Some(clip) if clip.len() <= announce::MAX_CLIP => (clip, "A spoken message".to_string(), from, announce::MAX_SECS),
            _ => return refuse(StatusCode::BAD_REQUEST, "Trill couldn't read that recording"),
        },
        (None, None, Some(id)) => match sound(&server, id).await {
            Ok((name, clip)) => (clip, format!("The sound “{name}”"), format!("{name} (from {})", user.name), announce::MAX_SECS),
            Err(error) => return refuse(StatusCode::BAD_REQUEST, error),
        },
        _ => return refuse(StatusCode::BAD_REQUEST, "Type a message, record one or choose a sound"),
    };
    let voice = if is_sound { ready_sound(clip).await } else {
        let _turn = BUSY.acquire().await;
        announce::prepare(clip.into(), max_secs, false).await
    };
    let voice = match voice { Ok(voice) => voice, Err(error) => return refuse(StatusCode::BAD_REQUEST, error) };
    let may = may_force(&user);
    let force = if a.force { may } else { Force::Nobody };
    let players = a.players.map(|p| p.into_iter().map(|id| id.to_ascii_lowercase()).collect());
    let report = server.call(move |c| c.announce(players, force, may, voice, title, pressed)).await;
    if !report.sent.is_empty() && (!is_sound || within_limit(user.id, "sound note", SOUND_NOTES)) {
        server.audit("announcement", Some(&user), None, format!("{kind} on {}", report.sent.join(", ")));
    }
    Json(json!(report)).into_response()
}

#[derive(Deserialize)]
struct Preview {
    text: Option<String>,
    sound: Option<String>,
}

/// A typed message or a sound, as it will be heard, for the sender's own device.
async fn preview(State(server): S, headers: HeaderMap, Json(p): Json<Preview>) -> Response {
    let user = match sender(&server, &headers) { Ok(user) => user, Err((status, error)) => return refuse(status, error) };
    if !within_limit(user.id, "preview", SPOKEN) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "Try again in a minute");
    }
    let clip = match (p.text, p.sound) {
        (Some(text), None) => speak(&server, &text).await,
        (None, Some(id)) => sound(&server, id).await.map(|(_, clip)| clip),
        _ => Err("Type a message or choose a sound".into()),
    };
    match clip {
        Ok(wav) => audio(&wav),
        Err(error) => refuse(StatusCode::BAD_REQUEST, error),
    }
}

// ------------------------------------------------------------------ settings

async fn settings(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    Json(settings_of(&server, SETTINGS).await).into_response()
}

fn address(value: &str) -> Result<(), String> {
    let ok = value.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0) && !value.contains(|c: char| c.is_whitespace() || c == '/')
    });
    if ok { Ok(()) } else { Err("Enter Piper's address as host:port, such as 127.0.0.1:10200".into()) }
}

async fn save_settings(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(change): Json<Change>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let bad = |error: String| refuse(StatusCode::BAD_REQUEST, error);
    let Some(file) = &server.cfg.source else {
        return bad("Trill was started without --config, so there's no file to save settings in.".into());
    };
    let edits: Vec<(String, Value)> = change.set.into_iter().map(|(k, v)| (k, tidy(v))).collect();
    for (key, value) in &edits {
        let checked = match (key.as_str(), value) {
            (_, Value::Null) => Ok(()),
            ("announce.piper", Value::String(v)) => address(v),
            ("announce.voice" | "announce.speaker", Value::String(v)) if v.len() <= 200 => Ok(()),
            ("announce.speed", Value::Number(v)) if v.as_u64().is_some_and(|v| v == 0 || SPEEDS.contains(&v)) => Ok(()),
            _ => Err(format!("{key} can't be set to that")),
        };
        if let Err(error) = checked { return bad(error); }
    }
    let saved = match crate::config::edit::set_many(file, &edits, &server.cfg.overridden) {
        Ok(saved) => saved,
        Err(error) => return bad(error),
    };
    // The next message uses them.
    if let Some((cfg, _)) = std::fs::read_to_string(file).ok().and_then(|t| crate::config::parse(&t).ok()) {
        *server.announce.write() = cfg.announce;
    }
    let mut out = settings_of(&server, SETTINGS).await;
    out["ok"] = json!(true);
    out["saved"] = json!(saved);
    Json(out).into_response()
}

#[derive(Deserialize)]
struct Address {
    piper: String,
}

/// The voices of the Piper server at an address: also how it's checked.
async fn voices(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<Address>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let found = match address(q.piper.trim()) {
        Ok(()) => piper::voices(q.piper.trim()).await,
        Err(error) => Err(error),
    };
    match found {
        Ok(voices) => Json(json!({"voices": voices})).into_response(),
        Err(error) => refuse(StatusCode::BAD_REQUEST, error),
    }
}

#[derive(Deserialize)]
struct VoicePreview {
    piper: String,
    text: String,
    #[serde(default)]
    voice: String,
    #[serde(default)]
    speaker: String,
    /// Absent: the saved one.
    speed: Option<u32>,
}

/// How a voice sounds, before choosing it.
async fn preview_voice(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(p): Json<VoicePreview>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let spoken = async {
        address(p.piper.trim())?;
        let text = message_text(&p.text)?;
        let speed = p.speed.unwrap_or(server.announce.read().speed);
        let _turn = BUSY.acquire().await;
        pace::speak(p.piper.trim(), &text, &p.voice, &p.speaker, speed).await
    };
    match spoken.await {
        Ok(wav) => audio(&wav),
        Err(error) => refuse(StatusCode::BAD_REQUEST, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::users::{UserEdit, save};
    use tower::ServiceExt;

    struct Fixture(Arc<Server>, i64, i64);
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0.cfg.data_dir); }
    }
    impl Fixture {
        fn new() -> Fixture {
            let mut cfg = crate::config::Config::default();
            cfg.data_dir = std::env::temp_dir().join(format!("trill-announce-{}", crate::security::random_hex(8)));
            let (server, rx) = Server::new(cfg);
            tokio::spawn(crate::core::run(server.clone(), rx));
            let db = &server.lib.db;
            save(db, None, &UserEdit { name: Some("Ada".into()), role: Some("admin".into()), pin: Some("1234".into()), ..Default::default() }).unwrap();
            let adult = save(db, None, &UserEdit { name: Some("Bo".into()), role: Some("adult".into()), control_ips: Some(vec!["192.168.1.9".into()]), ..Default::default() }).unwrap();
            let child = save(db, None, &UserEdit { name: Some("Cy".into()), role: Some("child".into()), profile: Some("kids".into()), ..Default::default() }).unwrap();
            Fixture(server, adult, child)
        }
        async fn ask(&self, method: &str, from: &str, user: Option<i64>, body: Value) -> (StatusCode, Value) {
            let mut req = axum::http::Request::builder().method(method).uri("/api/announce").header("host", "127.0.0.1").header("content-type", "application/json");
            if let Some(id) = user {
                let user = crate::users::get(&self.0.lib.db, id).unwrap();
                let token = crate::users::new_session(&self.0.lib.db, &user, "test", None).unwrap();
                req = req.header("cookie", format!("{}={token}", crate::users::SESSION_COOKIE));
            }
            let mut req = req.body(axum::body::Body::from(body.to_string())).unwrap();
            req.extensions_mut().insert(ConnectInfo(from.parse::<SocketAddr>().unwrap()));
            let reply = super::super::router(self.0.clone()).oneshot(req).await.unwrap();
            let status = reply.status();
            let body = axum::body::to_bytes(reply.into_body(), 1 << 20).await.unwrap();
            (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
        }
    }

    #[tokio::test]
    async fn only_signed_in_people_with_permission_can_announce() {
        let f = Fixture::new();
        let home = "192.168.1.9:5000";
        let message = json!({"text": "Tea"});
        // Nobody signed in, even from an address linked to an adult.
        assert_eq!(f.ask("POST", home, None, message.clone()).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(f.ask("GET", home, None, json!(null)).await.1["allowed"], false);
        // Sounds are there for anyone who may announce; where they're kept, for admins.
        let horns = clips::dir(&f.0.cfg.data_dir).join("Horns");
        std::fs::create_dir_all(&horns).unwrap();
        std::fs::write(horns.join("Sad.mp3"), b"x").unwrap();
        let seen = f.ask("GET", home, Some(f.1), json!(null)).await.1;
        assert_eq!(seen["sounds"], json!([{"id": "Horns/Sad.mp3", "group": "Horns", "name": "Sad"}]));
        assert_eq!(seen["sounds_folder"], Value::Null);
        assert_eq!(f.ask("POST", home, Some(f.2), json!({"sound": "Horns/Sad.mp3"})).await.0, StatusCode::FORBIDDEN);
        // An adult can (and gets as far as there being no Piper).
        let (status, said) = f.ask("POST", home, Some(f.1), message.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(said["error"].as_str().unwrap().contains("Piper"), "{said}");
        // Away from home, through the relay, the same people can and can't.
        let away = "127.77.0.1:5000";
        assert!(crate::remote::device_of("127.77.0.1".parse().unwrap()).is_some());
        assert_eq!(f.ask("GET", away, Some(f.1), json!(null)).await.1["allowed"], true);
        let (status, said) = f.ask("POST", away, Some(f.1), message.clone()).await;
        assert!(status == StatusCode::BAD_REQUEST && said["error"].as_str().unwrap().contains("Piper"), "{said}");
        assert_eq!(f.ask("POST", away, None, message.clone()).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(f.ask("POST", away, Some(f.2), message.clone()).await.0, StatusCode::FORBIDDEN);
        // Addresses the whole server refuses are still refused.
        assert_eq!(f.ask("POST", "8.8.8.8:5000", Some(f.1), message.clone()).await.0, StatusCode::FORBIDDEN);
        // A child can't, until an admin says so; and an adult can be stopped.
        assert_eq!(f.ask("POST", home, Some(f.2), message.clone()).await.0, StatusCode::FORBIDDEN);
        let allow = |id, yes| save(&f.0.lib.db, Some(id), &UserEdit { announce: Some(yes), ..Default::default() }).unwrap();
        allow(f.2, true);
        assert_eq!(f.ask("GET", home, Some(f.2), json!(null)).await.1["allowed"], true);
        assert_eq!(f.ask("POST", home, Some(f.2), message.clone()).await.0, StatusCode::BAD_REQUEST);
        allow(f.1, false);
        assert_eq!(f.ask("POST", home, Some(f.1), message).await.0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn sounds_stay_ready_until_there_are_too_many() {
        let mut ready = Ready::default();
        let long = announce::Voice::tone(30_000, true);
        let fit = (READY_BYTES / long.size()) as u64;
        for key in 0..fit { ready.put(key, long.clone()); }
        // The one used longest ago makes way.
        assert!(ready.get(0).is_some());
        ready.put(fit, long.clone());
        assert!(ready.get(0).is_some() && ready.get(1).is_none() && ready.get(fit).is_some());
        assert_ne!(Ready::key(b"a"), Ready::key(b"b"));
    }

    #[tokio::test]
    async fn limits() {
        let f = Fixture::new();
        let home = "192.168.1.9:5000";
        assert!(message_text(&"a".repeat(501)).is_err() && message_text(" \n ").is_err());
        assert_eq!(message_text(" Tea's\n ready ").unwrap(), "Tea's ready");
        assert!(address("tank:10200").is_ok() && address("[::1]:10200").is_ok());
        assert!(address("tank").is_err() && address("http://tank:1").is_err() && address(":1").is_err());
        for bad in [json!({}), json!({"text": "x", "audio": "AAAA"}), json!({"text": "x", "sound": "Horn.mp3"}), json!({"sound": "Horn.mp3"}), json!({"sound": "../trill.db"}), json!({"audio": "?!"}), json!({"text": "x", "players": []})] {
            assert_eq!(f.ask("POST", home, Some(f.1), bad).await.0, StatusCode::BAD_REQUEST);
        }
        let huge = json!({"audio": "A".repeat(announce::MAX_CLIP * 4 / 3 + 70_000)});
        assert_eq!(f.ask("POST", home, Some(f.1), huge).await.0, StatusCode::PAYLOAD_TOO_LARGE);
        let mut last = StatusCode::OK;
        for _ in 0..SENDS { last = f.ask("POST", home, Some(f.1), json!({"text": "x"})).await.0; }
        assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    }
}
