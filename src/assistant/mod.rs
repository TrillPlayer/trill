//! Agents in Trill: the tools (`tools`), served over MCP to outside agents
//! (`mcp`), and a built-in assistant people talk to in the web UI's Ask
//! panel (`backend` runs it: the Claude Code CLI on this machine, or the
//! Claude API).
//!
//! A conversation can turn into a DJ or tour session on a player. Trill then
//! wakes the agent itself: in a DJ session when the queue runs low or the
//! listener skips songs, in a tour at every new song.

mod backend;
pub use backend::{describe, installed_agents};
mod files;
pub mod mcp;
pub mod tools;

use crate::access::Caller;
use crate::server::Server;
use axum::Router;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

type S = State<Arc<Server>>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS assistant_sessions(id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT '',
  user TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT 'chat', player TEXT, brief TEXT NOT NULL DEFAULT '',
  backend_id TEXT, history TEXT, active INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL, updated INTEGER NOT NULL,
  started INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS assistant_messages(id INTEGER PRIMARY KEY, session INTEGER NOT NULL, at INTEGER NOT NULL,
  role TEXT NOT NULL, text TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS assistant_messages_session ON assistant_messages(session, id);
";

/// DJ and tour sessions end by themselves after this long.
const SESSION_HOURS: i64 = 4;

#[derive(Default)]
struct Live {
    /// Sessions with an agent run in progress, and what to tell them next.
    running: HashSet<i64>,
    pending: HashMap<i64, Vec<String>>,
    /// When the agent last changed a session's queue (so the song change
    /// that follows isn't taken for a skip).
    own_change: HashMap<i64, Instant>,
    /// What each player is playing: (title, started, seconds long).
    playing: HashMap<String, (String, Instant, f64)>,
    /// Skipped songs since the agent last heard, per session.
    skipped: HashMap<i64, Vec<String>>,
    last_poke: HashMap<i64, Instant>,
    /// The latest note for each player's Now Playing: (text, unix time).
    notes: HashMap<String, (String, i64)>,
}

static LIVE: LazyLock<Mutex<Live>> = LazyLock::new(Mutex::default);

pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| crate::http_client().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(600)).build().expect("HTTP client"))
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max { return s.to_string(); }
    let mut end = max;
    while !s.is_char_boundary(end) { end -= 1; }
    format!("{}… (cut short: {} more characters)", &s[..end], s.len() - end)
}

/// An admin caller for the assistant's own runs.
fn agent_caller() -> Caller {
    Caller { ip: None, mac: None, admin: true, restriction: None, user: Some(crate::agents::user("Trill assistant")), device: None }
}

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/mcp", post(mcp::handle).get(mcp::get))
        .route("/api/assistant", get(api_overview).post(api_create))
        .route("/api/assistant/notes", get(api_notes))
        .route("/api/assistant/{id}", get(api_session).post(api_say).delete(api_end))
}

pub fn start(server: Arc<Server>) {
    if let Err(e) = server.lib.db.write(|c| c.execute_batch(SCHEMA)) {
        tracing::warn!("assistant tables: {e}");
        return;
    }
    // Sessions left running by a restart carry on; long-finished ones end.
    let cutoff = now() - SESSION_HOURS * 3600;
    let _ = server.lib.db.write(|c| c.execute("UPDATE assistant_sessions SET active = 0 WHERE active = 1 AND started < ?1", [cutoff]));
    tokio::spawn(watch(server));
}

// ----------------------------------------------------------------- storage

fn add_message(server: &Server, sid: i64, role: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() { return; }
    let t = now();
    let _ = server.lib.db.write(|c| {
        c.execute("INSERT INTO assistant_messages(session, at, role, text) VALUES(?1, ?2, ?3, ?4)", params![sid, t, role, text])?;
        c.execute("UPDATE assistant_sessions SET updated = ?2 WHERE id = ?1", params![sid, t])
    });
    server.emit(None, &["assistant", &sid.to_string()]);
}

struct Session {
    id: i64,
    kind: String,
    player: Option<String>,
    brief: String,
    backend_id: Option<String>,
    history: Option<String>,
    active: bool,
}

fn load(server: &Server, sid: i64) -> Option<Session> {
    server.lib.db.read(|c| c.query_row(
        "SELECT id, kind, player, brief, backend_id, history, active FROM assistant_sessions WHERE id = ?1", [sid],
        |r| Ok(Session { id: r.get(0)?, kind: r.get(1)?, player: r.get(2)?, brief: r.get(3)?, backend_id: r.get(4)?, history: r.get(5)?, active: r.get::<_, i64>(6)? == 1 }),
    ).optional()).ok().flatten()
}

fn save_backend(server: &Server, sid: i64, backend_id: Option<&str>, history: Option<&str>) {
    let _ = server.lib.db.write(|c| c.execute(
        "UPDATE assistant_sessions SET backend_id = COALESCE(?2, backend_id), history = COALESCE(?3, history) WHERE id = ?1",
        params![sid, backend_id, history]));
}

fn player_name(server: &Server, pid: &str) -> String {
    server.lib.db.read(|c| c.query_row("SELECT json_extract(prefs, '$.name') FROM players WHERE id = ?1", [pid], |r| r.get::<_, Option<String>>(0)).optional())
        .ok().flatten().flatten().unwrap_or_else(|| pid.to_string())
}

pub(crate) fn mark_own_change(sid: i64) {
    LIVE.lock().own_change.insert(sid, Instant::now());
}

pub(crate) fn announce(server: &Server, pid: &str, sid: Option<i64>, text: &str) {
    LIVE.lock().notes.insert(pid.to_string(), (text.to_string(), now()));
    if let Some(sid) = sid { add_message(server, sid, "note", text); }
    server.emit(Some(pid), &["assistant", "note"]);
}

fn clear_note(server: &Server, pid: &str) {
    if LIVE.lock().notes.remove(pid).is_some() {
        server.emit(Some(pid), &["assistant", "note"]);
    }
}

pub(crate) fn start_session(server: &Server, sid: i64, pid: &str, kind: &str, brief: &str) -> Result<(), String> {
    // One session per player: a new one replaces any other there.
    let others: Vec<i64> = server.lib.db.read(|c| {
        let mut st = c.prepare("SELECT id FROM assistant_sessions WHERE active = 1 AND player = ?1 AND id != ?2")?;
        st.query_map(params![pid, sid], |r| r.get(0))?.collect()
    }).unwrap_or_default();
    for other in others { end_session(server, other, "another session took over the player"); }
    server.lib.db.write(|c| c.execute(
        "UPDATE assistant_sessions SET kind = ?2, player = ?3, brief = ?4, active = 1, started = ?5 WHERE id = ?1",
        params![sid, kind, pid, brief, now()])).map_err(|e| e.to_string())?;
    let what = if kind == "tour" { "Tour" } else { "DJ" };
    add_message(server, sid, "event", &format!("{what} session on {}", player_name(server, pid)));
    Ok(())
}

pub(crate) fn end_session(server: &Server, sid: i64, why: &str) {
    let player = load(server, sid).and_then(|s| s.player);
    let changed = server.lib.db.write(|c| c.execute("UPDATE assistant_sessions SET active = 0 WHERE id = ?1 AND active = 1", [sid])).unwrap_or(0);
    if changed > 0 {
        add_message(server, sid, "event", &format!("Session ended: {why}"));
        // Its note leaves the player's Now Playing with it.
        if let Some(p) = player { clear_note(server, &p); }
    }
    let mut live = LIVE.lock();
    live.skipped.remove(&sid);
    live.pending.remove(&sid);
}

/// The audit log gets every tool call that changes something.
pub(crate) fn audit_tool(ctx: &tools::Ctx, name: &str, args: &Value, result: &Result<Value, String>) {
    let reads = ["players", "search_library", "browse", "artist_info", "listening_history", "queue", "medic", "list_folder"];
    if reads.contains(&name) || name == "trill_api" && args["method"].as_str().is_none_or(|m| m == "GET") { return; }
    if name == "trill_api" {
        let method = args["method"].as_str().unwrap_or("GET");
        let path = args["path"].as_str().unwrap_or("").split('?').next().unwrap_or("");
        let outcome = if result.is_ok() { "ok" } else { "failed" };
        ctx.server.audit("agent.tool", ctx.caller.user.as_ref(), None, format!("trill_api {method} {} → {outcome}", clip(path, 300)));
        return;
    }
    let outcome = match result { Ok(_) => "ok".to_string(), Err(e) => format!("failed: {}", clip(e, 200)) };
    ctx.server.audit("agent.tool", ctx.caller.user.as_ref(), None, format!("{name} {} → {outcome}", clip(&args.to_string(), 400)));
}

// ------------------------------------------------------------------ running

/// Tell a session's agent something, and run it (or queue the message for
/// when its current run finishes).
fn poke(server: &Arc<Server>, sid: i64, text: String) {
    {
        let mut live = LIVE.lock();
        live.last_poke.insert(sid, Instant::now());
        if !live.running.insert(sid) {
            live.pending.entry(sid).or_default().push(text);
            return;
        }
    }
    let server = server.clone();
    tokio::spawn(async move {
        let mut text = text;
        loop {
            server.emit(None, &["assistant", &sid.to_string()]);
            if let Some(session) = load(&server, sid)
                && let Err(e) = backend::run(&server, &session, &text).await
            {
                add_message(&server, sid, "error", &e);
            }
            let next = {
                let mut live = LIVE.lock();
                match live.pending.remove(&sid) {
                    Some(more) if !more.is_empty() => Some(more.join("\n\n")),
                    _ => { live.running.remove(&sid); None }
                }
            };
            match next { Some(t) => text = t, None => break }
        }
        server.emit(None, &["assistant", &sid.to_string()]);
    });
}

/// Watch players with a DJ or tour session, and wake their agents.
async fn watch(server: Arc<Server>) {
    let mut bus = server.events.subscribe();
    loop {
        let event = match bus.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        let Some(pid) = event.player.clone() else { continue };
        let newsong = event.cmd.first().is_some_and(|c| c == "playlist") && event.cmd.get(1).is_some_and(|c| c == "newsong");
        let power_off = event.cmd.first().is_some_and(|c| c == "power") && event.cmd.get(1).is_some_and(|c| c == "0");
        // The queue replaced or cleared: by the agent, or by someone taking over.
        let replaced = event.cmd.first().is_some_and(|c| c == "playlist") && event.cmd.get(1).is_some_and(|c| c == "load" || c == "clear");
        // A note belongs to the song it was written for.
        if newsong { clear_note(&server, &pid); }
        if !newsong && !power_off && !replaced { continue; }
        let sessions: Vec<(i64, String, i64)> = server.lib.db.read(|c| {
            let mut st = c.prepare("SELECT id, kind, started FROM assistant_sessions WHERE active = 1 AND player = ?1")?;
            st.query_map([&pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
        }).unwrap_or_default();
        if sessions.is_empty() { continue; }
        if power_off {
            for (sid, ..) in sessions { end_session(&server, sid, "the player was switched off"); }
            continue;
        }
        if replaced {
            for (sid, ..) in sessions {
                let own = LIVE.lock().own_change.get(&sid).is_some_and(|t| t.elapsed() < Duration::from_secs(30));
                if !own { end_session(&server, sid, "something else was played"); }
            }
            continue;
        }
        let caller = agent_caller();
        let cmd: Vec<String> = ["status", "-", "1", "tags:ald"].iter().map(|s| s.to_string()).collect();
        let Ok(st) = crate::commands::execute(&server, &caller, Some(&pid), &cmd).await else { continue };
        let song = &st["playlist_loop"][0];
        let title = format!("{} - {}", song["artist"].as_str().unwrap_or("?"), song["title"].as_str().unwrap_or("?"));
        let album = song["album"].as_str().unwrap_or_default().to_string();
        let total = st["playlist_tracks"].as_i64().unwrap_or(0);
        let index = st["playlist_cur_index"].as_str().and_then(|s| s.parse::<i64>().ok()).or(st["playlist_cur_index"].as_i64()).unwrap_or(0);
        let left = (total - index - 1).max(0);
        let previous = LIVE.lock().playing.insert(pid.clone(), (title.clone(), Instant::now(), song["duration"].as_f64().unwrap_or(0.0)));
        for (sid, kind, started) in sessions {
            if now() - started > SESSION_HOURS * 3600 {
                end_session(&server, sid, &format!("{SESSION_HOURS} hours are up"));
                continue;
            }
            // A song that ended well before its time was skipped, unless
            // the agent just changed the queue itself.
            let (skips, recent_poke) = {
                let mut live = LIVE.lock();
                let own = live.own_change.get(&sid).is_some_and(|t| t.elapsed() < Duration::from_secs(15));
                if let Some((prev, at, secs)) = &previous
                    && !own && *secs > 30.0 && at.elapsed().as_secs_f64() < (secs - 15.0).min(secs * 0.8)
                {
                    live.skipped.entry(sid).or_default().push(prev.clone());
                }
                let skips = live.skipped.get(&sid).map_or(0, Vec::len);
                (skips, live.last_poke.get(&sid).is_some_and(|t| t.elapsed() < Duration::from_secs(45)))
            };
            let tour = kind == "tour";
            if !tour && !(left <= 2 && !recent_poke || skips >= 2 || left == 0) { continue; }
            let skipped = LIVE.lock().skipped.remove(&sid).unwrap_or_default();
            let mut text = format!("[Trill] Now playing on {}: {title}{}. {left} more song{} queued after it.",
                player_name(&server, &pid), if album.is_empty() { String::new() } else { format!(" (from {album})") }, if left == 1 { "" } else { "s" });
            if !skipped.is_empty() {
                text.push_str(&format!(" The listener skipped: {}.", skipped.join("; ")));
            }
            text.push_str(if tour { " Introduce this song with `announce` (a sentence or two), and keep the tour's queue going." }
                else { " Keep the set going: top up the queue in the spirit of the brief, adjusting for any skips." });
            poke(&server, sid, text);
        }
    }
}

// --------------------------------------------------------------------- HTTP

async fn admin(server: &Arc<Server>, addr: SocketAddr, headers: &HeaderMap) -> Result<Caller, Response> {
    crate::http::check_admin(server, addr, headers).await
}

fn sessions_json(server: &Server) -> Vec<Value> {
    server.lib.db.read(|c| {
        let mut st = c.prepare("SELECT id, title, kind, player, active, updated FROM assistant_sessions ORDER BY active DESC, updated DESC LIMIT 30")?;
        st.query_map([], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
            "player": r.get::<_, Option<String>>(3)?, "active": r.get::<_, i64>(4)? == 1, "updated": r.get::<_, i64>(5)?})))?.collect::<Result<Vec<Value>, _>>()
    }).unwrap_or_default().into_iter().map(|mut v: Value| {
        if let Some(p) = v["player"].as_str() { v["player_name"] = json!(player_name(server, p)); }
        v["running"] = json!(v["id"].as_i64().is_some_and(|id| LIVE.lock().running.contains(&id)));
        v
    }).collect()
}

async fn api_overview(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = admin(&server, addr, &headers).await { return r; }
    axum::Json(json!({"backend": backend::describe(&server), "sessions": sessions_json(&server)})).into_response()
}

#[derive(Deserialize)]
struct Say {
    text: String,
    /// The player the person is looking at, for "here".
    #[serde(default)]
    player: Option<String>,
    /// The page they're on ("#/album/1115") and its heading.
    #[serde(default)]
    page: Option<String>,
    #[serde(default)]
    page_title: Option<String>,
}

/// What the person is looking at, in words the agent can act on: "the album
/// The Fat of the Land by The Prodigy (album_id 1115)".
fn describe_page(server: &Server, page: &str, title: Option<&str>) -> Option<String> {
    let path = page.trim_start_matches('#').trim_start_matches('/');
    let parts: Vec<String> = path.split('/').map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy().into_owned()).collect();
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    let id = |i: usize| parts.get(i).and_then(|p| p.parse::<u32>().ok());
    let named = |what: &str| title.map(|t| format!("{what} \"{t}\""));
    let found = match parts.first().map(String::as_str).unwrap_or("") {
        "album" | "book" => id(1).and_then(|a| server.lib.album(a)).map(|al| {
            let what = if parts[0] == "book" { "audiobook" } else { "album" };
            format!("the {what} {} by {} (album_id {})", al.title, al.artist, id(1).unwrap_or_default())
        }),
        "artist" => id(1).map(|a| {
            let name: Option<String> = server.lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?1", [a], |r| r.get(0)).optional()).ok().flatten();
            format!("the artist {} (artist_id {a})", name.or(title.map(str::to_string)).unwrap_or_default())
        }),
        "radio" if parts.get(1).map(String::as_str) == Some("provider") => {
            let provider = parts.get(2).cloned().unwrap_or_default();
            match parts.get(3) {
                Some(show) => Some(format!("{} on {provider} ({show})", named("the programme").unwrap_or_else(|| "a programme".into()))),
                None => Some(format!("{provider}'s page")),
            }
        }
        "series" => Some(format!("the book series {}", parts.get(1).cloned().unwrap_or_default())),
        "search" => Some(format!("search results for \"{}\"", parts.get(1).cloned().unwrap_or_default())),
        "settings" => Some(format!("the {} settings page", parts.get(1).cloned().unwrap_or_else(|| "players".into()))),
        "now" => Some("Now Playing".into()),
        "tour" => named("the tour"),
        _ => None,
    };
    let found = found.or_else(|| named("the page"))?;
    Some(format!("{found}, at {page}"))
}

async fn api_create(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(say): axum::Json<Say>) -> Response {
    let caller = match admin(&server, addr, &headers).await { Ok(c) => c, Err(r) => return r };
    let text = say.text.trim();
    if text.is_empty() { return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Say something"}))).into_response(); }
    let title: String = text.chars().take(80).collect();
    let user = caller.user.as_ref().map(|u| u.name.clone()).unwrap_or_default();
    let t = now();
    let sid = match server.lib.db.write(|c| {
        c.execute("INSERT INTO assistant_sessions(title, user, player, created, updated) VALUES(?1, ?2, ?3, ?4, ?4)", params![title, user, say.player, t])?;
        Ok(c.last_insert_rowid())
    }) { Ok(id) => id, Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": e.to_string()}))).into_response() };
    ask(&server, sid, &caller, text, &say);
    axum::Json(json!({"id": sid})).into_response()
}

fn ask(server: &Arc<Server>, sid: i64, caller: &Caller, text: &str, say: &Say) {
    add_message(server, sid, "user", text);
    let who = caller.user.as_ref().map(|u| u.name.as_str()).unwrap_or("Someone");
    let here = say.player.as_deref().map(|p| format!(" They have the {} player selected.", player_name(server, p))).unwrap_or_default();
    let page = say.page.as_deref().and_then(|p| describe_page(server, p, say.page_title.as_deref()))
        .map(|p| format!(" They're looking at {p} (\"this\" and \"here\" usually mean it).")).unwrap_or_default();
    poke(server, sid, format!("{who} says:{here}{page}\n\n{text}"));
}

async fn api_session(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = admin(&server, addr, &headers).await { return r; }
    let Some(s) = load(&server, id) else { return StatusCode::NOT_FOUND.into_response() };
    let messages: Vec<Value> = server.lib.db.read(|c| {
        let mut st = c.prepare("SELECT at, role, text FROM (SELECT id, at, role, text FROM assistant_messages WHERE session = ?1 ORDER BY id DESC LIMIT 300) ORDER BY id")?;
        st.query_map([id], |r| Ok(json!({"at": r.get::<_, i64>(0)?, "role": r.get::<_, String>(1)?, "text": r.get::<_, String>(2)?})))?.collect()
    }).unwrap_or_default();
    axum::Json(json!({"id": s.id, "kind": s.kind, "player": s.player, "player_name": s.player.as_deref().map(|p| player_name(&server, p)),
        "brief": s.brief, "active": s.active, "running": LIVE.lock().running.contains(&id), "messages": messages})).into_response()
}

async fn api_say(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>, axum::Json(say): axum::Json<Say>) -> Response {
    let caller = match admin(&server, addr, &headers).await { Ok(c) => c, Err(r) => return r };
    if load(&server, id).is_none() { return StatusCode::NOT_FOUND.into_response(); }
    let text = say.text.trim();
    if text.is_empty() { return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Say something"}))).into_response(); }
    ask(&server, id, &caller, text, &say);
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_end(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = admin(&server, addr, &headers).await { return r; }
    end_session(&server, id, "stopped from the Ask panel");
    axum::Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct NotesQuery {
    player: String,
}

/// The assistant's latest note for a player's Now Playing (from the last
/// 10 minutes).
async fn api_notes(axum::extract::Query(q): axum::extract::Query<NotesQuery>) -> Response {
    let note = LIVE.lock().notes.get(&q.player).filter(|(_, at)| now() - at < 600).cloned();
    axum::Json(json!({"note": note.map(|(text, at)| json!({"text": text, "at": at}))})).into_response()
}
