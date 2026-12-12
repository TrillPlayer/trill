//! Library settings edited in the browser. Saving goes through
//! `config::edit`, which writes them into the config file; this only decides
//! which settings the page offers and applies what can change straight away.
use super::{S, check_admin};
use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};

use crate::server::Server;

/// The settings the Library page edits, in the order it shows them.
const EDITABLE: &[&str] = &[
    "library.music_dirs",
    "library.audiobook_dirs",
    "library.watch",
    "library.intake",
    "library.music_inbox",
    "library.audiobook_inbox",
    "library.deleted_albums_dir",
    "library.artwork_cache_dir",
    "lyrics.cache_dir",
    "lyrics.explicit_words",
];

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/settings/library", get(api_get).put(api_put))
        .route("/api/restart", post(api_restart))
}

fn pointer<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.pointer(&format!("/{}", key.replace('.', "/"))).unwrap_or(&Value::Null)
}

/// Each setting's value in the file (what Trill will use from its next
/// start), the value running now, and whether it can be changed here.
async fn overview(server: &Arc<Server>) -> Value {
    let cfg = &server.cfg;
    let running = serde_json::to_value(cfg).unwrap_or(Value::Null);
    let file = cfg.source.as_ref().and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| crate::config::parse(&t).ok())
        .and_then(|(c, _)| serde_json::to_value(c).ok());
    let settings: Vec<Value> = EDITABLE.iter().map(|&key| {
        let fixed = cfg.overridden.contains(&key);
        let now = pointer(&running, key).clone();
        let saved = if fixed { now.clone() } else { file.as_ref().map(|f| pointer(f, key).clone()).unwrap_or(now.clone()) };
        json!({
            "key": key, "value": saved, "running": now,
            "set_by": fixed.then(|| crate::config::edit::flag(key)),
            "live": crate::config::edit::applies_live(key),
        })
    }).collect();
    let pending = settings.iter().any(|s| !s["live"].as_bool().unwrap_or(false) && s["value"] != s["running"]);
    json!({
        "file": cfg.source,
        "settings": settings,
        "defaults": {
            "library.deleted_albums_dir": cfg.data_dir.join("removed-albums"),
            "library.artwork_cache_dir": cfg.data_dir.join("artwork"),
            "lyrics.cache_dir": cfg.data_dir.join("lyrics"),
        },
        "restart_pending": pending,
        "restart_waiting": crate::restart::pending(),
        "bedtime_playing": crate::restart::bedtime_playing(server).await,
    })
}

async fn api_get(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    Json(overview(&server).await).into_response()
}

#[derive(Deserialize)]
struct Change {
    /// Setting -> new value; null puts the default back.
    set: serde_json::Map<String, Value>,
}

async fn api_put(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(change): Json<Change>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let refuse = |error: String| (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response();
    let Some(file) = server.cfg.source.clone() else {
        return refuse("Trill was started without --config, so there's no file to save settings in.".into());
    };
    if let Some(key) = change.set.keys().find(|k| !EDITABLE.contains(&k.as_str())) {
        return refuse(format!("{key} can't be changed here. Edit {} instead.", file.display()));
    }
    let edits: Vec<(String, Value)> = change.set.into_iter().map(|(k, v)| (k, tidy(v))).collect();
    let saved = match crate::config::edit::set_many(&file, &edits, &server.cfg.overridden) {
        Ok(saved) => saved,
        Err(error) => return refuse(error),
    };
    if saved.changed.iter().any(|k| k == "lyrics.explicit_words") {
        apply_explicit_words(&server, &edits);
    }
    let mut out = overview(&server).await;
    out["ok"] = json!(true);
    out["saved"] = json!(saved);
    Json(out).into_response()
}

/// Blank text and blank list entries mean "not set".
fn tidy(v: Value) -> Value {
    match v {
        Value::String(s) if s.trim().is_empty() => Value::Null,
        Value::String(s) => Value::String(s.trim().to_string()),
        Value::Array(items) => Value::Array(items.into_iter().map(tidy).filter(|v| !v.is_null()).collect()),
        v => v,
    }
}

/// New explicit words apply at once: to new lyrics straight away, and to the
/// lyrics already in the library in the background.
fn apply_explicit_words(server: &Arc<Server>, edits: &[(String, Value)]) {
    let words: Vec<String> = edits.iter().find(|(k, _)| k == "lyrics.explicit_words")
        .and_then(|(_, v)| v.as_array().cloned()).unwrap_or_default()
        .into_iter().filter_map(|w| w.as_str().map(str::to_string)).collect();
    crate::library::explicit::configure(&words);
    let lib = server.lib.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(n) = lib.explicit_pass(&words) {
            tracing::info!("checked lyrics for the new explicit words: {n} song(s) changed");
        }
    });
}

#[derive(Deserialize)]
struct Restart {
    /// Restart even if a bedtime story is playing.
    #[serde(default)]
    now: bool,
}

async fn api_restart(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(r): Json<Restart>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let busy = crate::restart::bedtime_playing(&server).await;
    if r.now {
        crate::restart::NOW.notify_one();
    } else {
        crate::restart::when_idle(server.clone());
    }
    let message = if r.now || busy.is_empty() { "Restarting Trill…".to_string() }
        else { format!("Trill will restart when {} finish{} the bedtime story", busy.join(" and "), if busy.len() == 1 { "es" } else { "" }) };
    Json(json!({"ok": true, "message": message, "waiting_for": if r.now { vec![] } else { busy }})).into_response()
}
