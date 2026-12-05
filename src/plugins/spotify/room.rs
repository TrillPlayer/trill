//! Route Soloist's private audio sink through the normal Trill group buffer.

use super::{Plugin, playback, soloist};
use crate::{server::Server, shared::Tee};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, sync::mpsc};

pub const SOURCE: &str = "plugin:spotify:room";

pub(super) struct Sink {
    pub name: String,
    module: u32,
}

impl Sink {
    pub async fn load() -> Option<Self> {
        let name = format!("trill_spotify_{}", std::process::id());
        let output = pactl(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={name}"),
            "rate=44100",
            "channels=2",
            "sink_properties=device.description=Trill-Spotify priority.session=1",
        ])
        .await?;
        Some(Self {
            name,
            module: output.trim().parse().ok()?,
        })
    }

    pub async fn close(self) {
        let _ = pactl(&["unload-module", &self.module.to_string()]).await;
    }
}

async fn pactl(args: &[&str]) -> Option<String> {
    let child = Command::new("pactl")
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let output = tokio::time::timeout(Duration::from_secs(3), child)
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Clone, Copy, Debug)]
pub enum Control {
    Pause,
    Resume,
    Next,
    Previous,
    Seek(u32),
    Stop,
}

#[derive(Debug)]
pub struct Room {
    pub feed: Arc<Tee>,
    pub metadata: Mutex<Value>,
    pub previous: Mutex<Option<crate::core::spotify::PreviousQueue>>,
    controls: mpsc::Sender<Control>,
}

impl Room {
    pub fn control(&self, control: Control) {
        let _ = self.controls.try_send(control);
    }
}

pub(super) async fn route(
    server: &Arc<Server>,
    plugin: &Arc<Plugin>,
    generation: u64,
    player: String,
    uri: Option<String>,
    title: Option<String>,
) -> Result<(), String> {
    let _route = server.soloist.routes.lock().await;
    let sink = server.soloist.sink.lock().clone()
        .ok_or("Spotify room playback needs a managed Soloist and a working PipeWire or PulseAudio session")?;
    let check = player.clone();
    server.call(move |c| c.spotify_destination(&check)).await?;
    let state = playback(server, plugin, generation).await?;
    let mut recorder = Command::new("parec")
        .args([
            "--raw",
            "--format=s16le",
            "--rate=44100",
            "--channels=2",
            "--latency-msec=40",
        ])
        .arg(format!("--device={sink}.monitor"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Install parec to route Spotify audio to Trill players")?;
    let mut audio = recorder
        .stdout
        .take()
        .ok_or("Spotify audio capture could not open")?;
    // Ensure the monitor is reading before interrupting either room.
    let mut first = vec![0; 4096];
    tokio::time::timeout(Duration::from_secs(3), audio.read_exact(&mut first))
        .await
        .map_err(|_| "Spotify audio monitor didn't start")?
        .map_err(|_| "Spotify audio monitor closed")?;

    let (sender, receiver) = mpsc::channel(16);
    let room = Arc::new(Room {
        feed: Tee::new(),
        metadata: Mutex::new(state),
        previous: Mutex::new(None),
        controls: sender,
    });
    if let Some(old) = server.soloist.routed.lock().take() {
        old.feed.finish();
        server.core(crate::core::CoreMsg::Call(Box::new(move |c| {
            c.stop_spotify(&old)
        })));
    }

    let command = if let Some(uri) = &uri {
        vec!["play", uri]
    } else {
        vec!["play"]
    };
    soloist(&server.soloist, plugin, generation, &command).await?;
    let launch = room.clone();
    let name: String = title
        .unwrap_or_else(|| "Spotify".into())
        .chars()
        .take(160)
        .collect();
    if let Err(error) = server
        .call(move |c| c.route_spotify(&player, launch, name))
        .await
    {
        let _ = soloist(&server.soloist, plugin, generation, &["pause"]).await;
        return Err(error);
    }
    *server.soloist.routed.lock() = Some(room.clone());

    let feed = room.feed.clone();
    let capture = tokio::spawn(async move {
        let mut bytes = bytes::BytesMut::with_capacity(8192);
        loop {
            match audio.read_buf(&mut bytes).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let aligned = bytes.len() & !3;
                    feed.push(bytes.split_to(aligned).freeze());
                    bytes.reserve(4096);
                }
            }
        }
        feed.finish();
        let _ = recorder.kill().await;
    });
    tokio::spawn(follow(
        server.clone(),
        plugin.clone(),
        generation,
        room,
        receiver,
        capture,
    ));
    Ok(())
}

async fn follow(
    server: Arc<Server>,
    plugin: Arc<Plugin>,
    generation: u64,
    room: Arc<Room>,
    mut controls: mpsc::Receiver<Control>,
    mut capture: tokio::task::JoinHandle<()>,
) {
    let started = tokio::time::Instant::now();
    let mut ticks = tokio::time::interval(Duration::from_millis(1100));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let control = tokio::select! {
            _ = &mut capture => break,
            received = controls.recv() => {
                match received { Some(Control::Stop) | None => break, Some(action) => Some(action) }
            }
            _ = ticks.tick() => None,
        };
        let check = room.clone();
        if !plugin.active() || !server.call(move |c| c.spotify_is_current(&check)).await {
            break;
        }
        if let Some(control) = control {
            let _route = server.soloist.routes.lock().await;
            if !server
                .soloist
                .routed
                .lock()
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, &room))
            {
                break;
            }
            let seek;
            let argv: &[&str] = match control {
                Control::Pause => &["pause"],
                Control::Resume => &["play"],
                Control::Next => &["next"],
                Control::Previous => &["prev"],
                Control::Seek(ms) => {
                    seek = ms.to_string();
                    &["seek", &seek]
                }
                Control::Stop => unreachable!(),
            };
            if soloist(&server.soloist, &plugin, generation, argv)
                .await
                .is_ok()
            {
                let r = room.clone();
                server.call(move |c| c.spotify_transport(&r, control)).await;
            }
        } else if let Ok(state) = playback(&server, &plugin, generation).await {
            let changed = {
                let mut previous = room.metadata.lock();
                let changed =
                    previous["url"] != state["url"] || previous["status"] != state["status"];
                *previous = state;
                changed
            };
            if changed {
                let r = room.clone();
                server.call(move |c| c.spotify_metadata_changed(&r)).await;
            }
            if started.elapsed() > Duration::from_secs(5)
                && room.metadata.lock()["status"] == json!("idle")
            {
                // The same Connect account may have moved to another device.
                break;
            }
        }
    }
    room.feed.finish();
    capture.abort();
    let finished = room.clone();
    server.call(move |c| c.stop_spotify(&finished)).await;
    let _route = server.soloist.routes.lock().await;
    let owns = server
        .soloist
        .routed
        .lock()
        .as_ref()
        .is_some_and(|r| Arc::ptr_eq(r, &room));
    if owns {
        *server.soloist.routed.lock() = None;
        // Release the Spotify session when this Trill output stops.
        let _ = soloist(&server.soloist, &plugin, generation, &["pause"]).await;
    }
}
