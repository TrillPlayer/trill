//! The first-run setup wizard's API (the page is `web/setup.js`).
//!
//! The wizard runs while nobody has been set up yet, and keeps running
//! after it has created the first admin until it is finished or skipped:
//! a `setup-pending` file in the data folder says so. Installs that were
//! set up before the wizard existed never see it.
//!
//! Everything but `GET /api/setup` needs an admin, which before the first
//! person exists means the household's own network (see `access.rs`).

use super::{S, check_admin};
use crate::lyrion::{self, Found, Mapping, Source};
use crate::server::Server;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The Lyrion install read most recently, waiting to be imported.
static FOUND: Mutex<Option<Found>> = Mutex::new(None);

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/setup", get(status))
        .route("/api/setup/begin", post(begin))
        .route("/api/setup/browse", get(browse))
        .route("/api/setup/lyrion", post(read_lyrion))
        .route("/api/setup/finish", post(finish))
        .route("/api/setup/skip", post(skip))
}

fn marker(server: &Server) -> PathBuf {
    server.cfg.data_dir.join("setup-pending")
}

/// Whether the wizard should show.
pub fn needed(server: &Server) -> bool {
    crate::users::unconfigured(&server.lib.db) || marker(server).exists()
}

fn bad(message: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": message.into()}))).into_response()
}

fn trill_address(server: &Server) -> Option<String> {
    // The way out to the internet is usually the household network (a
    // private probe can pick a Docker or VPN bridge instead).
    server.cfg.network.advertise
        .or_else(|| crate::slimproto::local_ip_for("192.0.2.1:9".parse().unwrap()))
        .or_else(|| crate::slimproto::local_ip_for("10.255.255.255:9".parse().unwrap()))
        .map(|ip| ip.to_string())
}

async fn status(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let needed = needed(&server);
    if !needed || check_admin(&server, addr, &headers).await.is_err() {
        return Json(json!({"needed": needed})).into_response();
    }
    let players: Vec<Value> = server.call(|c| c.players.values().filter(|p| p.conn.is_some())
        .map(|p| json!({"id": p.id, "name": p.name, "model": p.model_name})).collect()).await;
    let cfg = &server.cfg;
    Json(json!({
        "needed": true,
        "people": crate::users::list(&server.lib.db).len(),
        "name": cfg.name,
        "music_dirs": cfg.library.music_dirs,
        "audiobook_dirs": cfg.library.audiobook_dirs,
        "fixed": cfg.overridden,
        "config_file": cfg.source,
        "uuid": server.uuid,
        "uuid_set": cfg.uuid.is_some(),
        "address": trill_address(&server),
        "ports": {"http": cfg.network.http_port, "slimproto": cfg.network.slimproto_port, "cli": cfg.network.cli_port},
        "players": players,
        "lyrion_installs": tokio::task::spawn_blocking(lyrion::find_installs).await.unwrap_or_default(),
    })).into_response()
}

/// The first admin has been made: keep the wizard going until it's done.
async fn begin(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    if !crate::users::unconfigured(&server.lib.db) && !marker(&server).exists() {
        return bad("Trill has already been set up");
    }
    if let Err(e) = std::fs::write(marker(&server), "") {
        return bad(format!("Couldn't write to the data folder {}: {e}", server.cfg.data_dir.display()));
    }
    Json(json!({"ok": true})).into_response()
}

async fn skip(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let _ = std::fs::remove_file(marker(&server));
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct BrowseQuery {
    path: Option<String>,
}

/// Folders inside a folder, and whether it holds audio, for the folder picker.
async fn browse(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<BrowseQuery>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    if !needed(&server) {
        return bad("The folder picker is only for setting up");
    }
    let path = PathBuf::from(q.path.filter(|p| !p.trim().is_empty()).unwrap_or_else(|| "/".into()));
    if !path.is_absolute() {
        return bad("Give the whole path, starting with /");
    }
    let result = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let entries = std::fs::read_dir(&path).map_err(|e| format!("Can't open {}: {e}", path.display()))?;
        let mut dirs: Vec<String> = entries.flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink() && e.path().is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        dirs.sort_by_key(|n| n.to_lowercase());
        Ok(json!({"path": path, "parent": path.parent(), "folders": dirs, "audio": count_audio(&path, 4000)}))
    }).await;
    match result {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

/// Audio files under `dir`, looking at no more than `budget` entries.
pub fn count_audio(dir: &Path, budget: usize) -> usize {
    const AUDIO: &[&str] = &["mp3", "flac", "m4a", "m4b", "aac", "ogg", "oga", "opus", "wav", "aif", "aiff", "wma", "ape", "wv", "mpc", "dsf"];
    let mut seen = 0;
    let mut found = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            seen += 1;
            if seen > budget {
                return found;
            }
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| AUDIO.contains(&x.to_lowercase().as_str())) {
                found += 1;
            }
        }
    }
    found
}

async fn read_lyrion(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(source): Json<Source>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    if !needed(&server) {
        return bad("The Lyrion import is part of setting up");
    }
    match lyrion::read(&source).await {
        Ok(found) => {
            let reply = json!({"found": found, "stats": found.stats.len()});
            *FOUND.lock() = Some(found);
            Json(reply).into_response()
        }
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct FolderChoice {
    path: String,
    /// "music" or "audiobooks".
    kind: String,
    /// The same folder as Lyrion knew it, when it came from Lyrion.
    #[serde(default)]
    lyrion: Option<String>,
}

#[derive(Deserialize)]
struct LyrionChoice {
    uuid: bool,
    #[serde(flatten)]
    choices: lyrion::import::Choices,
}

#[derive(Deserialize)]
struct Finish {
    medic: Option<crate::medic::jobs::Policy>,
    name: Option<String>,
    folders: Vec<FolderChoice>,
    lyrion: Option<LyrionChoice>,
}

async fn finish(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(f): Json<Finish>) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    let Some(user) = me.user else {
        return bad("Add yourself as the first admin before finishing");
    };
    if !needed(&server) {
        return bad("Trill has already been set up");
    }
    let Some(file) = server.cfg.source.clone() else {
        return bad("Trill was started without a config file, so the wizard can't save settings");
    };
    for folder in &f.folders {
        if !Path::new(&folder.path).is_dir() {
            return bad(format!("{} isn't a folder on this computer", folder.path));
        }
    }
    let found = FOUND.lock().clone();
    if f.lyrion.is_some() && found.is_none() {
        return bad("Read Lyrion again: Trill has restarted since");
    }

    // Settings for the config file; those fixed by a flag stay as they are.
    let dirs = |kind: &str| json!(f.folders.iter().filter(|x| x.kind == kind).map(|x| x.path.clone()).collect::<Vec<_>>());
    let mut edits = vec![
        ("library.music_dirs".to_string(), dirs("music")),
        ("library.audiobook_dirs".to_string(), dirs("audiobooks")),
    ];
    if let Some(name) = f.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        edits.push(("name".into(), json!(name)));
    }
    if let (Some(l), Some(found)) = (&f.lyrion, &found)
        && l.uuid && let Some(uuid) = &found.uuid {
        edits.push(("uuid".into(), json!(uuid)));
    }
    edits.retain(|(k, _)| !server.cfg.overridden.contains(&k.as_str()));
    let overridden = server.cfg.overridden.clone();
    let saved = match tokio::task::spawn_blocking(move || crate::config::edit::set_many(&file, &edits, &overridden)).await {
        Ok(Ok(saved)) => saved,
        Ok(Err(e)) => return bad(e),
        Err(e) => return bad(e.to_string()),
    };

    let report = match (&f.lyrion, &found) {
        (Some(l), Some(found)) => {
            let mapping = Mapping(f.folders.iter().filter_map(|x| Some((x.lyrion.clone()?, x.path.clone()))).collect());
            match lyrion::import::run(server.clone(), found, &mapping, &l.choices, user.id).await {
                Ok(r) => Some(r),
                Err(e) => return bad(e),
            }
        }
        _ => None,
    };
    if let Some(policy)=f.medic {
        if let Err(e)=crate::medic::jobs::configure(&server,&policy){return bad(e.to_string());}
        if policy.mtg {
            server.lib.db.set_setting("medic.download",Some("1"));
            if !saved.restart {crate::medic::jobs::install(server.clone());}
        }
    }
    let _ = std::fs::remove_file(marker(&server));
    *FOUND.lock() = None;
    server.audit("setup.finished", None, None, format!("Setup finished; changed {}", if saved.changed.is_empty() { "no settings".into() } else { saved.changed.join(", ") }));
    if saved.restart {
        crate::restart::when_idle(server.clone());
    }
    Json(json!({"ok": true, "changed": saved.changed, "restart": saved.restart, "report": report,
        "bedtime": crate::restart::bedtime_playing(&server).await})).into_response()
}
