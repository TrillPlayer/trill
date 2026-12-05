//! Host adapter for the separately installed, same-machine Spotify Soloist.

use super::Plugin;
use crate::{library::Kind, queue::Item, server::Server};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::{Semaphore, oneshot},
    time::Instant,
};

mod catalogue;
mod paired;
pub mod room;

const MAX_STATE: usize = 12 * 1024;
const STARTING: &str = "Soloist is starting";
const DISABLED: &str = "Spotify is disabled";
const RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(60);

pub struct Soloist {
    binary: Result<PathBuf, &'static str>,
    managed_data: Option<PathBuf>,
    port: Mutex<Result<u16, &'static str>>,
    control: Semaphore,
    sink: Mutex<Option<String>>,
    routes: tokio::sync::Mutex<()>,
    routed: Mutex<Option<Arc<room::Room>>>,
    pub catalogue: catalogue::Catalogue,
}

impl Soloist {
    pub fn from_env(data: &Path) -> Self {
        let home = std::env::home_dir();
        let binary = if let Some(path) = std::env::var_os("TRILL_SOLOIST_BINARY") {
            let path = PathBuf::from(path);
            path.is_absolute()
                .then_some(path)
                .ok_or("Set TRILL_SOLOIST_BINARY to an absolute path")
        } else {
            let in_home = home.as_ref().map(|home| home.join("bin/soloist"));
            let path = std::env::var_os("PATH").unwrap_or_default();
            let in_path = std::env::split_paths(&path)
                .filter(|path| path.is_absolute())
                .map(|path| path.join("soloist"));
            in_home
                .clone()
                .into_iter()
                .chain(in_path)
                .find(|path| path.is_file())
                .or(in_home)
                .ok_or("Install Spotify Soloist or set TRILL_SOLOIST_BINARY")
        };
        let (managed_data, port) = if let Some(port) = std::env::var_os("TRILL_SOLOIST_PORT") {
            // Preserve support for an independently managed loopback daemon.
            (
                None,
                port.to_str()
                    .and_then(|p| p.parse::<u16>().ok())
                    .filter(|p| *p > 0)
                    .ok_or("Set TRILL_SOLOIST_PORT to the local Soloist control port"),
            )
        } else {
            let data = std::env::var_os("TRILL_SOLOIST_DATA_DIR")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("XDG_DATA_HOME")
                        .filter(|s| !s.is_empty())
                        .map(|path| PathBuf::from(path).join("soloist"))
                })
                .or_else(|| home.map(|home| home.join(".local/share/soloist")))
                .filter(|path| path.is_absolute());
            let status = if data.is_some() {
                STARTING
            } else {
                "Set TRILL_SOLOIST_DATA_DIR to an absolute path"
            };
            (data, Err(status))
        };
        Self {
            binary,
            managed_data,
            port: Mutex::new(port),
            control: Semaphore::new(1),
            sink: Mutex::new(None),
            routes: tokio::sync::Mutex::new(()),
            routed: Mutex::new(None),
            catalogue: catalogue::Catalogue::load(data),
        }
    }

    pub async fn supervise(
        &self,
        plugin: &Plugin,
        server_name: &str,
        mut shutdown: oneshot::Receiver<()>,
    ) {
        let (Ok(binary), Some(data)) = (&self.binary, &self.managed_data) else {
            return;
        };
        let name = format!("{server_name} Spotify");
        let mut changes = plugin.revision.subscribe();
        let mut retry = RETRY;
        loop {
            let generation = *changes.borrow_and_update();
            if !plugin.authorized(generation, "soloist") {
                *self.port.lock() = Err(DISABLED);
                retry = RETRY;
                tokio::select! {
                    _ = &mut shutdown => return,
                    _ = changes.changed() => continue,
                }
            }

            *self.port.lock() = Err(STARTING);
            let started = Instant::now();
            let sink = room::Sink::load().await;
            let mut command = Command::new(binary);
            command
                .args(["--device-name", &name, "--ws", "127.0.0.1:0", "--data-dir"])
                .arg(data)
                .env_remove("SOLOIST_API_KEY")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Some(sink) = &sink {
                command
                    .args(["--audio-device", &sink.name])
                    .env("PULSE_SINK", &sink.name);
            }
            let result = {
                let installation = plugin.state.lock();
                if !plugin.ready(&installation)
                    || !installation.grants.contains("soloist")
                    || *plugin.revision.borrow() != generation
                {
                    None
                } else {
                    Some(command.spawn())
                }
            };
            let Some(result) = result else {
                if let Some(sink) = sink {
                    sink.close().await;
                }
                continue;
            };
            let error = match result {
                Ok(mut child) => {
                    let pid = child.id().expect("newly spawned Soloist child");
                    let mut ready = false;
                    let mut probe = tokio::time::interval(Duration::from_millis(150));
                    let result = loop {
                        tokio::select! {
                            _ = &mut shutdown => {
                                *self.port.lock() = Err(DISABLED);
                                *self.sink.lock() = None;
                                stop_child(&mut child).await;
                                if let Some(sink) = sink { sink.close().await; }
                                return;
                            }
                            _ = changes.changed() => {
                                if !plugin.active() { break None; }
                            }
                            result = child.wait() => {
                                let code = result.ok().and_then(|status| status.code());
                                tracing::warn!(?code, "managed Soloist exited");
                                break Some(match code {
                                    Some(10) => "Soloist has expired. Install a newer build from Spotify",
                                    _ if ready => "Soloist stopped unexpectedly. Trill will retry",
                                    _ => "Soloist could not start. Check its saved API key, build version and data directory",
                                });
                            }
                            _ = probe.tick(), if !ready => {
                                if let Some(port) = discover_port(data, pid).await {
                                    *self.sink.lock() = sink.as_ref().map(|sink| sink.name.clone());
                                    *self.port.lock() = Ok(port);
                                    ready = true;
                                } else if started.elapsed() >= Duration::from_secs(10) {
                                    break Some("Soloist did not open its local control port. Trill will retry");
                                }
                            }
                        }
                    };
                    *self.port.lock() = Err(result.unwrap_or(DISABLED));
                    *self.sink.lock() = None;
                    stop_child(&mut child).await;
                    if let Some(sink) = sink {
                        sink.close().await;
                    }
                    let Some(error) = result else { continue };
                    error
                }
                Err(error) => {
                    if let Some(sink) = sink {
                        sink.close().await;
                    }
                    tracing::warn!(%error, "starting managed Soloist");
                    "Trill could not start Soloist. Check that the installed binary is executable"
                }
            };
            *self.port.lock() = Err(error);
            if started.elapsed() >= Duration::from_secs(60) {
                retry = RETRY;
            }
            tokio::select! {
                _ = &mut shutdown => return,
                _ = changes.changed() => retry = RETRY,
                _ = tokio::time::sleep(retry) => retry = (retry * 2).min(MAX_RETRY),
            }
        }
    }
}

async fn discover_port(data: &Path, pid: u32) -> Option<u16> {
    if tokio::fs::read_to_string(data.join("soloist.pid"))
        .await
        .ok()?
        .trim()
        .parse()
        != Ok(pid)
        || tokio::fs::read_to_string(data.join("ws.addr"))
            .await
            .ok()?
            .trim()
            != "127.0.0.1"
    {
        return None;
    }
    tokio::fs::read_to_string(data.join("ws.port"))
        .await
        .ok()?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
}

async fn stop_child(child: &mut Child) {
    if let Some(pid) = child.id() {
        // Soloist handles SIGTERM and cleans up its runtime files.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    State,
    Pair,
    PairStatus,
    Suggestions {
        player: String,
    },
    Search {
        term: String,
    },
    Play {
        link: String,
    },
    Route {
        player: String,
        link: Option<String>,
        title: Option<String>,
    },
    Resume,
    Pause,
    Next,
    Previous,
}

impl Request {
    pub fn household_adults(&self) -> bool {
        matches!(
            self,
            Self::Search { .. } | Self::Suggestions { .. } | Self::Route { .. }
        )
    }

    pub fn player(&self) -> Option<&str> {
        match self {
            Self::Suggestions { player } | Self::Route { player, .. } => Some(player),
            _ => None,
        }
    }
}

pub async fn dispatch(server: &Arc<Server>, request: Request) -> Result<Value, String> {
    let plugin = server
        .plugins
        .get("spotify")
        .ok_or("Spotify is unavailable")?;
    let generation = *plugin.revision.borrow();
    if !plugin.active() {
        return Err("Enable Spotify in Settings → Plugins first".into());
    }
    if let Request::Suggestions { player } = request {
        if !plugin.authorized(generation, "queue_metadata") {
            return Err("Spotify needs permission to read queue music tags".into());
        }
        let ids = server
            .call(move |core| {
                let index = core.queue_index(&player);
                core.players
                    .get(&core.master_of(&player))
                    .into_iter()
                    .flat_map(|p| {
                        let room = p
                            .cur
                            .as_ref()
                            .and_then(|c| c.spotify.as_ref())
                            .map(|r| r.previous.lock());
                        let saved = room.as_deref().and_then(Option::as_ref);
                        let (queue, index) =
                            saved.map_or((&p.queue, index), |s| (&s.queue, s.index));
                        queue
                            .iter()
                            .skip(index.saturating_sub(8))
                            .take(20)
                            .filter_map(|item| match item {
                                Item::Track(id) => Some(*id),
                                Item::Url { .. } => None,
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
            .await;
        let lib = server.lib.clone();
        let tracks: Vec<_> = tokio::task::spawn_blocking(move || {
            lib.tracks_info(&ids).into_iter().filter(|t| t.kind == Kind::Music).map(|track| {
                json!({
                    "year": track.year,
                    "artists": track.artists.iter().map(|(_, name)| name).filter(|name| name.len() <= 100).take(2).collect::<Vec<_>>(),
                    "genres": track.genres.iter().map(|(_, name)| name).filter(|name| name.len() <= 100).take(3).collect::<Vec<_>>(),
                })
            }).collect()
        }).await.map_err(|_| "Could not read music tags")?;
        let suggestions = plugin
            .call_with_grant(
                "queue_metadata",
                json!({"operation": "suggestions", "tracks": tracks}),
            )
            .await?;
        let mut items = Vec::new();
        if server.soloist.catalogue.configured() {
            let queries = suggestions
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["query"].as_str())
                .take(2);
            let results = futures_util::future::join_all(
                queries.map(|q| server.soloist.catalogue.search(plugin, generation, q)),
            )
            .await;
            let mut seen = std::collections::HashSet::new();
            for group in results {
                for item in group? {
                    if item["kind"] == "track"
                        && item["uri"]
                            .as_str()
                            .is_some_and(|id| seen.insert(id.to_owned()))
                    {
                        items.push(item);
                    }
                }
            }
        }
        return Ok(json!({"suggestions": suggestions, "items": items}));
    }

    let args = match request {
        Request::Pair => return server.soloist.catalogue.paired.start(plugin.clone()),
        Request::PairStatus => return Ok(server.soloist.catalogue.paired.status()),
        Request::Search { term } => {
            let items = server
                .soloist
                .catalogue
                .search(plugin, generation, &term)
                .await?;
            return Ok(json!({"items": items}));
        }
        Request::State => {
            return playback(server, plugin, generation).await;
        }
        Request::Play { link } => {
            let uri = playable_uri(plugin, link).await?;
            soloist(&server.soloist, plugin, generation, &["play", &uri]).await?;
            return Ok(json!({"ok": true}));
        }
        Request::Route {
            player,
            link,
            title,
        } => {
            let uri = match link {
                Some(link) => Some(playable_uri(plugin, link).await?),
                None => None,
            };
            room::route(
                server,
                plugin,
                generation,
                player.to_ascii_lowercase(),
                uri,
                title,
            )
            .await?;
            return Ok(json!({"ok": true}));
        }
        Request::Resume => &["play"],
        Request::Pause => &["pause"],
        Request::Next => &["next"],
        Request::Previous => &["prev"],
        Request::Suggestions { .. } => unreachable!(),
    };
    soloist(&server.soloist, plugin, generation, args).await?;
    Ok(json!({"ok": true}))
}

async fn playback(server: &Server, plugin: &Arc<Plugin>, generation: u64) -> Result<Value, String> {
    let body = soloist(&server.soloist, plugin, generation, &["now", "--json"]).await?;
    let state: Value =
        serde_json::from_slice(&body).map_err(|_| "Soloist returned invalid playback data")?;
    let mut playback = plugin
        .call_with_grant("soloist", json!({"operation": "playback", "state": state}))
        .await?;
    plugin.filter_artwork(&mut playback, "image");
    Ok(playback)
}

async fn playable_uri(plugin: &Arc<Plugin>, link: String) -> Result<String, String> {
    if link.len() > 512 {
        return Err("The Spotify link is too long".into());
    }
    let uri = plugin
        .call_with_grant("soloist", json!({"operation": "play", "link": link}))
        .await?;
    uri.as_str()
        .filter(|uri| valid_uri(uri))
        .map(str::to_owned)
        .ok_or_else(|| "Invalid Spotify playback address".into())
}

fn valid_uri(uri: &str) -> bool {
    uri.strip_prefix("spotify:")
        .and_then(|uri| uri.split_once(':'))
        .is_some_and(|(kind, id)| {
            matches!(kind, "track" | "album" | "playlist" | "episode")
                && id.len() == 22
                && id.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}

async fn soloist(
    service: &Soloist,
    plugin: &Plugin,
    generation: u64,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    let binary = service.binary.as_ref().map_err(|error| *error)?;
    let port = (*service.port.lock())?;
    let _permit = tokio::time::timeout(Duration::from_secs(4), service.control.acquire())
        .await
        .map_err(|_| "Soloist is busy")?
        .map_err(|_| "Soloist is unavailable")?;
    let mut command = Command::new(binary);
    command
        .arg("ctl")
        .args(args)
        .args(["--ws", &format!("127.0.0.1:{port}")])
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = {
        let installation = plugin.state.lock();
        if !plugin.ready(&installation)
            || !installation.grants.contains("soloist")
            || *plugin.revision.borrow() != generation
        {
            return Err("Spotify is disabled".into());
        }
        command
            .spawn()
            .map_err(|_| "Trill could not launch the Soloist control command")?
    };
    let output = child.stdout.take().ok_or("Soloist output is unavailable")?;
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut data = Vec::new();
        output.take(MAX_STATE as u64 + 1).read_to_end(&mut data).await.map_err(|_| "Could not read Soloist output")?;
        if data.len() > MAX_STATE {
            return Err("Soloist returned too much playback data".into());
        }
        match child.wait().await.map_err(|_| "Soloist control failed")?.code() {
            Some(0) => Ok(data),
            Some(2) => Err("Soloist is unreachable. Check that it is running on the configured loopback port".into()),
            Some(3) => Err("Soloist could not complete the request. Select its device in Spotify to pair, then try again".into()),
            _ => Err("Soloist rejected the control command".into()),
        }
    }).await.map_err(|_| "Soloist did not respond in time")?
}
