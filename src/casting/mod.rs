//! LAN casting. Inputs are short-lived sessions, outputs are ordinary players.
mod airplay;
mod aria;
mod output;
pub(crate) mod phone;
mod send;

use crate::{
    audio::job::Resampler,
    server::Server,
    shared::{RATE, Tee},
};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, watch};

type Result<T> = std::result::Result<T, crate::audio::source::Error>;
pub(crate) const MAX_INPUTS: usize = 32;
const ARIA: &str = "_audiocast._tcp.local.";
const AIR: &str = "_airplay._tcp.local.";
const RAOP: &str = "_raop._tcp.local.";

pub fn is_output(model: &str) -> bool {
    matches!(model, "airplay" | "ariacast")
}

fn local(ip: IpAddr) -> bool {
    crate::security::net_contains("home", ip)
}

/// Only the selected players get the capability to read this live session.
/// Old plans hold weak references, so a stopped input cannot be reopened.
pub(crate) struct Input {
    pub tee: Arc<Tee>,
    pub rate: u32,
    pub token: String,
    pub signed_in: bool,
}
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input").field("rate", &self.rate).finish_non_exhaustive()
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        self.tee.finish();
    }
}

#[derive(Clone)]
struct Target {
    server: Arc<Server>,
    id: String,
    name: String,
    hw: [u8; 6],
}

impl Target {
    fn parse(server: Arc<Server>, entry: &str, kind: &str) -> Option<Self> {
        let (id, name) = destination(entry)?;
        let hash = Sha256::digest(format!("{}:{kind}:{id}", server.uuid));
        let hw = [2, 0x74, hash[0], hash[1], hash[2], hash[3]];
        Some(Self { server, id, name: name.to_owned(), hw })
    }

    // A bounded queue decouples network callbacks from the playback actor.
    fn input(&self, source: &'static str, rate: u32, mut metadata: watch::Receiver<String>) -> mpsc::Sender<Bytes> {
        let (tx, mut rx) = mpsc::channel(64);
        let server = self.server.clone();
        let id = self.id.clone();
        tokio::spawn(async move {
            let Ok(Some(first)) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await else { return };
            let tee = Tee::new();
            tee.push(first);
            let stream = tee.clone();
            let Some((m, seq)) = server.call(move |c| c.start_input(&id, source, rate, stream)).await else {
                tracing::info!("{source} session declined by room policy or player unavailable");
                return;
            };
            let mut check = tokio::time::interval(Duration::from_millis(500));
            let mut last = tokio::time::Instant::now();
            let mut title = String::new();
            loop {
                tokio::select! {
                    b=rx.recv()=>match b {
                        Some(bytes)=> {tee.push(bytes); last=tokio::time::Instant::now();}
                        None=>break,
                    },
                    _=check.tick()=>{
                        if last.elapsed()>Duration::from_secs(20) {break}
                        let room=m.clone();
                        let current=metadata.borrow_and_update().clone();
                        let update=(current!=title && !current.is_empty()).then(||current.clone());
                        title=current;
                        if !server.call(move |c|{
                            if let Some(t)=update {c.input_title(&room,seq,t);}
                            c.input_active(&room,seq)
                        }).await {break}
                    }
                }
            }
            tee.finish();
            server
                .call(move |c| {
                    if c.input_active(&m, seq) {
                        c.stop_group(&m)
                    }
                })
                .await;
        });
        tx
    }
}

fn label(title: Option<&str>, artist: Option<&str>) -> String {
    [artist, title]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" — ")
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.).collect()
}
fn pcm(samples: &[f32], gain: f32) -> Bytes {
    samples.iter().flat_map(|s| ((s * gain * 32768.).round() as i16).to_le_bytes()).collect::<Vec<_>>().into()
}

pub fn start(server: Arc<Server>) {
    let own = Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new()));
    if server.cfg.cast.airplay_players || server.cfg.cast.ariacast_players {
        tokio::spawn(output::discover(server.clone(), own.clone()));
    }
    tokio::spawn(receivers(server, own));
}

type OwnIds = Arc<parking_lot::Mutex<std::collections::HashSet<String>>>;

// Reconcile live names and connections without restarting unrelated rooms.
async fn receivers(server: Arc<Server>, own: OwnIds) {
    let mut running =
        std::collections::HashMap::<String, (String, u16, watch::Sender<bool>, tokio::task::JoinHandle<()>)>::new();
    loop {
        let wanted = server
            .call(|c| {
                c.players
                    .iter()
                    .filter(|(id, p)| p.prefs.casting == Some(true) && c.connected(id))
                    .map(|(id, p)| {
                        // RAOP prefixes the 63-byte DNS label with a hardware address.
                        let mut name = p.name.trim().to_string();
                        name.truncate(name.floor_char_boundary(49));
                        (id.clone(), name)
                    })
                    .collect::<std::collections::BTreeMap<_, _>>()
            })
            .await;
        for id in running.keys().cloned().collect::<Vec<_>>() {
            if wanted.get(&id) != Some(&running[&id].0) || running[&id].3.is_finished() {
                let (_, _, stop, task) = running.remove(&id).unwrap();
                let _ = stop.send(true);
                let _ = task.await;
            }
        }
        for (id, name) in wanted {
            if running.contains_key(&id) {
                continue;
            }
            let Some(slot) = (0..MAX_INPUTS as u16).find(|i| !running.values().any(|r| r.1 == *i)) else { break };
            let entry = format!("{id}={name}");
            let Some(air) = Target::parse(server.clone(), &entry, AIR) else { continue };
            let Some(aria) = Target::parse(server.clone(), &entry, ARIA) else { continue };
            for t in [&air, &aria] {
                own.lock().insert(t.hw.iter().map(|x| format!("{x:02x}")).collect::<String>());
            }
            let (stop, rx) = watch::channel(false);
            let task = tokio::spawn(async move {
                tokio::join!(
                    async {
                        if let Err(e) = airplay::receive(air, 7000 + slot, rx.clone()).await {
                            tracing::warn!("AirPlay receiver: {e}");
                        }
                    },
                    async {
                        if let Err(e) = aria::receive(aria, 12889 + slot, rx.clone()).await {
                            tracing::warn!("AriaCast receiver: {e}");
                        }
                    }
                );
            });
            running.insert(id, (name, slot, stop, task));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests;

pub(crate) fn destination(entry: &str) -> Option<(String, &str)> {
    let (id, name) = entry.split_once('=')?;
    let id = id.trim().to_lowercase();
    let name = name.trim();
    if id.len() != 17
        || id.split(':').count() != 6
        || !id.split(':').all(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || name.is_empty()
        || name.len() > 49
        || name.chars().any(char::is_control)
    {
        return None;
    }
    Some((id, name))
}
