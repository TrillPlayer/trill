//! Library and agent settings edited in the browser. Saving goes through
//! `config::edit`, which writes them into the config file; this only decides
//! which settings each page offers and applies what can change straight away.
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
    "library.classical_dirs",
    "library.watch",
    "library.intake",
    "library.music_inbox",
    "library.audiobook_inbox",
    "library.deleted_albums_dir",
    "library.artwork_cache_dir",
    "lyrics.cache_dir",
    "lyrics.explicit_words",
];

/// The settings the Agent page edits. The API key is saved on its own (see
/// [`save_api_key`]) and never sent back; only whether there is one.
const ASSISTANT: &[&str] = &[
    "assistant.backend",
    "assistant.model",
    "assistant.effort",
    "assistant.command",
];
const BACKENDS: &[&str] = &["claude", "codex", "copilot", "api", "off"];
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// The key file Trill writes for a key pasted into the Agent page, beside
/// the config file.
const KEY_FILE: &str = "anthropic-key";

const CASTING: &[&str] = &[
    "cast.airplay_players", "cast.ariacast_players", "cast.enabled",
];

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/settings/library", get(api_get).put(api_put))
        .route("/api/settings/assistant", get(assistant_get).put(assistant_put))
        .route("/api/settings/casting", get(casting_get).put(casting_put))
        .route("/api/restart", post(api_restart))
}

fn pointer<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.pointer(&format!("/{}", key.replace('.', "/"))).unwrap_or(&Value::Null)
}

/// Each setting's value in the file (what Trill will use from its next
/// start), the value running now, and whether it can be changed here.
async fn overview(server: &Arc<Server>) -> Value {
    let cfg = &server.cfg;
    let mut out = settings_of(server, EDITABLE).await;
    out["defaults"] = json!({
        "library.deleted_albums_dir": cfg.data_dir.join("removed-albums"),
        "library.artwork_cache_dir": cfg.data_dir.join("artwork"),
        "lyrics.cache_dir": cfg.data_dir.join("lyrics"),
    });
    out
}

/// `keys` as they are in the file and running now, and whether a restart is
/// needed to apply them.
pub(super) async fn settings_of(server: &Arc<Server>, keys: &[&'static str]) -> Value {
    let cfg = &server.cfg;
    let running = serde_json::to_value(cfg).unwrap_or(Value::Null);
    let file = cfg.source.as_ref().and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| crate::config::parse(&t).ok())
        .and_then(|(c, _)| serde_json::to_value(c).ok());
    let settings: Vec<Value> = keys.iter().map(|&key| {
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
pub(super) struct Change {
    /// Setting -> new value; null puts the default back.
    pub(super) set: serde_json::Map<String, Value>,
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

async fn casting_get(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    Json(settings_of(&server, CASTING).await).into_response()
}

async fn casting_put(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(change): Json<Change>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let refuse = |error: String| (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response();
    let Some(file) = &server.cfg.source else { return refuse("No configuration file".into()); };
    for (key, value) in &change.set {
        if !CASTING.contains(&key.as_str()) { return refuse("Unknown casting option".into()); }
        if !value.is_boolean() { return refuse("Expected a discovery switch".into()); }
    }
    let edits = change.set.into_iter().collect::<Vec<_>>();
    if let Err(e) = crate::config::edit::set_many(file, &edits, &server.cfg.overridden) { return refuse(e); }
    let mut out = settings_of(&server, CASTING).await;
    out["ok"] = json!(true);
    Json(out).into_response()
}

/// Blank text and blank list entries mean "not set".
pub(super) fn tidy(v: Value) -> Value {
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

// ------------------------------------------------------------------ agent

/// The Agent page: the backend, model, effort and command, plus whether an
/// API key is set and where it comes from (never the key itself).
async fn assistant_overview(server: &Arc<Server>) -> Value {
    let mut keys = ASSISTANT.to_vec();
    keys.push("assistant.api_key_file");
    let mut out = settings_of(server, &keys).await;
    let settings = out["settings"].as_array().cloned().unwrap_or_default();
    let file_key = settings.iter().find(|s| s["key"] == "assistant.api_key_file")
        .and_then(|s| s["value"].as_str().map(std::path::PathBuf::from));
    let in_file = file_key.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|k| !k.trim().is_empty());
    let in_env = std::env::var("ANTHROPIC_API_KEY").is_ok_and(|k| !k.trim().is_empty());
    out["api_key"] = json!({
        "source": if in_file { Some("file") } else if in_env { Some("env") } else { None },
        "file": file_key,
        "missing_file": file_key.is_some() && !in_file,
    });
    out["status"] = crate::assistant::describe(server);
    out["choices"] = json!({"assistant.backend": BACKENDS, "assistant.effort": EFFORTS});
    out["agents"] = crate::assistant::installed_agents();
    out["defaults"] = json!({"assistant.backend": "claude", "assistant.command": "claude", "assistant.model": "", "assistant.effort": "medium"});
    out
}

async fn assistant_get(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    Json(assistant_overview(&server).await).into_response()
}

#[derive(Deserialize)]
struct AssistantChange {
    #[serde(default)]
    set: serde_json::Map<String, Value>,
    /// A new Claude API key; blank removes the saved one. Absent: unchanged.
    #[serde(default)]
    api_key: Option<String>,
}

async fn assistant_put(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(change): Json<AssistantChange>) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let refuse = |error: String| (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response();
    let Some(file) = server.cfg.source.clone() else {
        return refuse("Trill was started without --config, so there's no file to save settings in.".into());
    };
    if let Some(key) = change.set.keys().find(|k| !ASSISTANT.contains(&k.as_str())) {
        return refuse(format!("{key} can't be changed here. Edit {} instead.", file.display()));
    }
    let mut edits: Vec<(String, Value)> = change.set.into_iter().map(|(k, v)| (k, tidy(v))).collect();
    for (key, value, allowed) in [("assistant.backend", BACKENDS), ("assistant.effort", EFFORTS)].iter()
        .filter_map(|(k, allowed)| edits.iter().find(|(e, _)| e == k).map(|(k, v)| (k, v, allowed))) {
        if let Some(v) = value.as_str() && !allowed.contains(&v) {
            return refuse(format!("{key} can be {}", allowed.join(", ")));
        }
    }
    let mut key_changed = false;
    if let Some(key) = change.api_key {
        match save_api_key(server.cfg.assistant.api_key_file.as_deref(), &file, key.trim()) {
            Ok((setting, changed)) => {
                key_changed = changed;
                edits.push(("assistant.api_key_file".into(), setting));
            }
            Err(error) => return refuse(error),
        }
    }
    let saved = match crate::config::edit::set_many(&file, &edits, &server.cfg.overridden) {
        Ok(saved) => saved,
        Err(error) => return refuse(error),
    };
    let mut out = assistant_overview(&server).await;
    out["ok"] = json!(true);
    out["saved"] = json!(saved);
    out["key_changed"] = json!(key_changed);
    Json(out).into_response()
}

/// Write a pasted API key into `anthropic-key` beside the config file
/// (readable by Trill's user only), or remove that file for a blank key.
/// Returns the value for `assistant.api_key_file` and whether the key changed.
/// A key file named in the config somewhere else is left alone; the setting
/// just stops pointing at it.
fn save_api_key(configured: Option<&std::path::Path>, config: &std::path::Path, key: &str) -> Result<(Value, bool), String> {
    let dir = config.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let path = dir.join(KEY_FILE);
    if key.is_empty() {
        if configured == Some(path.as_path()) && path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("Couldn't remove {}: {e}", path.display()))?;
        }
        return Ok((Value::Null, configured.is_some()));
    }
    if key.len() > 512 || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("That doesn't look like an API key: paste just the key, on one line.".into());
    }
    if std::fs::read_to_string(&path).is_ok_and(|old| old.trim() == key) {
        return Ok((json!(path), false));
    }
    use std::io::Write;
    let tmp = dir.join(format!(".{KEY_FILE}.saving-{}", std::process::id()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&tmp)?;
        #[cfg(unix)]
        f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        f.write_all(key.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Couldn't save the key in {}: {e}", path.display()));
    }
    Ok((json!(path), true))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromecast_discovery_is_independent() {
        let key = "cast.enabled";
        assert!(CASTING.contains(&key));
        let before = "[cast]\nairplay_players = true\nariacast_players = true\n";
        let after = crate::config::edit::edit_text(before, &[(key.into(), json!(false))], &[]).unwrap();
        let cast = crate::config::parse(&after).unwrap().0.cast;
        assert!(!cast.enabled && cast.airplay_players && cast.ariacast_players);
    }

    #[test]
    fn api_key_is_saved_privately_and_removed() {
        let dir = std::env::temp_dir().join(format!("trill-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("trill.toml");
        let key = dir.join(KEY_FILE);
        assert!(save_api_key(None, &config, "two words").is_err());
        let (setting, changed) = save_api_key(None, &config, "sk-ant-test").unwrap();
        assert!(changed);
        assert_eq!(setting, json!(key));
        assert_eq!(std::fs::read_to_string(&key).unwrap(), "sk-ant-test\n");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&key).unwrap().permissions()) & 0o777, 0o600);
        assert!(!save_api_key(Some(&key), &config, "sk-ant-test").unwrap().1);
        // Someone else's key file is only forgotten, never deleted.
        let other = dir.join("mine");
        std::fs::write(&other, "x").unwrap();
        assert_eq!(save_api_key(Some(&other), &config, "").unwrap(), (Value::Null, true));
        assert!(other.exists() && key.exists());
        save_api_key(Some(&key), &config, "").unwrap();
        assert!(!key.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
