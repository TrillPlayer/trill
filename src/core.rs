//! The player core: a single actor task owning all player runtime state.
//!
//! Everything that touches playback — slimproto events, commands from apps,
//! timers — is serialized through this actor, so there is no lock ordering to
//! get wrong and sync-group logic sees a consistent picture of every member.

use crate::library::{Library, TrackId};
use crate::parental::Denied;
use crate::queue::{Item, Queue, Role};
use crate::server::Server;
use crate::slimproto::{self, ClientMsg, Helo, Stat, Strm, StrmFormat};
use crate::state::{PlayerPrefs, SavedItem};
use crate::stream::{Caps, Plan, SourceInfo};
use bytes::Bytes;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// What a client hears when baby mode refuses an explicit song.
/// A sleep timer fades the player out over its last seconds.
const SLEEP_FADE_SECS: f32 = 20.0;
pub const BABY_MODE_REFUSAL: &str = "Explicit songs are off in baby mode";

pub enum CoreMsg {
    Connect { helo: Helo, conn_id: u64, tx: mpsc::Sender<Bytes>, ip: IpAddr },
    Disconnect { mac: String, conn_id: u64, reason: String },
    Slim { mac: String, conn_id: u64, msg: ClientMsg, at: Instant },
    Call(Box<dyn FnOnce(&mut Core) + Send>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Stop,
    Play,
    Pause,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Stop => "stop",
            Mode::Play => "play",
            Mode::Pause => "pause",
        }
    }
}

pub struct Conn {
    pub id: u64,
    pub tx: mpsc::Sender<Bytes>,
    pub ip: IpAddr,
    connected_at: Instant,
    /// Connected through the streamer (see `crate::streamer`).
    pub streamer: bool,
    // SqueezePlay refreshes volume then soft power when it first subscribes.
    startup: Option<StartupRefresh>,
}

struct StartupRefresh {
    connected: Instant,
    volume: Option<Instant>,
}

impl StartupRefresh {
    fn observe(&mut self, volume: bool, now: Instant) -> bool {
        if now.duration_since(self.connected) > Duration::from_secs(10) {
            return false;
        }
        if volume {
            self.volume.get_or_insert(now);
            return false;
        }
        self.volume.is_some_and(|sent| now.duration_since(sent) < Duration::from_secs(2))
    }
}

mod adopt;
pub use adopt::Adoption;
mod announce;
pub use announce::Force;
mod albums;
mod requests;
pub use requests::Placement;
pub(crate) mod books;
mod display;
mod forget;
mod history;
mod diagnostics;
mod network;
mod casting;
mod sync;
mod vfd;
mod steer;
pub use steer::SteerEdit;
use sync::{Clock, SyncState};

pub struct Transport {
    pub sent: VecDeque<u32>,
    pub playing_seq: Option<u32>,
    decoded_seq: Option<u32>,
    pub elapsed_ms: u32,
    pub stat_at: Instant,
    pub jiffies: u32,
    pub stream_buf: (u32, u32),
    pub output_buf: (u32, u32),
    pub ready: bool,
    pub paused: bool,
    /// The player has said where it stopped for the current pause.
    halted: bool,
    pub clock: Clock,
    pub sync: SyncState,
    /// Seek offset (ms) each stream started at, by seq.
    pub offsets: VecDeque<(u32, u32)>,
    pub signal: u16,
    pub last_status_req: Instant,
    /// Streams the player said it plays from its own copy (a download).
    pub local: VecDeque<u32>,
    waiting_since: Option<Instant>,
    history: diagnostics::History,
    network: network::LinkHealth,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

impl Transport {
    fn new() -> Self {
        let now = Instant::now();
        Transport {
            sent: VecDeque::new(),
            playing_seq: None,
            decoded_seq: None,
            elapsed_ms: 0,
            stat_at: now,
            jiffies: 0,
            stream_buf: (0, 0),
            output_buf: (0, 0),
            ready: false,
            paused: false,
            halted: false,
            clock: Clock::default(),
            sync: SyncState::default(),
            offsets: VecDeque::new(),
            signal: 0,
            last_status_req: now - Duration::from_secs(10),
            local: VecDeque::new(),
            waiting_since: None,
            history: diagnostics::History::default(),
            network: network::LinkHealth::default(),
        }
    }
    fn start_timed_out(&self, now: Instant) -> bool {
        self.waiting_since.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(120))
            && self.playing_seq.is_none() && self.output_buf.1 == 0 && self.stream_buf.1 == 0
            && !self.network.native.as_ref().is_some_and(|r| r.buffered_ms > 0 && now.saturating_duration_since(r.at).as_secs() < 5)
    }

    fn reset_stream(&mut self) {
        self.waiting_since = None;
        self.sent.clear();
        self.playing_seq = None;
        self.decoded_seq = None;
        self.ready = false;
        self.paused = false;
        self.elapsed_ms = 0;
        self.offsets.clear();
        self.sync.clear_samples();
        self.sync.rejoin_at = None;
    }
}

#[derive(Clone, Debug)]
pub struct Playing {
    input: Option<Arc<crate::casting::Input>>,
    /// An announcement is mixed into it (see `core::announce`).
    mix: Option<Arc<crate::announce::Mix>>,
    pub seq: u32,
    pub pos: usize,
    pub item: Item,
    pub offset_ms: u32,
    pub duration_ms: u32,
    pub started: bool,
    pub started_at: Option<Instant>,
    /// For remote streams: resolved URL + format once known.
    pub remote: Option<(String, StrmFormat)>,
    /// Audiobook part: (book, ms of the book before this part).
    pub book: Option<(u32, u64)>,
    /// Remote files (podcast episodes): where the fetch starts, so resuming
    /// or seeking an hour in doesn't download the first hour.
    pub from_ms: u32,
    album_listener: Option<String>,
    recorded_listener: Option<String>,
    recorded_saved_position_ms: u32,
    scrobble: Option<crate::scrobble::Progress>,
}

pub struct PlayerRt {
    pub id: String,
    pub name: String,
    pub conn: Option<Conn>,
    pub helo: Helo,
    pub model: String,
    pub model_name: String,
    pub firmware: String,
    display: Option<display::LegacyDisplay>,
    pub caps: Caps,
    pub power: bool,
    pub volume: u8,
    pub muted: bool,
    pub master: Option<String>,
    // group playback state (meaningful on group master / standalone)
    pub queue: Queue,
    pub index: usize,
    pub mode: Mode,
    pub repeat: u8,
    pub shuffle: u8,
    dj_last_attempt: Option<(u32, Instant)>,
    /// The DJ is waiting for similar artists since then, before adding songs.
    dj_waiting: Option<Instant>,
    /// When songs were last removed from the queue (see `DJ_SETTLE`).
    dj_trimmed: Option<Instant>,
    pub cur: Option<Playing>,
    pub next: Option<Playing>,
    pub sync_wait: Option<Instant>,
    // per-player transport
    pub tr: Transport,
    pub plans: VecDeque<(u32, Plan)>,
    pub sleep_at: Option<Instant>,
    /// When this player (on, connected) last stopped playing; it switches
    /// itself off after IDLE_OFF.
    pub idle_since: Option<Instant>,
    /// What the player last said of its battery, and when.
    battery: Option<(Battery, Instant)>,
    /// How early it has been starting against other leaders.
    start_bias: sync::StartBias,
    /// The last `seq_no` a SqueezePlay device (Radio, Touch, Controller)
    /// attached to a change it made. Status must echo it back, or the device
    /// assumes its change was missed and sends it again, forever.
    pub seq_no: u32,
    pub playlist_ts: f64,
    pub remote_title: Option<String>,
    interrupted: Option<(Item, u32)>,
    /// The broadcast being heard on the current live stream.
    pub radio: Option<crate::plugins::Broadcast>,
    pub denied: Option<String>,
    pub prefs: PlayerPrefs,
    pub last_account: Instant,
    /// Current audiobook listening session: (id, book, last update).
    pub book_session: Option<(i64, u32, Instant)>,
    pub bedtime_end: Option<Instant>,
    bedtime_volume_active: bool,
    /// Book time where the current listening began (for sessions).
    pub book_listen_from: Option<u64>,
    /// The listener has just done something: the session notes the place.
    book_touched: bool,
    /// A bedtime story whose starting place is still being found.
    bedtime_pick: Option<books::BedtimePick>,
}

impl PlayerRt {
    /// Whether what's playing comes from the player's own copy (a download).
    pub fn plays_local(&self) -> bool {
        self.tr.playing_seq.is_some_and(|seq| self.tr.local.contains(&seq))
    }

    /// The player reports each change at once and asks to be checked on less
    /// often while it plays alone, to spare its battery.
    fn slow_status(&self) -> bool {
        self.helo.cap("SlowStatus") == Some("1")
    }

    /// How long this player's last network report stands for, if it isn't
    /// followed by another: `usual`, or longer where reports are far apart.
    fn report_life(&self, usual: u64) -> Duration {
        Duration::from_secs(if self.slow_status() { 8 } else { usual })
    }

    pub fn local_volume(&self) -> bool {
        self.helo.cap("LocalVolume") == Some("1")
    }

    pub fn listening_volume(&self) -> u8 {
        if self.bedtime_volume_active {
            self.prefs.bedtime_volume.unwrap_or(self.volume)
        } else {
            self.volume
        }
    }
}

/// A running timer as wall-clock unix milliseconds, to save.
fn timer_to_wall(at: Instant) -> i64 {
    let now = Instant::now();
    let wall = chrono::Utc::now().timestamp_millis();
    if at >= now {
        wall + at.duration_since(now).as_millis() as i64
    } else {
        wall - now.duration_since(at).as_millis() as i64
    }
}

/// A saved timer back as an `Instant`. One that ran out while the server
/// was down (within the last 12 hours) is due now, so it still takes effect:
/// the story ends, the overnight hold starts, a sleeping player goes off.
fn timer_from_wall(until_ms: Option<i64>) -> Option<Instant> {
    let left = until_ms? - chrono::Utc::now().timestamp_millis();
    if left < -12 * 60 * 60 * 1000 {
        return None;
    }
    Some(Instant::now() + Duration::from_millis(left.max(0) as u64))
}

fn device_model(id: u8) -> (&'static str, &'static str) {
    match id {
        2 => ("squeezebox", "Squeezebox"),
        3 => ("softsqueeze", "SoftSqueeze"),
        4 => ("squeezebox2", "Squeezebox 2/3"),
        5 => ("transporter", "Transporter"),
        6 => ("softsqueeze3", "SoftSqueeze 3"),
        7 => ("receiver", "Squeezebox Receiver"),
        8 => ("squeezeslave", "SqueezeSlave"),
        9 => ("controller", "Squeezebox Controller"),
        10 => ("boom", "Squeezebox Boom"),
        11 => ("softboom", "Softboom"),
        12 => ("squeezeplay", "SqueezePlay"),
        _ => ("unknown", "Unknown player"),
    }
}

fn caps_for(helo: &Helo) -> Caps {
    let mut formats: Vec<String> = helo.caps.clone();
    let mut max_rate: u32 = helo.cap("MaxSampleRate").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut max_bits = 24;
    if formats.is_empty() {
        // Hardware players don't advertise codecs; use known capabilities.
        formats = ["flc", "pcm", "mp3", "ogg", "aif", "wma"].iter().map(|s| s.to_string()).collect();
        max_bits = 16;
        if max_rate == 0 {
            max_rate = if helo.device_id == 5 { 96000 } else { 48000 };
        }
    }
    if max_rate == 0 {
        max_rate = 48000;
    }
    Caps { formats, max_rate: max_rate.clamp(8000, 768000), max_bits }
}

/// A place to resume this close to a track's end starts the next track.
const RESUME_NEAR_END_MS: u32 = 3000;

/// How long a player may sit on and not playing before it switches off.
const IDLE_OFF: Duration = Duration::from_secs(10 * 60);

/// Songs DJ mode keeps coming up after the one playing.
const DJ_AHEAD: usize = 10;

/// DJ mode waits this long after a removal before it adds songs: adding
/// changes the queue's revision, which would refuse the listener's next tap.
const DJ_SETTLE: Duration = Duration::from_secs(5);

fn server_ms32(server: &Server, at: Instant) -> u32 {
    server.ms_at(at) as u32
}

pub struct Core {
    pub server: Arc<Server>,
    pub players: BTreeMap<String, PlayerRt>,
    seq: u32,
    dirty: HashSet<String>,
    ir_last: std::collections::HashMap<String, (u32, Instant)>,
    fades: std::collections::HashMap<String, Fade>,
    /// Announcements under way or waiting, by group master.
    announcing: BTreeMap<String, announce::Announcer>,
    /// Finished ones whose song still plays.
    announced: Vec<(String, Arc<crate::announce::Mix>)>,
    announcements: u64,
    /// Sounds playing over the music on players that can, by player.
    sounding: BTreeMap<String, announce::Sounding>,
    /// When the latest sound for each player was pressed.
    pressed: BTreeMap<String, Instant>,
}

/// Why a player has to stop, and how.
pub struct TimeUp {
    pub denied: Denied,
    pub power_off: bool,
    pub fade_secs: u8,
}

/// A parental fade-out in progress (keyed by group master).
pub struct Fade {
    start: Instant,
    secs: f32,
    targets: Vec<(String, u8)>,
    power_off: Vec<String>,
    whole_group: bool,
    msg: String,
}

pub async fn run(server: Arc<Server>, mut rx: mpsc::UnboundedReceiver<CoreMsg>) {
    let mut core = Core { server: server.clone(), players: BTreeMap::new(), seq: fastrand::u32(1..1 << 20), dirty: HashSet::new(), ir_last: Default::default(), fades: Default::default(),
        announcing: Default::default(), announced: vec![], announcements: 0, sounding: Default::default(), pressed: Default::default() };
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut n: u64 = 0;
    loop {
        tokio::select! {
            msg = rx.recv() => {
                let Some(msg) = msg else { break };
                let started = Instant::now();
                let what = match &msg {
                    CoreMsg::Connect { .. } => "a player connecting",
                    CoreMsg::Disconnect { .. } => "a player leaving",
                    CoreMsg::Slim { .. } => "a player message",
                    CoreMsg::Call(_) => "",
                };
                core.handle(msg);
                stalled(started, what);
            }
            _ = tick.tick() => {
                n += 1;
                let started = Instant::now();
                core.tick(n);
                stalled(started, "the timer");
            }
        }
        let started = Instant::now();
        core.flush_dirty();
        stalled(started, "status updates");
    }
}

/// Everything players do passes through the core one message at a time:
/// note anything that holds it up long enough to disturb their timing.
fn stalled(started: Instant, what: &str) {
    let took = started.elapsed();
    if !what.is_empty() && took > Duration::from_millis(25) {
        tracing::debug!(target: "trill::slow", "core busy {} ms on {what}", took.as_millis());
    }
}

impl Core {
    fn handle(&mut self, msg: CoreMsg) {
        match msg {
            CoreMsg::Connect { helo, conn_id, tx, ip } => self.on_connect(helo, conn_id, tx, ip),
            CoreMsg::Disconnect { mac, conn_id, reason } => self.on_disconnect(&mac, conn_id, &reason),
            CoreMsg::Slim { mac, conn_id, msg, at } => {
                if self.players.get(&mac).and_then(|p| p.conn.as_ref()).map(|c| c.id) != Some(conn_id) {
                    return;
                }
                self.on_slim(&mac, msg, at)
            }
            CoreMsg::Call(f) => f(self),
        }
    }

    // ------------------------------------------------------------ helpers

    fn notify(&self, id: &str, cmd: &[&str]) {
        self.server.emit(Some(id), cmd);
    }

    fn mark(&mut self, id: &str) {
        self.dirty.insert(id.to_string());
    }

    fn send(&self, id: &str, b: Bytes) {
        if let Some(c) = self.players.get(id).and_then(|p| p.conn.as_ref()) {
            let _ = c.tx.try_send(b);
        }
    }

    pub fn connected(&self, id: &str) -> bool {
        self.players.get(id).map(|p| p.conn.is_some()).unwrap_or(false)
    }

    /// The id of the group master for a player (itself when not synced).
    pub fn master_of(&self, id: &str) -> String {
        match self.players.get(id).and_then(|p| p.master.clone()) {
            Some(m) if self.players.contains_key(&m) => m,
            _ => id.to_string(),
        }
    }

    /// All group members (master first) regardless of connection state.
    pub fn group(&self, m: &str) -> Vec<String> {
        let mut v = vec![m.to_string()];
        for (id, p) in &self.players {
            if p.master.as_deref() == Some(m) && id != m {
                v.push(id.clone());
            }
        }
        v
    }

    /// Members that should currently produce audio.
    fn active_members(&self, m: &str) -> Vec<String> {
        self.group(m).into_iter().filter(|id| self.players.get(id).map(|p| p.conn.is_some() && p.power).unwrap_or(false)).collect()
    }

    fn new_seq(&mut self) -> u32 {
        self.seq = self.seq.wrapping_add(1).max(1);
        self.seq
    }

    fn lib(&self) -> Arc<Library> {
        self.server.lib.clone()
    }

    fn listened_today(&self, id: &str) -> u32 {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        self.players.get(id).map(|p| if p.prefs.listened.0 == today { p.prefs.listened.1 } else { 0 }).unwrap_or(0)
    }

    /// Parental time checks for all active members.
    /// Is this player allowed to play right now? On denial, also returns
    /// whether it should be switched off and how long to fade out.
    fn player_time_check(&self, id: &str) -> Result<(), TimeUp> {
        let prof = self.server.profile_for_player(id).map(|(_, p)| p);
        let now = chrono::Utc::now().timestamp();
        let denied = self.server.state.lock().players.get(id).and_then(|p| {
            if crate::parental::timer_blocks(p.stop_at, p.resume_at, now) {
                Some(Denied::Timer)
            } else if p.bedtime_off_until.is_some_and(|until| now < until) {
                Some(Denied::Bedtime)
            } else {
                None
            }
        });
        if let Some(denied) = denied {
            return Err(TimeUp { denied, power_off: true, fade_secs: prof.as_ref().map(|p| p.fade_secs).unwrap_or(10) });
        }
        if let Some(prof) = prof {
            prof.check_time(self.listened_today(id))
                .map_err(|d| TimeUp { denied: d, power_off: prof.power_off, fade_secs: prof.fade_secs })?;
        }
        Ok(())
    }

    /// Switched off with nothing playing in its group (paused counts as
    /// not playing).
    pub fn switched_off_idle(&self, id: &str) -> bool {
        let m = self.master_of(id);
        self.players.get(id).is_some_and(|p| !p.power)
            && self.players.get(&m).is_none_or(|p| p.mode != Mode::Play)
    }

    pub fn check_power_on(&self, id: &str) -> Result<(), &'static str> {
        match self.player_time_check(id) {
            Err(t) if t.power_off => Err(t.denied.message()),
            _ => Ok(()),
        }
    }

    fn time_check(&self, m: &str) -> Result<(), (String, Denied)> {
        for id in self.active_members(m) {
            self.player_time_check(&id).map_err(|t| (id.clone(), t.denied))?;
        }
        Ok(())
    }

    fn item_allowed(&self, item: &Item, members: &[String]) -> Result<(), Denied> {
        // Baby mode never plays explicit songs, however they were queued.
        if let Item::Track(t) = item
            && members.first().is_some_and(|m| self.baby_mode(m))
            && self.lib().track(*t).is_some_and(|t| t.explicit())
        {
            return Err(Denied::Content);
        }
        for id in members {
            match item {
                Item::Url { url, .. } => {
                    let profile = self.server.profile_for_player(id).map(|(_, profile)| profile);
                    if let Some(denied) = crate::plugins::radio::denied_source(
                        &self.server.plugins, &self.server.lib, url, profile.as_slice()
                    ) {
                        return Err(denied);
                    }
                }
                Item::Track(t) => {
                    if let Some(v) = self.server.view_for_player(id)
                        && !v.tracks.get(*t) {
                            return Err(Denied::Content);
                        }
                }
            }
        }
        Ok(())
    }

    pub fn item_title(&self, item: &Item) -> String {
        match item {
            Item::Track(t) => {
                self.lib().track(*t).map(|tr| tr.title).unwrap_or_default()
            }
            Item::Url { title, url } => if title.is_empty() { url.clone() } else { title.clone() },
        }
    }

    // ------------------------------------------------------------ connection lifecycle

    pub(crate) fn on_connect(&mut self, helo: Helo, conn_id: u64, tx: mpsc::Sender<Bytes>, ip: IpAddr) {
        self.connect_player(helo, conn_id, tx, ip, false);
    }

    /// `adopting`: the player is still playing what a previous server
    /// process sent it, so leave its stream alone (see `adopt`).
    fn connect_player(&mut self, helo: Helo, conn_id: u64, tx: mpsc::Sender<Bytes>, ip: IpAddr, adopting: bool) {
        let mac = helo.mac.clone();
        let (model, model_name) = device_model(helo.device_id);
        let model = helo.cap("Model").map(|s| s.to_string()).unwrap_or_else(|| model.to_string());
        let model_name = helo.cap("ModelName").map(|s| s.to_string()).unwrap_or_else(|| model_name.to_string());
        let firmware = helo.cap("Firmware").map(|s| s.to_string()).unwrap_or_else(|| helo.revision.to_string());
        let caps = caps_for(&helo);
        let lib = self.lib();
        let is_new = !self.players.contains_key(&mac);
        if is_new {
            let mut prefs = self.server.state.lock().players.get(&mac).cloned().unwrap_or_default();
            let items: Vec<Item> = prefs
                .queue
                .iter()
                .filter_map(|s| s.to_item(&lib))
                .collect();
            let complete = items.len() == prefs.queue.len();
            // A missing file shifts queue indices. Never resume a different item.
            if !complete {
                prefs.resume = None;
            }
            let queue = if complete {
                Queue::restore(items, prefs.queue_order.clone(), prefs.shuffle > 0, prefs.album_plays.clone(), prefs.queue_context.clone())
            } else {
                Queue::from_items(items)
            };
            let name = prefs.name.clone().or_else(|| prefs.cast_device.as_ref().and(prefs.last_name.clone())).unwrap_or_else(|| {
                let short = mac.replace(':', "");
                format!("{} {}", model_name, &short[short.len().saturating_sub(4)..])
            });
            let (sleep_at, bedtime_end) = (timer_from_wall(prefs.sleep_until_ms), timer_from_wall(prefs.bedtime_until_ms));
            let bedtime_volume_active = prefs.bedtime_volume_on && bedtime_end.is_some();
            let p = PlayerRt {
                id: mac.clone(),
                name,
                conn: None,
                helo: helo.clone(),
                model: model.clone(),
                model_name: model_name.clone(),
                firmware: firmware.clone(),
                display: None,
                caps: caps.clone(),
                power: prefs.power,
                volume: prefs.volume,
                muted: prefs.muted,
                master: prefs.sync_master.clone(),
                index: prefs.index.min(queue.len().saturating_sub(1)),
                queue,
                mode: Mode::Stop,
                repeat: prefs.repeat,
                shuffle: prefs.shuffle,
                dj_last_attempt: None,
                dj_waiting: None,
                dj_trimmed: None,
                cur: None,
                next: None,
                sync_wait: None,
                tr: Transport::new(),
                plans: VecDeque::new(),
                sleep_at,
                idle_since: None,
                seq_no: 0,
                battery: None,
                start_bias: Default::default(),
                playlist_ts: chrono::Utc::now().timestamp_millis() as f64 / 1000.0,
                remote_title: None,
                interrupted: None,
                radio: None,
                denied: None,
                prefs,
                last_account: Instant::now(),
                book_session: None,
                bedtime_end,
                bedtime_volume_active,
                book_listen_from: None,
                book_touched: false,
                bedtime_pick: None,
            };
            if p.sleep_at.is_some() || p.bedtime_end.is_some() {
                tracing::info!("{mac}: carried timers over a restart (sleep {:?}, bedtime {:?})",
                    p.sleep_at.map(|t| t.saturating_duration_since(Instant::now())),
                    p.bedtime_end.map(|t| t.saturating_duration_since(Instant::now())));
            }
            self.players.insert(mac.clone(), p);
        }
        let resume = self.can_resume_native(&mac, &helo) && self.check_power_on(&mac).is_ok();
        // A replacement process has no decoder buffer. Capture the old clock
        // before replacing its transport, even if its socket is still open.
        let restart = if !resume && !is_new && model == "trill-player"
            && network::native_session(&helo).is_some()
            && (self.native_restartable(&mac) || self.is_cast(&mac) && self.players[&mac].prefs.cast_device.is_some())
        {
            self.playback_place(&mac)
        } else {
            None
        };
        let p = self.players.get_mut(&mac).unwrap();
        let startup = (!p.power && (helo.device_id == 9 || matches!(model.as_str(), "baby" | "fab4" | "touch" | "radio")))
            .then(|| StartupRefresh { connected: Instant::now(), volume: None });
        p.conn = Some(Conn { id: conn_id, tx, ip, connected_at: Instant::now(), streamer: false, startup });
        p.display = display::LegacyDisplay::for_device(helo.device_id);
        p.helo = helo;
        p.model = model;
        p.model_name = model_name;
        p.firmware = firmware;
        p.caps = caps;
        let remember = p.model != crate::webplayer::MODEL;
        if resume {
            p.tr.network.disconnected = None;
        } else {
            let clock_drift_ppm = p.tr.sync.clock_drift_ppm;
            p.tr = Transport::new();
            p.tr.sync.clock_drift_ppm = clock_drift_ppm;
        }
        if remember {
            self.mark(&mac);
        }
        if let Err(msg) = self.check_power_on(&mac) {
            let p = self.players.get_mut(&mac).unwrap();
            p.power = false;
            p.denied = Some(msg.into());
            self.mark(&mac);
        }
        let p = &self.players[&mac];
        let (power, name) = (p.power, p.prefs.name.clone());
        let vol = self.output_volume(&mac);
        // Initial handshake.
        self.send(&mac, slimproto::vers(crate::LMS_VERSION));
        if !resume && !adopting {
            if restart.is_some() {
                let p = self.players.get_mut(&mac).unwrap();
                p.mode = Mode::Stop;
                p.cur = None;
                p.next = None;
                p.sync_wait = None;
            } else if !is_new && self.master_of(&mac) == mac && self.group(&mac).len() == 1
                && self.players[&mac].cur.is_some()
            {
                self.stop_group(&mac);
            } else if power {
                self.send(&mac, Strm::simple(b'q', 0).encode());
            }
        }
        if name.is_none() {
            self.send(&mac, slimproto::setd_query(0));
        }
        // Switching the outputs on again makes some players' amplifiers pop:
        // a player that only lost its connection still has them on.
        if !(power && self.players[&mac].helo.reconnect) {
            self.send(&mac, slimproto::aude(power));
        }
        self.send_volume(&mac, vol);
        // A saved name is authoritative. Don't rewrite device settings in standby.
        if power && let Some(name) = name {
            self.send(&mac, slimproto::setd_name(&name));
        }
        self.send(&mac, Strm::simple(b't', server_ms32(&self.server, Instant::now())).encode());
        self.send_network_settings(&mac, true);
        self.paint_display(&mac);
        self.notify(&mac, &["client", if is_new { "new" } else { "reconnect" }]);
        self.server.audit("player.connected", None, Some(&mac), format!("{} ({ip})", self.players[&mac].name));
        // If this player belongs to a playing group, the sync tick re-joins it.
        if adopting {
            // Carried on by `adopt`; the saved place is only for a fresh start.
        } else if is_new {
            if let Some(place) = self.players.get_mut(&mac).unwrap().prefs.resume.take() {
                self.mark(&mac);
                self.resume_after_restart(&mac, place);
            }
        } else if let Some(place) = restart {
            self.resume_after_restart(&mac, place);
        }
    }

    // Ignore only the initial volume/power echo from the radio itself.
    // A remote controller or a later button press can still turn it on.
    pub fn startup_refresh(&mut self, id: &str, ip: IpAddr, volume: bool, on: bool) -> bool {
        let Some(p) = self.players.get_mut(id) else { return false };
        let Some(conn) = p.conn.as_mut().filter(|c| c.ip == ip) else { return false };
        let Some(refresh) = conn.startup.as_mut() else { return false };
        let paired = refresh.observe(volume, Instant::now());
        if !volume {
            conn.startup = None;
        }
        if paired && on && !p.power {
            tracing::info!("{id}: keeping player off during startup power refresh");
            self.send(id, slimproto::aude(false));
            self.notify(id, &["power", "0"]);
            return true;
        }
        false
    }

    fn native_restartable(&self, id: &str) -> bool {
        let Some(p) = self.players.get(id) else { return false };
        p.model == "trill-player" && p.native_session().is_some() && p.power && !p.tr.network.ending
            && p.master.is_none() && self.group(id).len() == 1
            && p.tr.network.disconnected.is_none_or(|t| t.elapsed() < Duration::from_secs(60))
            && p.cur.as_ref().is_some_and(|cur| p.queue.get(cur.pos) == Some(&cur.item))
            && p.mode != Mode::Stop
    }

    fn playback_place(&self, id: &str) -> Option<crate::state::Resume> {
        if self.announcing_alone(id) { return self.announce_displaced(id); }
        let p = &self.players[id];
        let cur = p.cur.as_ref()?;
        if !p.power || p.master.is_some() || p.mode == Mode::Stop || p.tr.network.ending
            || p.conn.is_none() && self.group(id).len() == 1 && !self.native_restartable(id)
            || p.queue.get(cur.pos) != Some(&cur.item) {
            return None;
        }
        Some(crate::state::Resume {
            index: cur.pos, ms: self.elapsed_ms(id), paused: p.mode == Mode::Pause,
            at: chrono::Utc::now().timestamp_millis(),
        })
    }

    /// Before the server stops: remember where each playing group is, so it
    /// carries on when its player reconnects.
    pub fn note_resume(&mut self) {
        self.announce_stop();
        let ids: Vec<String> = self.players.keys().cloned().collect();
        let playing: Vec<&String> = ids.iter().filter(|id| self.players[*id].mode == Mode::Play).collect();
        tracing::info!("noting where players are before stopping: playing {playing:?}");
        for id in ids {
            // A pending URL that never produced audio must not be retried on every restart.
            let place = self.playback_place(&id).filter(|place| place.paused ||
                !self.players[&id].cur.as_ref().is_some_and(|c| !c.started && matches!(c.item, Item::Url { .. })));
            if let Some(place) = &place {
                tracing::info!("{id}: will carry on from item {} at {} ms{}", place.index, place.ms, if place.paused { ", paused" } else { "" });
            }
            let p = self.players.get_mut(&id).unwrap();
            if p.prefs.resume != place {
                p.prefs.resume = place;
                self.mark(&id);
            }
        }
    }

    /// Carry on from where the player was when the server stopped, if that
    /// was in the last ten minutes (starting from the player's own place
    /// directly, so bedtime timers and the rest carry over untouched).
    fn resume_after_restart(&mut self, mac: &str, mut place: crate::state::Resume) {
        let age = chrono::Utc::now().timestamp_millis().saturating_sub(place.at);
        // A place in a track's last seconds (or past its end, as the player's
        // buffer ran on) carries on with the next track instead. Started
        // there, the stream ended before the player reported it playing, and
        // it sat at the end of the track.
        let duration = match self.players[mac].queue.get(place.index) {
            Some(Item::Track(t)) => self.lib().track(*t).map_or(0, |t| t.duration_ms),
            _ => 0,
        };
        if duration > 0 && place.ms.saturating_add(RESUME_NEAR_END_MS) >= duration {
            let wrap = self.players[mac].repeat == 2;
            match self.find_allowed(mac, place.index + 1, wrap) {
                Ok(next) if next != place.index || wrap => {
                    tracing::info!("{mac}: item {} was {} ms from its end; carrying on with item {next}", place.index, duration.saturating_sub(place.ms));
                    place.index = next;
                    place.ms = 0;
                }
                _ => {
                    tracing::info!("{mac}: item {} had finished; nothing to carry on with", place.index);
                    return;
                }
            }
        }
        let p = &self.players[mac];
        let now = Instant::now();
        if !(0..600_000).contains(&age) || !p.power || p.master.is_some()
            || p.sleep_at.is_some_and(|t| t <= now) || p.bedtime_end.is_some_and(|t| t <= now)
            || self.find_allowed(mac, place.index, false) != Ok(place.index) {
            tracing::info!("{mac}: skipping expired or ineligible restart");
            return;
        }
        tracing::info!("{mac}: restoring item {} at {} ms (paused {})", place.index, place.ms, place.paused);
        if let Err(e) = self.start_item_in_mode(mac, place.index, place.ms, place.paused) {
            tracing::warn!("{mac}: couldn't carry on after a restart: {e}");
        }
    }

    fn on_disconnect(&mut self, mac: &str, conn_id: u64, reason: &str) {
        let keep = self.native_restartable(mac) || self.native_buffer_seconds(mac) > 0
            && self.players.get(mac).is_some_and(|p| {
                p.mode == Mode::Play && !p.tr.network.ending && p.tr.sent.back().is_some()
            });
        let Some(p) = self.players.get_mut(mac) else { return };
        if p.conn.as_ref().map(|c| c.id) != Some(conn_id) {
            return;
        }
        if !keep && p.mode == Mode::Play {
            self.album_save(mac, false);
        }
        let p = self.players.get_mut(mac).unwrap();
        tracing::info!("player {mac} disconnected");
        self.server.audit("player.disconnected", None, Some(mac), format!("{}: {reason}", p.name));
        p.conn = None;
        p.prefs.last_seen = Some(chrono::Utc::now().timestamp());
        self.dirty.insert(mac.to_string());
        let p = self.players.get_mut(mac).unwrap();
        if keep {
            p.tr.network.disconnected = Some(Instant::now());
            self.notify(mac, &["client", "disconnect"]);
            return;
        }
        p.tr.reset_stream();
        let solo = self.group(mac).len() == 1 && self.master_of(mac) == mac;
        let p = self.players.get_mut(mac).unwrap();
        if solo && p.mode != Mode::Stop {
            p.mode = Mode::Stop;
            p.cur = None;
            p.next = None;
        }
        self.notify(mac, &["client", "disconnect"]);
    }

    // ------------------------------------------------------------ slimproto events

    fn on_slim(&mut self, mac: &str, msg: ClientMsg, at: Instant) {
        match msg {
            ClientMsg::Stat(s) => self.on_stat(mac, s, at),
            ClientMsg::NativeStat { serial, stat } => {
                if let Some(p) = self.players.get_mut(mac).filter(|p| p.native_session().is_some()) {
                    if serial > p.tr.network.last_event {
                        p.tr.network.last_event = serial;
                        self.on_stat(mac, stat, at);
                    }
                    self.send(mac, slimproto::frame(b"nack", &serial.to_be_bytes()));
                }
            }
            ClientMsg::NativeNetwork { buffered_ms, target_ms, throughput_kbps, limit_kbps, flags } => {
                if let Some(p) = self.players.get_mut(mac).filter(|p| p.native_session().is_some()) {
                    p.tr.network.native = Some(network::NativeReport {
                        at, buffered_ms, target_ms, throughput_kbps, limit_kbps, flags,
                    });
                }
            }
            ClientMsg::NativeSync { seq, jiffies, position_ms, output_ms, flags } => {
                self.sync_on_native(mac, sync::NativeSample { seq, jiffies, position_ms, output_ms, flags, at });
            }
            ClientMsg::NativeLocal { seq } => {
                if let Some(p) = self.players.get_mut(mac).filter(|p| p.native_session().is_some()) {
                    tracing::debug!("{mac}: stream seq {seq} plays from the player's own copy");
                    p.tr.local.push_back(seq);
                    while p.tr.local.len() > 4 {
                        p.tr.local.pop_front();
                    }
                }
            }
            ClientMsg::NativeEnd => {
                if let Some(p) = self.players.get_mut(mac).filter(|p| p.native_session().is_some()) {
                    p.tr.network.ending = true;
                }
            }
            ClientMsg::Setd { id: 0, data } => {
                let name = String::from_utf8_lossy(&data).trim_end_matches('\0').to_string();
                if !name.is_empty() {
                    let has_pref = self.players.get(mac).map(|p| p.prefs.name.is_some()).unwrap_or(true);
                    if !has_pref
                        && let Some(p) = self.players.get_mut(mac) {
                            p.name = name;
                            self.mark(mac);
                        }
                }
            }
            ClientMsg::Ir { code } => self.on_ir(mac, code),
            ClientMsg::Butn { button } => {
                if let Some(key) = display::Key::front_panel(button)
                    && self.players.get(mac).is_some_and(|p| p.display.is_some())
                {
                    self.display_key(mac, key);
                }
            }
            ClientMsg::Knob { position } => self.display_knob(mac, position),
            ClientMsg::Resp(_) | ClientMsg::Meta(_) | ClientMsg::Dsco(_) => {}
            other => tracing::trace!("{mac}: {:?}", other),
        }
    }

    fn on_stat(&mut self, mac: &str, s: Stat, at: Instant) {
        let now32 = server_ms32(&self.server, at);
        let ev = s.event_str().to_string();
        let fresh;
        {
            let Some(p) = self.players.get_mut(mac) else { return };
            fresh = s.jiffies != p.tr.jiffies;
            if !p.tr.paused && p.tr.playing_seq.is_some() && sync::stalled((p.tr.jiffies, p.tr.elapsed_ms), (s.jiffies, s.elapsed_ms)) {
                p.tr.sync.distrust(at);
            }
            p.tr.elapsed_ms = s.elapsed_ms;
            p.tr.jiffies = s.jiffies;
            p.tr.stat_at = at;
            p.tr.stream_buf = (s.stream_buffer_size, s.stream_buffer_fullness);
            p.tr.output_buf = (s.output_buffer_size, s.output_buffer_fullness);
            p.tr.signal = s.signal_strength;
        }
        self.clock_sample(mac, &s, now32);
        self.sample_link_health(mac, &s, at);
        if ev != "STMt" {
            tracing::debug!("{mac} {ev} elapsed={} out={}/{}", s.elapsed_ms, s.output_buffer_fullness, s.output_buffer_size);
        }
        let m = self.master_of(mac);
        match ev.as_str() {
            "STMp" => {
                if let Some(p) = self.players.get_mut(mac) { p.tr.halted = p.tr.paused; }
            }
            "STMs" => self.on_track_started(&m, mac, s.elapsed_ms),
            "STMd" => {
                if let Some(p) = self.players.get_mut(mac) { p.tr.decoded_seq = p.tr.sent.back().copied(); }
                self.queue_next(&m, mac);
            }
            "STMu" => self.on_underrun(&m, mac),
            "STMl" => {
                if let Some(p) = self.players.get_mut(mac) {
                    p.tr.ready = true;
                }
                if !self.rejoin_ready(mac) {
                    self.check_sync_start(&m, Some(mac));
                }
            }
            "STMn" => {
                if self.announcing_alone(&m) { self.announce_ended(&m); return; }
                if self.casting(&m) { self.stop_group(&m); return; }
                tracing::warn!("{mac}: player could not decode stream");
                if mac == m || !self.connected(&m) {
                    self.skip_forward(&m);
                }
            }
            "STMo" => {
                tracing::debug!("{mac}: output underrun (rebuffering)");
                self.on_stall(mac);
            }
            _ => {}
        }
        if fresh && matches!(ev.as_str(), "STMt" | "STMs") {
            self.sync_on_status(mac);
        }
        if ev == "STMt" { self.record_stat(mac, &s, at); }
    }

    fn on_track_started(&mut self, m: &str, mac: &str, elapsed_ms: u32) {
        let Some(p) = self.players.get_mut(mac) else { return };
        // A real "track started" arrives as the new stream begins. Some players
        // repeat it later (e.g. after rebuffering); treating that as the next
        // track starting would advance the queue early and send a stream on
        // top of the one the player is still playing.
        if p.tr.playing_seq.is_some() && elapsed_ms > 3000 {
            tracing::info!("{mac}: ignoring repeated track-started report ({elapsed_ms} ms into the stream)");
            return;
        }
        // Which stream started: the one after the currently playing, else the first sent.
        let seq = match p.tr.playing_seq {
            Some(cur) => {
                let i = p.tr.sent.iter().position(|s| *s == cur);
                i.and_then(|i| p.tr.sent.get(i + 1)).copied().unwrap_or(cur)
            }
            None => p.tr.sent.front().copied().unwrap_or(0),
        };
        let previous = p.tr.playing_seq;
        if previous != Some(seq) {
            tracing::info!("{mac}: track change to stream {seq} (sent {:?}, output buffer {}/{} bytes)", p.tr.sent, p.tr.output_buf.1, p.tr.output_buf.0);
        }
        // Squeezebox firmware ignores a pause that arrives while it is still
        // buffering, then starts playing anyway: pause it again once it has.
        let paused_early = p.tr.paused && p.tr.playing_seq != Some(seq);
        p.tr.waiting_since = None;
        p.tr.playing_seq = Some(seq);
        while p.tr.sent.len() > 2 && p.tr.sent.front() != Some(&seq) {
            p.tr.sent.pop_front();
        }
        // A gapless stream already sent to a decoder cannot be unsent
        // without stopping the current track. If it was invalidated by an
        // edit, switch the whole group at the boundary, before promoting it.
        if previous.is_some_and(|old| old != seq)
            && self.players.get(m).is_some_and(|mp| mp.cur.as_ref().map(|c| c.seq) == previous
                && mp.next.as_ref().is_none_or(|n| n.seq != seq)) {
            self.advance_queue(m);
            return;
        }
        if paused_early && self.players.get(m).is_some_and(|mp| mp.mode == Mode::Pause) {
            tracing::info!("{mac}: started while paused; pausing it again");
            self.send(mac, Strm::simple(b'p', 0).encode());
        }
        if self.players.get(m).and_then(|p| p.next.as_ref()).is_some_and(|n| n.seq == seq) {
            self.album_save(m, true);
            self.save_book_position(m, true);
            let mp = self.players.get_mut(m).unwrap();
            mp.cur = mp.next.take();
        }
        let Some(mp) = self.players.get_mut(m) else { return };
        let mut newsong = None;
        if let Some(cur) = mp.cur.as_mut()
            && cur.seq == seq && !cur.started {
                cur.started = true;
                if mp.queue.album_play(cur.pos).is_some() {
                    cur.album_listener = Some(self.server.listener_key(m));
                    mp.queue.clear_album_seek(cur.pos);
                }
                cur.started_at = Some(Instant::now());
                if matches!(cur.item, Item::Track(_)) && cur.book.is_none() && cur.duration_ms > 30_000 {
                    cur.scrobble.get_or_insert_with(|| crate::scrobble::Progress::new(self.server.listener_id(m), cur.offset_ms));
                }
                mp.index = cur.pos;
                if cur.input.is_none() { mp.remote_title = None; }
                mp.radio = None;
                newsong = Some((cur.item.clone(), cur.pos));
            }
        if let Some((item, pos)) = newsong {
            let title = self.item_title(&item);
            self.record_play(&item);
            self.mark(m);
            for id in self.group(m) {
                self.notify(&id, &["playlist", "newsong", &title, &pos.to_string()]);
            }
        }
    }

    fn scrobble_tick(&mut self, master: &str) {
        let position = self.elapsed_ms(master);
        let listener = self.server.listener_id(master);
        let Some(cur) = self.players.get_mut(master).and_then(|p| p.cur.as_mut()) else { return };
        if let Item::Track(id) = cur.item
            && let Some(progress) = &mut cur.scrobble
            && let Some((user, start)) = progress.advance(listener, position, cur.duration_ms)
            && let Some(track) = self.server.lib.track(id) {
            crate::scrobble::enqueue(&self.server.lib.db, user, &track, start);
        }
    }

    fn record_play(&self, item: &Item) {
        if let Item::Track(t) = item
            && let Some(path) = self.lib().track_path(*t) {
                self.lib().record_play(&path);
            }
    }

    fn on_underrun(&mut self, m: &str, mac: &str) {
        let Some(mp) = self.players.get(m) else { return };
        if mp.mode != Mode::Play || mp.next.is_some() {
            return;
        }
        let Some(cur) = &mp.cur else { return };
        let Some(p) = self.players.get(mac) else { return };
        if p.tr.playing_seq != Some(cur.seq) && p.tr.sent.back() != Some(&cur.seq) {
            return;
        }
        // Only end when the reference player (master, or first active) drains.
        let reference = self.active_members(m).first().cloned().unwrap_or_else(|| m.to_string());
        if reference != mac {
            return;
        }
        self.advance_queue(m);
    }

    fn advance_queue(&mut self, m: &str) {
        let Some(cur) = self.players[m].cur.as_ref() else { return };
        if self.announcing_alone(m) { self.announce_ended(m); return; }
        if cur.input.is_some() { self.stop_group(m); return; }
        let finite = matches!(&cur.item, Item::Track(_)) || cur.recorded_listener.is_some();
        self.album_save(m, true);
        self.recorded_save(m, true);
        if finite {
            self.fill_dj_queue(m, false, false);
            if let Some(pos) = self.next_queue_position(m) {
                let resume = if self.players[m].repeat == 1 { 0 } else { self.recorded_queue_resume(m, pos) };
                let _ = self.start_item(m, pos, resume);
                return;
            }
        }
        self.save_book_position(m, true);
        tracing::info!("{m}: end of playlist");
        self.set_adult_in_charge(m, None);
        let members = self.group(m);
        let mp = self.players.get_mut(m).unwrap();
        mp.mode = Mode::Stop;
        mp.cur = None;
        mp.next = None;
        mp.index = 0;
        mp.queue.context.finished = true;
        for id in &members {
            if let Some(p) = self.players.get_mut(id) {
                p.tr.reset_stream();
            }
            self.restore_bedtime_volume(id);
        }
        self.mark(m);
        for id in members {
            self.notify(&id, &["playlist", "stop"]);
        }
    }

    fn on_ir(&mut self, mac: &str, code: u32) {
        let now = Instant::now();
        let repeat = matches!(self.ir_last.get(mac), Some((c, t)) if *c == code && now.duration_since(*t) < Duration::from_millis(350));
        self.ir_last.insert(mac.to_string(), (code, now));
        if self.players.get(mac).is_some_and(|p| p.display.is_some())
            && let Some(key) = display::Key::infrared(code)
        {
            if !repeat || key.repeats() { self.display_key(mac, key); }
            return;
        }
        let id = mac.to_string();
        match code {
            0x7689807f => self.cmd_volume_rel(&id, 2),
            0x768900ff => self.cmd_volume_rel(&id, -2),
            _ if repeat => {}
            0x768910ef => { self.cmd_play(&id); self.book_touched(&id); }
            0x768920df => { self.cmd_pause(&id, None); self.book_touched(&id); }
            0x7689a05f => { self.cmd_jump_rel(&id, 1); self.book_touched(&id); }
            0x7689c03f => { self.cmd_jump_rel(&id, -1); self.book_touched(&id); }
            0x768940bf => {
                let on = self.players.get(&id).map(|p| !p.power).unwrap_or(true);
                let _ = self.cmd_power(&id, on);
            }
            _ => tracing::debug!("{mac}: IR {code:08x}"),
        }
    }

    // ------------------------------------------------------------ streaming

    fn make_playing(&mut self, master: &str, pos: usize, item: Item, seek_ms: u32) -> Playing {
        let seq = self.new_seq();
        let (duration_ms, book) = match &item {
            Item::Track(t) => (self.lib().track(*t).map(|t| t.duration_ms).unwrap_or(0), self.lib().book_of_track(*t)),
            _ => (0, None),
        };
        // Podcast episodes are files: fetch from the wanted point. Live
        // streams have no "point", so they always start at the live edge.
        let recorded = match &item {
            Item::Url { url, .. } => crate::podcasts::episode_id(url)
                .map(|ep| crate::podcasts::episode_duration_ms(&self.lib(), ep) as u32)
                .or_else(|| self.server.plugins.source(url).filter(|plugin| plugin.recorded_source(url))
                    .map(|plugin| plugin.episode_metadata(url).map_or(0, |episode| episode.duration_ms))),
            _ => None,
        };
        let from_ms = if recorded.is_some() { seek_ms } else { 0 };
        let recorded_listener = recorded.map(|_| self.server.listener_key(master));
        let offset_ms = if seek_ms == 0 {
            self.players.get(master).and_then(|p| p.queue.album_play(pos)).map_or(0, |entry| entry.seek_ms)
        } else { seek_ms };
        Playing { input: None, mix: None, seq, pos, item, offset_ms, duration_ms: recorded.unwrap_or(duration_ms), started: false,
            started_at: None, remote: None, book, from_ms, album_listener: None, recorded_listener, recorded_saved_position_ms: offset_ms, scrobble: None }
    }

    fn replay_gain_param(&self, id: &str, t: TrackId) -> u32 {
        let lib = self.lib();
        let Some(tr) = lib.track(t) else { return 0 };
        let mode = self.players.get(id).map(|p| p.prefs.replay_gain).unwrap_or(0);
        let g = match mode {
            1 => tr.rg_track,
            2 => if tr.rg_album != crate::library::RG_NONE { tr.rg_album } else { tr.rg_track },
            3 => {
                // smart: album gain when the queue is playing an album in order
                let shuffled = self.players.get(&self.master_of(id)).map(|p| p.shuffle > 0).unwrap_or(false);
                if !shuffled && tr.rg_album != crate::library::RG_NONE { tr.rg_album } else { tr.rg_track }
            }
            _ => crate::library::RG_NONE,
        };
        if g == crate::library::RG_NONE {
            return 0;
        }
        let mult = 10f64.powf(g as f64 / 100.0 / 20.0).min(1.0);
        (mult * 65536.0) as u32
    }

    /// Whether `id` is grouped with (or is) a Squeezebox, whose decoder trims
    /// MP3s by its own rules, so that MP3s are decoded here for all of them.
    /// Not over the relay, which would re-encode them.
    fn levels_mp3(&self, id: &str) -> bool {
        let members = self.active_members(&self.master_of(id));
        self.server.cfg.sync.decode_mp3 && members.len() > 1 && !self.tunnelled(id)
            && members.iter().any(|m| self.players[m].hardware_network())
    }

    /// Send a `strm s` for `playing` to player `id`. Returns false if the
    /// item can't be played on this player.
    fn send_stream(&mut self, id: &str, playing: &Playing, autostart: u8) -> bool {
        let lib = self.lib();
        let Some(p) = self.players.get(id) else { return false };
        if p.conn.is_none() {
            return false;
        }
        let mut local = None;
        let (plan, fmt, gain) = match &playing.item {
            _ if let Some(mix) = &playing.mix => {
                let Some((plan, fmt)) = self.mixed_plan(id, playing, mix) else { return false };
                (plan, fmt, 0)
            }
            _ if let Some(input) = &playing.input => {
                let rate = input.rate;
                let start = (playing.offset_ms as u64 * rate as u64 / 1000) * 4;
                (Plan::Live { input: Arc::downgrade(input), start, rate }, StrmFormat::pcm(rate, 16, 2), 0)
            }
            Item::Track(t) => {
                let Some(tr) = lib.track(*t) else { return false };
                let path = tr.path.clone();
                let src = SourceInfo { format: tr.format, sample_rate: tr.sample_rate, bits: tr.bits, channels: tr.channels };
                // Sound settings (speech softening, balance) mean decoding.
                let applies = p.prefs.sound_all || tr.kind == crate::library::Kind::Audiobook;
                let sound = applies
                    .then(|| crate::stream::sound(p.prefs.soften, p.prefs.even_out, p.prefs.balance))
                    .flatten();
                let planned = match sound {
                    Some(sound) => Some(crate::stream::sound_plan(&path, src, &p.caps, playing.offset_ms, sound)),
                    None => crate::stream::plan(&path, src, &p.caps, playing.offset_ms),
                };
                let planned = if self.levels_mp3(id) {
                    planned.map(|(plan, fmt)| crate::stream::level(plan, fmt, src, &p.caps,
                        self.server.cfg.sync.squeezebox_pcm && p.hardware_network()))
                } else {
                    planned
                };
                // A connection too slow for that gets MP3 at a rate it can carry.
                let natural = planned.as_ref().map_or(0, |(plan, _)| crate::stream::estimated_kbps(plan, u32::from(tr.bitrate_kbps)));
                let planned = match self.low_bandwidth_kbps(id, natural) {
                    Some(kbps) => Some((Plan::LowBandwidth { path: path.clone(), seek_ms: playing.offset_ms, sound, kbps }, StrmFormat::auto(b'm'))),
                    None => planned,
                };
                let Some((plan, fmt)) = planned else {
                    tracing::warn!("{id}: no way to play {}", path.display());
                    return false;
                };
                // A player with a download of this file plays its own copy,
                // unless it's synced with others or the sound is processed here.
                local = (sound.is_none() && p.helo.cap("TrillLocal") == Some("1") && playing.input.is_none()
                    && self.group(&self.master_of(id)).len() == 1)
                    .then(|| crate::http::local_revision(tr.id, &path))
                    .flatten()
                    .map(|revision| format!("&local={revision}&ms={}", playing.offset_ms));
                (plan, fmt, self.replay_gain_param(id, *t))
            }
            Item::Url { url: source, .. } if crate::plugins::tracks::is_track(source) => {
                let Some((file, _)) = &playing.remote else { return false };
                let path = std::path::PathBuf::from(file);
                let info = crate::plugins::tracks::source_info(&path);
                let Some((plan, fmt)) = crate::stream::plan(&path, info, &p.caps, playing.offset_ms) else {
                    tracing::warn!("{id}: no way to play {}", path.display());
                    return false;
                };
                (plan, fmt, 0)
            }
            Item::Url { url: source, .. } => {
                let Some((url, fmt)) = &playing.remote else { return false };
                // A lone Trill player decodes compressed audio itself.
                let carry = (p.native_session().is_some()
                    && p.caps.has("mp3") && p.caps.has("aac") && self.group(id).len() == 1)
                    .then(|| {
                        // The best rendition the connection carries (BBC's top one is 320 kbit/s).
                        let max_kbps = self.low_bandwidth_kbps(id, 320).unwrap_or(0);
                        crate::stream::Carry::for_source(url, fmt.format, self.tunnelled(id), &p.caps, max_kbps)
                    });
                let recorded = playing.recorded_listener.is_some() || crate::podcasts::episode_id(source).is_some();
                if let Some(carry) = carry.filter(|_| recorded) {
                    (Plan::Passthrough { input: crate::stream::Input::Internet(url.clone()), seek_ms: playing.offset_ms, carry }, carry.strm(), 0)
                } else {
                    // One fetch per group; every member reads the same buffer.
                    let key = format!("{}/{}", self.master_of(id), playing.seq);
                    let start = crate::shared::offset_for_ms(playing.offset_ms.saturating_sub(playing.from_ms));
                    let on_demand = self.server.plugins.source(source).is_some_and(|plugin| plugin.live_id(source).is_none());
                    // Compressed audio can't start part-way into the buffer.
                    match carry.filter(|_| start == 0) {
                        Some(carry) => (Plan::Shared { key, url: url.clone(), start, from_ms: playing.from_ms, on_demand, carry: Some(carry) }, carry.strm(), 0),
                        None => (Plan::Shared { key, url: url.clone(), start, from_ms: playing.from_ms, on_demand, carry: None }, StrmFormat::pcm(crate::shared::RATE, 16, 2), 0),
                    }
                }
            }
        };
        // These bridges consume stereo s16le at the output rate.
        let pcm = p.model == crate::webplayer::MODEL || crate::casting::is_output(&p.model);
        let rate = if p.model == "ariacast" { 48000 } else { 44100 };
        let (plan, fmt) = match plan {
            Plan::Pcm { path, sound, .. } if pcm => {
                (Plan::Pcm { path, seek_ms: playing.offset_ms, out_rate: rate, bits: 16, channels: 2, sound, flac: false },
                    StrmFormat::pcm(rate, 16, 2))
            }
            Plan::Direct { path, .. } | Plan::FlacFrom { path, .. } | Plan::Adts { path, .. } | Plan::LowBandwidth { path, .. }
                if pcm =>
            {
                (Plan::Pcm { path, seek_ms: playing.offset_ms, out_rate: rate, bits: 16, channels: 2, sound: None, flac: false },
                    StrmFormat::pcm(rate, 16, 2))
            }
            plan => (plan, fmt),
        };
        // Away from home (through the relay), lossless audio goes as AAC.
        let (plan, fmt) = match plan {
            Plan::Direct { ref path, .. } | Plan::FlacFrom { ref path, .. } | Plan::Pcm { ref path, .. }
                if plan.lossless() && self.tunnelled(id) =>
            {
                let sound = if let Plan::Pcm { sound, .. } = &plan { *sound } else { None };
                (Plan::Aac { path: path.clone(), seek_ms: playing.offset_ms, sound }, StrmFormat::auto(b'a'))
            }
            plan => (plan, fmt),
        };
        tracing::debug!("{id}: stream seq {} -> {:?}", playing.seq, plan);
        // Through the streamer, the streamer serves the audio too, so it
        // carries on while this server restarts. Not through the relay: a
        // tunnel reaches only this server's own ports.
        let streamer = self.players[id].conn.as_ref().is_some_and(|c| c.streamer) && plan.portable()
            && !self.tunnelled(id) && crate::streamer::link::up();
        self.send_network_settings(id, false);
        let p = self.players.get_mut(id).unwrap();
        let native = if let Some(input) = &playing.input {
            format!("&input={}", input.token)
        } else if plan.resumable() {
            p.native_session().map(|session| format!("&native={session}")).unwrap_or_default()
        } else {
            String::new()
        };
        let xfade = if playing.mix.is_some() { 0 } else { p.prefs.crossfade_secs };
        let strm = Strm {
            command: b's',
            autostart,
            fmt,
            // A player on a slow link gathers more before it starts, to
            // ride out the gaps.
            threshold_kb: if matches!(&plan, Plan::Mixed { mix, .. } if mix.live) { 12 } else if matches!(plan, Plan::Mixed { base: None, .. }) { 32 } else if matches!(&plan, Plan::Mixed { base: Some(base), .. } if !base.resumable()) { 16 } else if matches!(plan, Plan::Shared { .. } | Plan::Live { .. }) { 64 } else if p.tr.network.slow() { 255 } else { 128 },
            spdif: b'0',
            trans_period: xfade,
            trans_type: if xfade > 0 { b'1' } else { b'0' },
            flags: 0,
            output_threshold: 1,
            param: gain,
            port: if streamer { self.server.cfg.streamer.port } else { self.server.cfg.network.http_port },
            ip: 0,
            request: format!("GET /stream.mp3?player={}&seq={}{native}{} HTTP/1.0\r\n\r\n", id, playing.seq, local.unwrap_or_default()),
        };
        if streamer {
            let session = (playing.input.is_none()).then(|| p.native_session().map(str::to_string)).flatten();
            crate::streamer::link::register(id, playing.seq, &plan, session);
        }
        // A re-join sends the same track again from a new place: the new plan
        // replaces the old one, or the player would be served the old start.
        remember(&mut p.plans, playing.seq, plan);
        if p.tr.playing_seq.is_none() { p.tr.waiting_since = Some(Instant::now()); }
        p.tr.sent.push_back(playing.seq);
        while p.tr.sent.len() > 4 {
            p.tr.sent.pop_front();
        }
        remember(&mut p.tr.offsets, playing.seq, playing.offset_ms);
        let b = strm.encode();
        self.send(id, b);
        self.seed_native_sync(id, playing.seq);
        true
    }

    /// The HTTP stream handler asks which plan belongs to (player, seq).
    /// Is this player reached through the relay, and able to take AAC?
    fn tunnelled(&self, id: &str) -> bool {
        self.players.get(id).is_some_and(|p| {
            p.caps.has("aac") && p.conn.as_ref().is_some_and(|c| crate::remote::device_of(c.ip).is_some())
        })
    }

    pub fn plan_for(&self, id: &str, seq: u32) -> Option<Plan> {
        self.players.get(id)?.plans.iter().find(|(s, _)| *s == seq).map(|(_, p)| p.clone())
    }

    /// Find the first playable position at or after `pos`; on failure, the
    /// first parental denial encountered (if any).
    fn find_allowed(&self, m: &str, mut pos: usize, wrap: bool) -> Result<usize, Option<Denied>> {
        let members = self.active_members(m);
        let Some(p) = self.players.get(m) else { return Err(None) };
        let n = p.queue.len();
        let mut first_denial = None;
        for _ in 0..n {
            if pos >= n {
                if !wrap {
                    break;
                }
                pos = 0;
            }
            let Some(item) = p.queue.get(pos) else { break };
            match self.item_allowed(item, &members) {
                Ok(()) => return Ok(pos),
                Err(d) => {
                    first_denial.get_or_insert(d);
                    pos += 1;
                }
            }
        }
        Err(first_denial)
    }

    /// Start playing queue position `pos` at `seek_ms` on the whole group.
    pub fn start_item(&mut self, id: &str, pos: usize, seek_ms: u32) -> Result<(), String> {
        self.start_item_in_mode(id, pos, seek_ms, false)
    }

    fn start_item_in_mode(&mut self, id: &str, pos: usize, seek_ms: u32, paused: bool) -> Result<(), String> {
        let m = self.master_of(id);
        if self.players.get(&m).map(|p| p.mode == Mode::Play).unwrap_or(false) {
            self.book_save(&m);
        }
        // Nobody in the group can play (switched off, or kept off by a
        // timer): say so, rather than skipping through the whole queue as if
        // every item were unplayable (which also moved audiobook places).
        if self.active_members(&m).is_empty() {
            let msg = match self.player_time_check(id) {
                Err(t) => t.denied.message().to_string(),
                Ok(()) => format!("{} is switched off", self.players.get(id).map(|p| p.name.clone()).unwrap_or_default()),
            };
            if let Some(p) = self.players.get_mut(&m) {
                p.denied = Some(msg.clone());
            }
            self.notify(&m, &["parental", "denied", &msg]);
            return Err(msg);
        }
        if let Err((who, d)) = self.time_check(&m) {
            self.stop_group(&m);
            if let Some(p) = self.players.get_mut(&who) {
                p.denied = Some(d.message().to_string());
            }
            self.notify(&who, &["parental", "denied", d.message()]);
            return Err(d.message().to_string());
        }
        let pos = match self.find_allowed(&m, pos, false) {
            Ok(p) => p,
            Err(denial) => {
                self.stop_group(&m);
                let msg = denial.map(|d| d.message().to_string()).unwrap_or_else(|| "Nothing left to play".into());
                if let Some(p) = self.players.get_mut(&m) {
                    p.denied = Some(msg.clone());
                }
                for id in self.group(&m) {
                    self.notify(&id, &["parental", "denied", &msg]);
                }
                return Err(msg);
            }
        };
        let item = self.players[&m].queue.get(pos).cloned().unwrap();
        let mut playing = self.make_playing(&m, pos, item.clone(), seek_ms);
        if seek_ms > 0 && let Some(cur) = &self.players[&m].cur
            && cur.item == item && cur.pos == pos {
            playing.scrobble = cur.scrobble.clone();
            if let Some(progress) = &mut playing.scrobble { progress.seek(seek_ms); }
        }
        let members = self.active_members(&m);
        for id in &members {
            self.send(id, Strm::simple(b'q', 0).encode());
            if let Some(p) = self.players.get_mut(id) {
                p.tr.reset_stream();
            }
            if playing.book.is_none() {
                self.end_bedtime(id);
            }
        }
        {
            let mp = self.players.get_mut(&m).unwrap();
            mp.interrupted = None;
            mp.queue.context.pending = false;
            mp.queue.context.finished = false;
            mp.index = pos;
            mp.mode = if paused { Mode::Pause } else { Mode::Play };
            mp.next = None;
            mp.cur = Some(playing.clone());
            mp.sync_wait = None;
            mp.denied = None;
        }
        self.mark(&m);
        if let Item::Url { url, .. } = &item {
            self.resolve_remote(&m, playing.seq, url.clone());
            return Ok(());
        }
        self.launch(&m, &playing);
        Ok(())
    }

    /// Send the first stream of a (re)start to every active member.
    fn launch(&mut self, m: &str, playing: &Playing) {
        let members = self.active_members(m);
        let sync = members.len() > 1;
        if sync {
            // Make sure every member's clock is well measured before the synced start.
            let now32 = self.server.now_ms() as u32;
            for id in &members {
                if self.players[id].tr.clock.samples() < 3 {
                    for _ in 0..3 {
                        self.send(id, Strm::simple(b't', now32).encode());
                    }
                }
            }
        }
        // Remote resolution is asynchronous. Keep the requested mode on the
        // current item until launch, including any intervening pause command.
        let paused = self.players[m].mode == Mode::Pause;
        let mut ok = false;
        for id in &members {
            ok |= self.send_stream(id, playing, if sync || paused { b'0' } else { b'1' });
        }
        if !ok {
            // Unplayable on everyone: skip ahead.
            let pos = playing.pos;
            tracing::warn!("{m}: item at {pos} unplayable, skipping");
            if !paused && pos + 1 < self.players[m].queue.len() {
                let _ = self.start_item(m, pos + 1, 0);
            } else {
                self.stop_group(m);
            }
            return;
        }
        if paused {
            // Buffered but held: nothing is heard until play unpauses it.
            for id in &members {
                self.players.get_mut(id).unwrap().tr.paused = true;
            }
            for id in self.group(m) {
                self.notify(&id, &["playlist", "pause", "1"]);
            }
            return;
        }
        if sync {
            self.players.get_mut(m).unwrap().sync_wait = Some(Instant::now());
        }
        for id in self.group(m) {
            self.notify(&id, &["playlist", "play"]);
        }
    }

    fn resolve_remote(&mut self, m: &str, seq: u32, url: String) {
        // Podcast episodes are stored by id; play their current enclosure URL.
        let url = match crate::podcasts::episode_id(&url) {
            Some(id) => crate::podcasts::episode_source(&self.lib(), id).map(|s| s.0).unwrap_or(url),
            None => url,
        };
        let server = self.server.clone();
        let m = m.to_string();
        tokio::spawn(async move {
            let res = if let Some(id) = url.strip_prefix(crate::radio::PREFIX) {
                match crate::radio::station(&server.lib.db, id) {
                    Some(station) => resolve_remote_url(&station.stream, None).await,
                    None => Err(Denied::Station.message().into()),
                }
            } else if let Some(plugin) = server.plugins.source(&url).filter(|_| crate::plugins::tracks::is_track(&url)) {
                // A plugin's song: fetched whole into the cache, then played as a file.
                crate::plugins::tracks::fetch(plugin, &url, &server.cfg.data_dir, server.cfg.plugins.track_cache_mb).await
                    .map(|path| (path.to_string_lossy().into_owned(), StrmFormat::auto(b'a')))
            } else if let Some(plugin) = server.plugins.source(&url) {
                if plugin.needs_bbc_episode_artwork(&url) {
                    let (server, plugin, source, player) = (server.clone(), plugin.clone(), url.clone(), m.clone());
                    tokio::spawn(async move {
                        if plugin.recover_bbc_episode_art(&server.lib.db, &source).await {
                            server.core(CoreMsg::Call(Box::new(move |core| {
                                for id in core.group(&player) {
                                    core.notify(&id, &["playlist", "newsong"]);
                                }
                            })));
                        }
                    });
                }
                match (plugin.resolve(&url).await, plugin.stream_client()) {
                    (Ok(resolved), Ok(client)) => resolve_remote_url(&resolved, Some((client, &plugin))).await,
                    (Err(error), _) | (_, Err(error)) => Err(error),
                }
            } else if crate::plugins::is_source(&url) {
                Err("Media plugin unavailable".to_string())
            } else {
                resolve_remote_url(&url, None).await
            };
            server.core(CoreMsg::Call(Box::new(move |c: &mut Core| {
                let Some(mp) = c.players.get_mut(&m) else { return };
                let Some(cur) = mp.cur.as_mut() else { return };
                if cur.seq != seq {
                    return;
                }
                match res {
                    Ok((final_url, fmt)) => {
                        cur.remote = Some((final_url, fmt));
                        let playing = cur.clone();
                        c.launch(&m, &playing);
                    }
                    Err(e) => {
                        tracing::warn!("unable to open remote stream");
                        mp.denied = Some(format!("Could not open stream: {e}"));
                        c.stop_group(&m);
                    }
                }
            })));
        });
    }

    /// After all members reported buffer-ready (STMl), unpause in lock-step.
    fn check_sync_start(&mut self, m: &str, late: Option<&str>) {
        let Some(mp) = self.players.get(m) else { return };
        let members = self.active_members(m);
        let Some(t0) = mp.sync_wait else {
            // Already started: a late joiner. Start it now; drift correction aligns it.
            if let Some(id) = late
                && mp.mode == Mode::Play && members.len() > 1 {
                    let start = self.group_start_time([id], 200);
                    self.unpause_at(id, start);
                }
            return;
        };
        let mut ready: Vec<String> = members
            .iter()
            .filter(|id| self.players[*id].tr.ready && (self.players[*id].tr.clock.samples() >= 3 || t0.elapsed() > Duration::from_secs(2)))
            .cloned()
            .collect();
        if ready.len() < members.len() && t0.elapsed() < Duration::from_secs(4) {
            return;
        }
        if ready.is_empty() {
            if t0.elapsed() < Duration::from_secs(6) {
                return;
            }
            // Players that never report buffer-ready: start them anyway.
            ready = members.clone();
        }
        let rtt = ready.iter().filter_map(|id| self.players[id].tr.clock.rtt()).max().unwrap_or(20);
        let leader = ready[0].clone();
        let late = ready.iter().map(|id| -self.start_early(id, &leader, false)).max().unwrap_or(0).max(0);
        let start = self.group_start_time(ready.iter().map(String::as_str), 150 + rtt.min(500) + late as u32);
        for id in &ready {
            self.unpause_at(id, start.wrapping_add_signed(self.start_early(id, &leader, false)));
            self.watch_start(id, false);
        }
        tracing::info!("{m}: synced start of {} players", ready.len());
        self.players.get_mut(m).unwrap().sync_wait = None;
    }

    /// A common acoustic deadline with enough notice even for the player
    /// whose output needs to start earliest.
    fn group_start_time<'a>(&self, members: impl IntoIterator<Item = &'a str>, lead: u32) -> u32 {
        let head_start = members.into_iter().filter_map(|id| self.players.get(id))
            .map(|p| p.prefs.sync_delay_ms.max(0) as u32).max().unwrap_or(0);
        (self.server.now_ms() as u32).wrapping_add(lead + head_start)
    }

    fn unpause_at(&mut self, id: &str, server_ms: u32) {
        let Some(p) = self.players.get(id) else { return };
        let delay = p.prefs.sync_delay_ms;
        let offset = p.tr.clock.offset().unwrap_or_else(|| p.tr.jiffies.wrapping_sub(server_ms32(&self.server, p.tr.stat_at)));
        let jiffies = server_ms.wrapping_sub(delay as u32).wrapping_add(offset);
        self.send(id, Strm::simple(b'u', jiffies.max(1)).encode());
        if let Some(p) = self.players.get_mut(id) {
            p.tr.paused = false;
            p.tr.halted = false;
            p.tr.sync.clear_samples();
        }
    }

    /// STMd: the player's decoder finished the current stream; send the next one.
    fn queue_next(&mut self, m: &str, mac: &str) {
        let Some(mp) = self.players.get(m) else { return };
        if mp.mode != Mode::Play {
            return;
        }
        let Some(cur) = mp.cur.clone() else { return };
        let last_sent = self.players.get(mac).and_then(|p| p.tr.sent.back().copied());
        if let Some(next) = mp.next.clone() {
            if last_sent == Some(cur.seq) {
                tracing::info!("{mac}: finished receiving stream {}; sending the next one ({})", cur.seq, next.seq);
                self.send_stream(mac, &next, b'1');
            }
            return;
        }
        if last_sent != Some(cur.seq) {
            return;
        }
        if matches!(cur.item, Item::Url { .. }) {
            return; // radio: nothing follows naturally
        }
        let Some(pos) = self.next_queue_position(m) else { return };
        let Some(item) = self.players[m].queue.get(pos).cloned() else { return };
        if matches!(item, Item::Url { .. }) {
            return; // Remote entries use the end-of-track handler.
        }
        let next = self.make_playing(m, pos, item, 0);
        self.players.get_mut(m).unwrap().next = Some(next.clone());
        tracing::info!("{mac}: finished receiving stream {}; sending the next one ({})", cur.seq, next.seq);
        self.send_stream(mac, &next, b'1');
    }

    fn next_queue_position(&mut self, m: &str) -> Option<usize> {
        self.time_check(m).ok()?;
        let mp = self.players.get(m)?;
        let cur = mp.cur.as_ref()?;
        let (n, repeat) = (mp.queue.len(), mp.repeat);
        if repeat == 1 {
            self.item_allowed(&cur.item, &self.active_members(m)).ok()?;
            return Some(cur.pos);
        }
        let mut next_pos = cur.pos + 1;
        if next_pos >= n {
            if repeat == 2 {
                if mp.shuffle > 0 {
                    self.players.get_mut(m).unwrap().queue.reshuffle();
                }
                next_pos = 0;
            } else {
                return None;
            }
        }
        self.find_allowed(m, next_pos, repeat == 2).ok()
    }

    pub fn queue_dj(&self, id: &str) -> bool {
        self.players.get(&self.master_of(id)).is_some_and(|p| p.prefs.queue_dj.unwrap_or(p.prefs.dstm))
    }

    pub fn set_queue_dj(&mut self, id: &str, enabled: Option<bool>) {
        let master = self.master_of(id);
        let Some(p) = self.players.get_mut(&master) else { return };
        p.prefs.queue_dj = enabled;
        p.dj_last_attempt = None;
        self.mark(&master);
        self.dj_mode_changed(&master);
    }

    fn dj_mode_changed(&mut self, master: &str) {
        let on = self.queue_dj(master);
        if on {
            self.fill_dj_queue(master, true, true);
        }
        for member in self.group(master) {
            self.notify(&member, &["playlist", "mode", if on { "on" } else { "off" }]);
        }
    }

    /// Keep `DJ_AHEAD` songs coming up while DJ mode is on, so there's time to
    /// remove the unwanted ones. With `wait`, give similar artists a moment to
    /// be worked out first: the tick calls again. Without, only add songs if
    /// nothing is left to play.
    fn fill_dj_queue(&mut self, m: &str, prefetch: bool, wait: bool) {
        let Some(mp) = self.players.get(m) else { return };
        let Some(cur) = mp.cur.as_ref() else { return };
        let ahead = mp.queue.len().saturating_sub(cur.pos + 1);
        if ahead >= DJ_AHEAD || ahead > 0 && (!wait || mp.dj_trimmed.is_some_and(|at| at.elapsed() < DJ_SETTLE)) {
            return;
        }
        // Short of suitable songs, look again less often while some are left.
        let retry = Duration::from_secs(if ahead == 0 { 15 } else { 60 });
        let waiting = self.players.get_mut(m).and_then(|p| p.dj_waiting.take());
        let Some(mp) = self.players.get(m) else { return };
        let Some(cur) = mp.cur.as_ref() else { return };
        let Item::Track(track) = cur.item else { return };
        if !mp.prefs.queue_dj.unwrap_or(mp.prefs.dstm) || mp.mode != Mode::Play || mp.repeat != 0 || cur.book.is_some()
            || mp.dj_last_attempt.is_some_and(|(seq, at)| seq == cur.seq && at.elapsed() < retry)
            || self.time_check(m).is_err()
        {
            return;
        }
        let seq = cur.seq;
        let lib = self.lib();
        let members = self.active_members(m);
        if members.is_empty() { return; }
        let views: Vec<_> = members.iter().filter_map(|id| self.server.view_for_player(id)).collect();
        if !lib.tracks_info(&[track]).iter().any(|t|t.kind==crate::library::Kind::Music){
            self.players.get_mut(m).unwrap().dj_last_attempt = Some((seq, Instant::now()));
            return;
        }
        let Some(seeds) = self.dj_seeds(m) else { return };
        if seeds.similar.is_none() {
            if waiting.is_none() {
                let (lib, artists) = (lib.clone(), seeds.artists.clone());
                std::thread::spawn(move || crate::similar::prepare(&lib, &artists));
            }
            if wait && waiting.is_none_or(|since| since.elapsed() < Duration::from_secs(5)) {
                self.players.get_mut(m).unwrap().dj_waiting = waiting.or_else(|| Some(Instant::now()));
                return;
            }
        }
        let picks = lib.dj_tracks(&views.iter().map(AsRef::as_ref).collect::<Vec<_>>(), seeds.seeds(), DJ_AHEAD - ahead);
        self.players.get_mut(m).unwrap().dj_last_attempt = Some((seq, Instant::now()));
        if picks.is_empty() {
            return;
        }
        let _ = self.enqueue(m, picks.into_iter().map(Item::Track).collect(), Placement::Auto);
        for id in members {
            if prefetch && self.players[&id].tr.decoded_seq == Some(seq) {
                self.queue_next(m, &id);
            }
        }
    }

    fn skip_forward(&mut self, m: &str) {
        let Some(mp) = self.players.get(m) else { return };
        let pos = mp.cur.as_ref().map(|c| c.pos).unwrap_or(mp.index) + 1;
        if pos < mp.queue.len() {
            let _ = self.start_item(m, pos, 0);
        } else {
            self.stop_group(m);
            self.set_adult_in_charge(m, None);
        }
    }

    /// Who's in charge of the group's music for parental rules that let
    /// adults allow explicit songs (see `Profile::adults_allow_explicit`).
    pub fn set_adult_in_charge(&mut self, id: &str, user: Option<i64>) {
        let members = self.group(&self.master_of(id));
        self.server.set_adult_in_charge(&members, user);
    }

    /// No explicit songs here: baby mode is on in the group, or whoever is
    /// listening has chosen to leave them out (their preferences).
    pub fn baby_mode(&self, id: &str) -> bool {
        self.player_baby_mode(id) || self.server.listener_prefs(&self.master_of(id)).is_some_and(|p| p.hide_explicit)
    }

    fn player_baby_mode(&self, id: &str) -> bool {
        let master = self.master_of(id);
        self.group(&master).iter().any(|id| self.players.get(id).is_some_and(|p| {
            p.prefs.baby_mode && (*id == master || p.power && p.conn.is_some())
        }))
    }

    /// Move what's playing (the whole queue, where it's up to, repeat and
    /// shuffle) from one player to another: the first stops, the second
    /// carries on from the same point. Works between groups too.
    pub fn cmd_transfer(&mut self, from: &str, to: &str) -> Result<(), String> {
        let (fm, tm) = (self.master_of(from), self.master_of(to));
        if fm == tm {
            return Err("Those players are already playing the same thing".into());
        }
        if !self.players.get(to).map(|p| p.conn.is_some()).unwrap_or(false) {
            return Err("That player isn't connected".into());
        }
        self.check_power_on(to)?;
        if self.players.get(&fm).is_none_or(|src| src.queue.is_empty()) {
            return Err("Nothing to move: the queue is empty".into());
        }
        // Sending the queue to a player that's switched off turns it on.
        if self.players.get(to).is_some_and(|p| !p.power) {
            self.cmd_power(to, true)?;
        }
        let src = self.players.get(&fm).ok_or("unknown player")?;
        let (queue, repeat, shuffle, queue_dj) = (src.queue.clone(), src.repeat, src.shuffle, src.prefs.queue_dj);
        let index = src.cur.as_ref().map(|c| c.pos).unwrap_or(src.index);
        let was = src.mode;
        if was != Mode::Stop {
            self.time_check(&tm).map_err(|(_, denied)| denied.message())?;
            if self.active_members(&tm).is_empty() {
                return Err("That player is switched off".into());
            }
        }
        // Live streams rejoin "now"; files, podcast episodes and recorded
        // programmes carry on from the same second.
        let live = matches!(src.queue.get(index), Some(Item::Url { url, .. })
            if crate::podcasts::episode_id(url).is_none()
                && !self.server.plugins.source(url).is_some_and(|plugin| plugin.recorded_source(url)));
        let at = if live { 0 } else { self.elapsed_ms(&fm) };
        self.book_save(&fm);
        self.stop_group(&fm);
        // The player the queue leaves gets its own back if it was only
        // passing through; the one it arrives at keeps its own for later.
        self.return_own_queue(&fm);
        self.snapshot_queue(&tm, "moved");
        let dst = self.players.get_mut(&tm).ok_or("unknown player")?;
        dst.prefs.borrowed_queue = true;
        dst.queue = queue;
        dst.prefs.queue_dj = queue_dj;
        dst.repeat = repeat;
        dst.shuffle = shuffle;
        dst.index = index;
        dst.cur = None;
        dst.next = None;
        self.touch_playlist(&tm);
        self.notify(&tm, &["playlist", "load"]);
        if was != Mode::Stop {
            self.start_item(&tm, index, at)?;
            if was == Mode::Pause {
                self.cmd_pause(&tm, Some(true));
            }
        }
        tracing::info!("moved the queue from {fm} to {tm} ({} ms in)", at);
        Ok(())
    }

    pub fn stop_disabled_stations(&mut self) {
        let catalogue = crate::radio::catalogue(&self.server.lib.db);
        let stopped: Vec<_> = self.players.iter().filter_map(|(player_id, player)| {
            let Item::Url { url, .. } = &player.cur.as_ref()?.item else { return None };
            let id = url.strip_prefix(crate::radio::PREFIX)?;
            (!catalogue.enabled || !catalogue.stations.iter().any(|station| station.id == id))
                .then(|| player_id.clone())
        }).collect();
        for player in stopped {
            self.stop_group(&player);
        }
    }

    pub fn stop_group(&mut self, m: &str) {
        if self.players.get(m).map(|p| p.mode == Mode::Play).unwrap_or(false) {
            self.book_save(m);
        }
        let members = self.group(m);
        for id in &members {
            self.send(id, Strm::simple(b'q', 0).encode());
            if let Some(p) = self.players.get_mut(id) {
                p.tr.reset_stream();
            }
            self.restore_bedtime_volume(id);
        }
        if let Some(mp) = self.players.get_mut(m) {
            let was = mp.mode;
            mp.mode = Mode::Stop;
            if mp.cur.as_ref().is_some_and(|c| c.input.is_some()) { mp.remote_title = None; }
            mp.cur = None;
            mp.next = None;
            mp.sync_wait = None;
            if was != Mode::Stop {
                for id in members {
                    self.notify(&id, &["playlist", "stop"]);
                }
            }
        }
    }

    // ------------------------------------------------------------ timers

    /// Refresh the broadcast metadata for playing media providers.
    fn radio_tick(&mut self) {
        let delay_ms = self.server.cfg.radio.delay_secs as i64 * 1000;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ids: Vec<String> = self.players.keys().cloned().collect();
        for id in ids {
            let p = &self.players[&id];
            if p.conn.is_none() || self.master_of(&id) != id || p.mode != Mode::Play {
                continue;
            }
            let Some(cur) = p.cur.as_ref() else { continue };
            let Item::Url { url, .. } = &cur.item else { continue };
            let Some(plugin) = self.server.plugins.source(url).filter(|p| p.active()).cloned() else { continue };
            let Some(station) = plugin.live_id(url).map(str::to_owned) else { continue };
            let sync_ms = plugin.timing_ms();
            let seq = cur.seq;
            // Which moment of the broadcast is being heard: exactly, from the
            // stream's own timestamps, else a fixed delay behind real time.
            let (key, from_ms) = cur.mix.as_ref().and_then(|mix| mix.fresh.clone()).unwrap_or_else(|| (format!("{id}/{}", cur.seq), 0));
            let heard_ms = match crate::shared::origin_ms(&key) {
                Some(origin) => origin + self.elapsed_ms(&id) as i64 - i64::from(from_ms) - sync_ms,
                None => now_ms - delay_ms,
            };
            let (url, server) = (url.clone(), self.server.clone());
            tokio::spawn(async move {
                let heard = plugin.heard(&station, heard_ms).await;
                server.core(CoreMsg::Call(Box::new(move |c: &mut Core| {
                    let Some(mp) = c.players.get_mut(&id) else { return };
                    let same_item = mp.cur.as_ref().is_some_and(|cur| cur.seq == seq
                        && matches!(&cur.item, Item::Url { url: u, .. } if *u == url));
                    // Times wobble by a few ms each check; only real changes count.
                    let same = match (&mp.radio, &heard) {
                        (Some(a), Some(b)) => {
                            a.title == b.title && a.programme == b.programme && a.image == b.image
                                && a.song_start_ms.zip(b.song_start_ms).map(|(x, y)| (x - y).abs() < 1500).unwrap_or(a.song_start_ms == b.song_start_ms)
                                && (a.prog_start_ms - b.prog_start_ms).abs() < 1500
                        }
                        (None, None) => true,
                        _ => false,
                    };
                    if !plugin.active() || !same_item || same {
                        return;
                    }
                    mp.remote_title = heard.as_ref().map(|h| {
                        if h.title.is_empty() { h.programme.clone() } else { format!("{} - {}", h.artist, h.title) }
                    });
                    mp.radio = heard;
                    c.notify(&id, &["playlist", "newsong"]);
                })));
            });
        }
    }

    fn tick(&mut self, n: u64) {
        let now = Instant::now();
        if n.is_multiple_of(4) {
            self.note_for_streamer();
        }
        if n.is_multiple_of(240) {
            self.relax_bandwidth_caps();
        }
        let ids: Vec<String> = self.players.keys().cloned().collect();
        let now32 = server_ms32(&self.server, now);
        for id in &ids {
            if let Some(input) = self.players[id].cur.as_ref().and_then(|c| c.input.as_ref())
                && !self.announcing_alone(id) && !self.input_allowed(id, input.signed_in) {
                self.stop_group(id);
                continue;
            }
            let p = &self.players[id];
            if p.conn.is_none() {
                if p.tr.network.disconnected.is_some_and(|t| t.elapsed() > Duration::from_secs(315))
                    || p.tr.network.disconnected.is_some() && !self.native_restartable(id)
                        && (self.native_buffer_seconds(id) == 0 || p.mode != Mode::Play)
                {
                    self.stop_group(id);
                    self.players.get_mut(id).unwrap().tr.network.disconnected = None;
                }
                continue;
            }
            let m = self.master_of(id);
            let playing = self.players.get(&m).map(|mp| mp.mode == Mode::Play).unwrap_or(false);
            let grouped = self.group(&m).len() > 1;
            // A failed internet fetch can leave a player connected indefinitely
            // without ever starting. Never stop a group for one missing member.
            if playing && !grouped && p.tr.start_timed_out(now)
                && p.cur.as_ref().is_some_and(|c| !c.started && matches!(c.item, Item::Url { .. }))
            {
                tracing::warn!("{id}: no playback start or buffered audio after two minutes");
                self.stop_group(id);
                continue;
            }
            let interval = match (playing, grouped) {
                _ if p.tr.history.watching(self.server.now_ms()) => Duration::from_millis(500),
                (true, true) => Duration::from_millis(500),
                // Playing its own copy, a lone player needs no close watch:
                // it reports track ends itself. (Its link gives up after 12 s
                // without a word from Trill.)
                (true, false) if p.plays_local() || p.slow_status() => Duration::from_secs(5),
                (true, false) => Duration::from_millis(1000),
                _ => Duration::from_secs(5),
            };
            if now.duration_since(p.tr.last_status_req) >= interval {
                self.send(id, Strm::simple(b't', now32).encode());
                self.send_network_settings(id, false);
                self.players.get_mut(id).unwrap().tr.last_status_req = now;
            }
        }
        for id in &ids {
            if self.players[id].sync_wait.is_some() {
                self.check_sync_start(id, None);
            }
        }
        if n.is_multiple_of(4) {
            self.sync_tick();
        }
        // Sleep timers: fade out over the last seconds, then switch off.
        for id in &ids {
            let Some(t) = self.players[id].sleep_at else { continue };
            if now >= t {
                self.players.get_mut(id).unwrap().sleep_at = None;
                self.mark(id);
                let _ = self.cmd_power(id, false);
                // Back to its own volume for next time.
                if !self.players[id].local_volume() {
                    self.send_volume(id, self.output_volume(id));
                }
                continue;
            }
            let left = t.saturating_duration_since(now).as_secs_f32();
            let m = self.master_of(id);
            if left < SLEEP_FADE_SECS && !self.players[id].local_volume() && !self.fades.contains_key(&m)
                && self.players.get(&m).is_some_and(|p| p.mode == Mode::Play)
            {
                let v = (f32::from(self.output_volume(id)) * left / SLEEP_FADE_SECS).round().max(1.0);
                self.send_volume(id, v as u8);
            }
        }
        // Players left on but not playing switch off after a while.
        if n.is_multiple_of(4) {
            for id in &ids {
                let m = self.master_of(id);
                let playing = self.players.get(&m).is_some_and(|mp| mp.mode == Mode::Play);
                let p = &self.players[id];
                let idle = p.power && p.conn.is_some() && !playing;
                match (idle, p.idle_since) {
                    (false, _) => self.players.get_mut(id).unwrap().idle_since = None,
                    (true, None) => self.players.get_mut(id).unwrap().idle_since = Some(now),
                    (true, Some(t)) if now.duration_since(t) >= IDLE_OFF => {
                        tracing::info!("{id}: idle for {} minutes, switching off", IDLE_OFF.as_secs() / 60);
                        self.players.get_mut(id).unwrap().idle_since = None;
                        let _ = self.cmd_power(id, false);
                    }
                    _ => {}
                }
            }
        }
        // parental accounting & enforcement every second; fades every tick
        if n.is_multiple_of(4) {
            self.parental_tick();
            self.bedtime_tick();
            for id in &ids {
                let player = &self.players[id];
                if player.mode == Mode::Play && player.cur.as_ref().is_some_and(|cur| cur.started && cur.scrobble.is_some())
                    && self.master_of(id) == *id {
                    self.scrobble_tick(id);
                }
                let player = &self.players[id];
                if player.prefs.queue_dj.unwrap_or(player.prefs.dstm) && self.master_of(id) == *id
                    && player.cur.as_ref().is_some_and(|c| c.started)
                {
                    self.fill_dj_queue(id, true, true);
                }
            }
        }
        self.book_tick(n);
        if n.is_multiple_of(20) {
            self.radio_tick();
        }
        if !self.fades.is_empty() {
            self.step_fades();
        }
        self.announce_tick();
        for id in &ids {
            self.paint_display(id);
        }
        // Players gone too long are forgotten hourly, starting a few
        // minutes after startup once players have reconnected.
        if n % 14_400 == 1_200 {
            self.forget_gone_players();
        }
        if n.is_multiple_of(8) {
            self.server.save_state_if_dirty();
        }
        if n.is_multiple_of(80) {
            crate::mem::trim(); // return memory freed by bursts (artwork, scans) every ~20 s
        }
    }

    fn parental_tick(&mut self) {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let ids: Vec<String> = self.players.keys().cloned().collect();
        // An announcement isn't listening, and may be let past the rules.
        let alone: Vec<String> = ids.iter().filter(|id| self.announcing_alone(id)).cloned().collect();
        for id in &ids {
            let m = self.master_of(id);
            let playing = self.players.get(&m).map(|p| p.mode == Mode::Play).unwrap_or(false);
            let p = self.players.get_mut(id).unwrap();
            let secs = p.last_account.elapsed().as_secs() as u32;
            p.last_account = Instant::now();
            if !(playing && p.power && p.conn.is_some()) || alone.contains(&m) {
                continue;
            }
            if p.prefs.listened.0 != today {
                p.prefs.listened = (today.clone(), 0);
            }
            p.prefs.listened.1 += secs;
            self.dirty.insert(id.clone());
        }
        // Expire finished timers.
        let now = chrono::Utc::now().timestamp();
        {
            let mut st = self.server.state.lock();
            let mut changed = false;
            for p in st.players.values_mut() {
                if p.resume_at.map(|r| r <= now).unwrap_or(false) {
                    p.stop_at = None;
                    p.resume_at = None;
                    changed = true;
                }
                if p.bedtime_off_until.is_some_and(|until| until <= now) {
                    p.bedtime_off_until = None;
                    changed = true;
                }
            }
            if changed {
                self.server.mark_dirty();
            }
        }
        // Clear "time's up" notices once listening is allowed again.
        let time_msgs = [Denied::Schedule.message(), Denied::DailyLimit.message(), Denied::Timer.message(), Denied::Bedtime.message()];
        for id in &ids {
            let stale = self.players[id].denied.as_deref().map(|d| time_msgs.contains(&d)).unwrap_or(false);
            if stale && self.player_time_check(id).is_ok() {
                self.players.get_mut(id).unwrap().denied = None;
            }
        }
        // Enforce: per group, find members whose time is up.
        let masters: Vec<String> = ids.iter().filter(|id| self.master_of(id) == **id).cloned().collect();
        for m in masters {
            if self.fades.contains_key(&m) || alone.contains(&m) {
                continue;
            }
            let members = self.active_members(&m);
            let denied: Vec<(String, TimeUp)> =
                members.iter().filter_map(|id| self.player_time_check(id).err().map(|t| (id.clone(), t))).collect();
            if denied.is_empty() {
                continue;
            }
            let playing = self.players.get(&m).map(|p| p.mode == Mode::Play).unwrap_or(false);
            if !playing {
                // Idle but switched on: switch off where the rules say so.
                for (id, t) in &denied {
                    if t.power_off {
                        tracing::info!("{id}: parental controls switching player off: {}", t.denied.message());
                        self.force_off(id, t.denied.message());
                    } else if self.players[id].bedtime_end.is_some() {
                        self.end_bedtime(id);
                    }
                }
                continue;
            }
            self.begin_time_up(&m, members, denied);
        }
    }

    /// Start fading out the members whose time is up; when the fade ends,
    /// stop them (or the whole group if nobody else is listening) and switch
    /// them off if their rules ask for it.
    fn begin_time_up(&mut self, m: &str, members: Vec<String>, denied: Vec<(String, TimeUp)>) {
        let whole_group = denied.len() == members.len();
        let fade_secs = denied.iter().map(|(_, t)| t.fade_secs).max().unwrap_or(0) as f32;
        let targets: Vec<(String, u8)> = denied
            .iter()
            .map(|(id, _)| (id.clone(), self.output_volume(id)))
            .collect();
        let msg = denied[0].1.denied.message().to_string();
        tracing::info!("{m}: time is up for {:?} ({msg}); fading over {fade_secs}s", denied.iter().map(|d| &d.0).collect::<Vec<_>>());
        for (id, _) in &denied {
            self.notify(id, &["parental", "timeup", &msg]);
        }
        let fade = Fade {
            start: Instant::now(),
            secs: fade_secs,
            targets,
            power_off: denied.iter().filter(|(_, t)| t.power_off).map(|(id, _)| id.clone()).collect(),
            whole_group,
            msg,
        };
        self.fades.insert(m.to_string(), fade);
        self.step_fades();
    }

    fn step_fades(&mut self) {
        let done: Vec<String> = self.fades.iter().filter(|(_, f)| f.start.elapsed().as_secs_f32() >= f.secs).map(|(m, _)| m.clone()).collect();
        for (_, f) in self.fades.iter() {
            if f.secs <= 0.0 {
                continue;
            }
            // Volume steps are already logarithmic (0..100 = -50..0 dB), so a
            // linear ramp in steps is an even fade in loudness.
            let k = (1.0 - f.start.elapsed().as_secs_f32() / f.secs).clamp(0.0, 1.0);
            for (id, vol) in &f.targets {
                let v = (*vol as f32 * k).round().max(if k > 0.0 { 1.0 } else { 0.0 });
                self.send_volume(id, v as u8);
            }
        }
        for m in done {
            let f = self.fades.remove(&m).unwrap();
            if f.whole_group {
                self.stop_group(&m);
            }
            for (id, _) in &f.targets {
                if f.power_off.contains(id) {
                    self.force_off(id, &f.msg);
                } else if !f.whole_group {
                    // Take just this room out of the group; the others keep playing.
                    self.cmd_unsync(id);
                }
                // Time is up, so is any bedtime story: no timer left counting
                // down past the parental limit.
                self.end_bedtime(id);
                // Restore the volume setting for next time.
                self.send_volume(id, self.output_volume(id));
                if let Some(p) = self.players.get_mut(id) {
                    p.denied = Some(f.msg.clone());
                }
                self.notify(id, &["parental", "denied", &f.msg]);
            }
        }
    }

    /// Switch a player off because of parental rules.
    fn force_off(&mut self, id: &str, msg: &str) {
        if let Some(p) = self.players.get_mut(id) {
            p.denied = Some(msg.to_string());
        }
        if self.players.get(id).map(|p| p.power).unwrap_or(false) {
            let _ = self.set_power(id, false);
        }
        self.end_bedtime(id);
    }

    // ------------------------------------------------------------ persistence

    fn flush_dirty(&mut self) {
        if self.dirty.is_empty() {
            return;
        }
        let lib = self.lib();
        let ids: Vec<String> = self.dirty.drain().collect();
        let mut st = self.server.state.lock();
        for id in ids {
            let Some(p) = self.players.get_mut(&id) else { continue };
            // Who listens on a player is managed outside the core (sign-in,
            // player settings): keep those values, don't write stale ones back.
            if let Some(saved) = st.players.get(&id) {
                p.prefs.assumed_user = saved.assumed_user;
                p.prefs.listener = saved.listener;
            }
            if p.model != crate::webplayer::MODEL {
                p.prefs.last_name = Some(p.name.clone());
                p.prefs.last_model = Some(p.model_name.clone());
                p.prefs.last_model_key = Some(p.model.clone());
            }
            if p.conn.is_some() {
                p.prefs.last_seen = Some(chrono::Utc::now().timestamp());
            }
            p.prefs.volume = p.volume;
            p.prefs.muted = p.muted;
            p.prefs.power = p.power;
            p.prefs.repeat = p.repeat;
            p.prefs.shuffle = p.shuffle;
            p.prefs.index = p.index;
            p.prefs.sync_master = p.master.clone();
            p.prefs.sleep_until_ms = p.sleep_at.map(timer_to_wall);
            p.prefs.bedtime_until_ms = p.bedtime_end.map(timer_to_wall);
            p.prefs.bedtime_volume_on = p.bedtime_volume_active;
            p.prefs.queue = p.queue
                .canonical()
                .iter()
                .filter_map(|i| SavedItem::from_item(&lib, i))
                .collect();
            p.prefs.queue_order = p.queue.order().to_vec();
            p.prefs.album_plays = p.queue.album_plays.clone();
            p.prefs.queue_context = p.queue.context.clone();
            // Keep fields that are edited elsewhere (profile, name pref, ...) from the shared state.
            let shared = st.players.entry(id.clone()).or_default();
            p.prefs.profile = shared.profile.clone();
            p.prefs.sync_delay_ms = shared.sync_delay_ms;
            p.prefs.dstm = shared.dstm;
            p.prefs.replay_gain = shared.replay_gain;
            p.prefs.crossfade_secs = shared.crossfade_secs;
            p.prefs.soften = shared.soften;
            p.prefs.even_out = shared.even_out;
            p.prefs.balance = shared.balance;
            p.prefs.sound_all = shared.sound_all;
            p.prefs.keep_queue = shared.keep_queue;
            p.prefs.baby_mode = shared.baby_mode;
            p.prefs.casting = shared.casting;
            p.prefs.network_mode = shared.network_mode;
            p.prefs.network_buffer_secs = shared.network_buffer_secs;
            p.prefs.stop_at = shared.stop_at;
            p.prefs.resume_at = shared.resume_at;
            p.prefs.bedtime_off_until = shared.bedtime_off_until;
            if shared.name.is_some() {
                p.prefs.name = shared.name.clone();
            }
            *shared = p.prefs.clone();
        }
        drop(st);
        self.server.mark_dirty();
    }

    /// Reload editable prefs (after the web UI/API changed them).
    pub fn reload_prefs(&mut self, id: &str) {
        let prefs = self.server.state.lock().players.get(id).cloned();
        let mut dj_change = false;
        let mut baby_change = None;
        let mut sync_delay_changed = false;
        let mut renamed = None;
        if let (Some(p), Some(pr)) = (self.players.get_mut(id), prefs) {
            if let Some(name) = pr.name.filter(|name| *name != p.name) {
                p.name = name.clone();
                p.prefs.name = Some(name.clone());
                renamed = Some(name);
            }
            p.prefs.profile = pr.profile;
            sync_delay_changed = p.prefs.sync_delay_ms != pr.sync_delay_ms;
            p.prefs.sync_delay_ms = pr.sync_delay_ms;
            if p.prefs.dstm != pr.dstm {
                p.prefs.dstm = pr.dstm;
                p.dj_last_attempt = None;
                dj_change = p.master.is_none() && p.prefs.queue_dj.is_none();
            }
            p.prefs.replay_gain = pr.replay_gain;
            p.prefs.crossfade_secs = pr.crossfade_secs;
            p.prefs.soften = pr.soften;
            p.prefs.even_out = pr.even_out;
            p.prefs.balance = pr.balance;
            p.prefs.sound_all = pr.sound_all;
            p.prefs.keep_queue = pr.keep_queue;
            p.prefs.announce_volume = pr.announce_volume;
            if p.prefs.baby_mode != pr.baby_mode {
                baby_change = Some(pr.baby_mode);
            }
            p.prefs.baby_mode = pr.baby_mode;
            p.prefs.casting = pr.casting;
            p.prefs.network_mode = pr.network_mode;
            p.prefs.network_buffer_secs = pr.network_buffer_secs;
            p.prefs.stop_at = pr.stop_at;
            p.prefs.resume_at = pr.resume_at;
        }
        if let Some(name) = renamed {
            self.mark(id);
            self.send(id, slimproto::setd_name(&name));
            self.notify(id, &["client", "name"]);
        }
        self.send_network_settings(id, false);
        if sync_delay_changed {
            for member in self.group(&self.master_of(id)) {
                if let Some(p) = self.players.get_mut(&member) {
                    p.tr.sync.clear_samples();
                }
            }
        }
        if let Some(enabled) = baby_change {
            let master = self.master_of(id);
            if enabled {
                let explicit: HashSet<_> = self.lib().tracks_info(&self.queue_track_ids(&master))
                    .into_iter().filter(|track| track.explicit()).map(|track| track.id).collect();
                if !explicit.is_empty() {
                    self.queue_delete_where(&master, |item| matches!(item, Item::Track(id) if explicit.contains(id)));
                }
            }
            if let Some(p) = self.players.get_mut(&master) {
                p.dj_last_attempt = None;
            }
            for member in self.group(&master) {
                self.notify(&member, &["playlist", "baby_mode"]);
            }
        }
        if dj_change {
            self.dj_mode_changed(id);
        }
        // Re-apply volume clamp.
        if let Some(p) = self.players.get(id) {
            if p.local_volume() {
                self.send_volume(id, self.output_volume(id));
            } else {
                self.cmd_volume(id, p.listening_volume() as i32);
            }
        }
    }

    pub fn touch_playlist(&mut self, m: &str) {
        if let Some(p) = self.players.get_mut(m) {
            let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
            p.playlist_ts = now.max(p.playlist_ts + 0.001);
        }
        self.mark(m);
    }

    // ------------------------------------------------------------ status

    pub fn elapsed_ms(&self, m: &str) -> u32 {
        let Some(mp) = self.players.get(m) else { return 0 };
        let Some(cur) = &mp.cur else { return 0 };
        if !cur.started {
            return cur.offset_ms;
        }
        let Some(r) = self.elapsed_reference(m, cur.seq) else { return cur.offset_ms };
        let mut e = Self::stream_offset(r, cur.seq) as u64 + r.tr.elapsed_ms as u64;
        if mp.mode == Mode::Play && !r.tr.paused && r.conn.is_some()
            && !r.tr.network.native.as_ref().is_some_and(|report| report.flags & 1 != 0 && report.at.elapsed() < r.report_life(3))
        {
            // These report only every five seconds.
            let reach = if r.plays_local() || r.slow_status() { 7_000 } else { 3_000 };
            e += r.tr.stat_at.elapsed().as_millis().min(reach) as u64;
        }
        if cur.duration_ms > 0 {
            e = e.min(cur.duration_ms as u64);
        }
        e as u32
    }

    fn elapsed_reference(&self, m: &str, seq: u32) -> Option<&PlayerRt> {
        self.group(m).iter().filter_map(|id| self.players.get(id))
            .find(|p| (p.conn.is_some() || p.tr.network.disconnected.is_some()) && p.tr.playing_seq == Some(seq))
    }

    pub fn player_json(&self, id: &str, index: usize) -> Value {
        let p = &self.players[id];
        let playback = self.playback_state(id);
        json!({
            "playerindex": index.to_string(),
            "playerid": id,
            "cast_device": p.prefs.cast_device,
            "uuid": p.helo.uuid,
            "playback_state": playback,
            "current_seq": p.tr.playing_seq,
            "address": p.conn.as_ref().map(|c| c.ip.to_canonical().to_string()),
            "ip": p.conn.as_ref().map(|c| c.ip.to_string() + ":3483").unwrap_or_default(),
            "name": p.name,
            "seq_no": p.seq_no,
            "model": p.model,
            "modelname": p.model_name,
            "power": p.power as u8,
            "isplaying": (playback == "Playing") as u8,
            "displaytype": p.display.as_ref().map(display::LegacyDisplay::name).unwrap_or("none"),
            "isplayer": 1,
            "canpoweroff": 1,
            "connected": p.conn.is_some() as u8,
            "firmware": p.firmware,
            "local_volume": p.local_volume(),
            "network": self.player_network(id),
            "battery": self.battery(id),
            "casting": p.prefs.casting.unwrap_or(false),
        })
    }

    pub fn picker_state(&self, id: &str) -> Value {
        let player = &self.players[id];
        let master = self.master_of(id);
        let now = Instant::now();
        let seconds_left = |deadline: Instant| deadline.saturating_duration_since(now).as_millis().div_ceil(1000) as u64;
        let profile = self.server.profile_for_player(id);
        json!({
            "mode": self.players[&master].mode.as_str(),
            "sync_master": master,
            "profile": profile.as_ref().map(|(name, _)| name),
            "settings_locked": profile.is_some_and(|(_, profile)| profile.lock_settings),
            "sleep_in": player.sleep_at.map(seconds_left),
            "bedtime_in": player.bedtime_end.map(seconds_left),
            "power_blocked": self.check_power_on(id).err(),
            // Past bedtime or outside listening time, whether or not the rules switch it off.
            "time_blocked": self.player_time_check(id).err().map(|t| t.denied.message()),
        })
    }

    pub fn connected_ids(&self) -> Vec<String> {
        self.players.iter().filter(|(_, p)| p.conn.is_some()).map(|(id, _)| id.clone()).collect()
    }

    pub fn resolve_player(&self, key: &str) -> Option<String> {
        let k = key.to_ascii_lowercase();
        if k.starts_with("02:ca:") && !self.connected(&k)
            && let Some(p) = self.players.values().find(|p| p.prefs.cast_device.as_ref() == Some(&k)) {
            return Some(p.id.clone());
        }
        if self.players.contains_key(&k) {
            return Some(k);
        }
        if let Ok(i) = key.parse::<usize>() {
            return self.connected_ids().get(i).cloned();
        }
        self.players.iter().find(|(_, p)| p.name.eq_ignore_ascii_case(key)).map(|(id, _)| id.clone())
    }

    /// LMS `status` response.
    pub fn status(&self, id: &str, start: Option<usize>, count: usize, tags: &str, current_only: bool) -> Value {
        let Some(p) = self.players.get(id) else { return json!({"error": "unknown player"}) };
        let m = self.master_of(id);
        let mp = &self.players[&m];
        let lib = self.lib();
        let mut r = Map::new();
        r.insert("player_name".into(), json!(p.name));
        r.insert("player_connected".into(), json!(p.conn.is_some() as u8));
        if p.plays_local() {
            r.insert("local_copy".into(), json!(1));
        }
        if let Some(c) = &p.conn {
            r.insert("player_ip".into(), json!(format!("{}:3483", c.ip)));
        }
        r.insert("power".into(), json!(p.power as u8));
        r.insert("signalstrength".into(), json!(p.tr.signal));
        if let Some(battery) = self.battery(id) {
            r.insert("battery".into(), json!(battery));
        }
        r.insert("mode".into(), json!(mp.mode.as_str()));
        let volume = i32::from(p.listening_volume());
        r.insert("mixer volume".into(), json!(if p.local_volume() { self.output_volume(id) as i32 } else if p.muted { -volume } else { volume }));
        r.insert("playlist repeat".into(), json!(mp.repeat));
        r.insert("playlist shuffle".into(), json!(mp.shuffle));
        r.insert("playlist mode".into(), json!(if mp.prefs.queue_dj.unwrap_or(mp.prefs.dstm) { "on" } else { "off" }));
        r.insert("keep_queue".into(), json!(mp.prefs.keep_queue as u8));
        // The latest earlier queue, so apps can offer to undo a replacement.
        if let Some(s) = mp.prefs.queue_history.last() {
            r.insert("queue_saved".into(), json!({"id": s.saved_ms.to_string(), "reason": s.reason, "saved": s.saved_ms / 1000,
                "count": s.items.len(), "playing": s.playing}));
        }
        r.insert("baby_mode".into(), json!(p.prefs.baby_mode));
        r.insert("seq_no".into(), json!(p.seq_no));
        r.insert("digital_volume_control".into(), json!((!p.local_volume()) as u8));
        r.insert("local_volume".into(), json!(p.local_volume()));
        r.insert("playlist_timestamp".into(), json!(mp.playlist_ts));
        r.insert("playlist_tracks".into(), json!(mp.queue.len()));
        self.queue_status(&m, &mut r);
        if let Some(t) = p.sleep_at {
            r.insert("will_sleep_in".into(), json!(t.saturating_duration_since(Instant::now()).as_secs()));
            r.insert("sleep".into(), json!(t.saturating_duration_since(Instant::now()).as_secs()));
        }
        let group = self.group(&m);
        if group.len() > 1 {
            r.insert("sync_master".into(), json!(m));
            r.insert("sync_slaves".into(), json!(group[1..].join(",")));
        }
        if let Some(d) = &p.denied {
            r.insert("parental_message".into(), json!(d));
        }
        if let Some((name, prof)) = self.server.profile_for_player(id) {
            r.insert("parental_profile".into(), json!(name));
            r.insert("parental_locked".into(), json!(prof.lock_settings as u8));
        }
        let (stop_at, resume_at) = self.server.state.lock().players.get(id).map(|p| (p.stop_at, p.resume_at)).unwrap_or((None, None));
        let now = chrono::Utc::now().timestamp();
        if let Some(sa) = stop_at.filter(|_| resume_at.map(|r| r > now).unwrap_or(true)) {
            r.insert("parental_stop_at".into(), json!(sa));
            r.insert("parental_stop_in".into(), json!((sa - now).max(0)));
            if let Some(ra) = resume_at {
                r.insert("parental_resume_at".into(), json!(ra));
            }
        }
        if let Some(cur) = &mp.cur && cur.input.is_some() && let Item::Url { title, url } = &cur.item {
            r.insert("live_input".into(), json!(title));
            r.insert("suspended_tracks".into(), json!(mp.queue.len()));
            let name = mp.remote_title.as_ref().unwrap_or(title);
            let artist = if url == "trill-input:phone" { "Shared from Android" } else { title };
            let meta = json!({"id":url, "title":name, "artist":artist, "url":url, "remote":1, "playlist index":0});
            r.insert("current_title".into(), json!(name));
            r.insert("playlist_tracks".into(), json!(1));
            r.insert("playlist_cur_index".into(), json!("0"));
            r.insert("remoteMeta".into(), meta.clone());
            r.insert("can_seek".into(), json!(0));
            r.insert("time".into(), json!(self.elapsed_ms(&m) as f64 / 1000.0));
            if count > 0 { r.insert("playlist_loop".into(), json!([meta])); }
            return Value::Object(r);
        }
        if !mp.queue.is_empty() {
            let idx = mp.cur.as_ref().map(|c| c.pos).unwrap_or(mp.index);
            r.insert("playlist_cur_index".into(), json!(idx.to_string()));
            if mp.mode != Mode::Stop || mp.cur.is_some() {
                r.insert("time".into(), json!(self.elapsed_ms(&m) as f64 / 1000.0));
                r.insert("rate".into(), json!(if mp.mode == Mode::Play { 1 } else { 0 }));
            } else {
                r.insert("time".into(), json!(0));
            }
            let cur_item = mp.queue.get(idx);
            // How the audio gets to this player, and why the server had to step in.
            if let Some(stream) = self.stream_details(p, &m) {
                r.insert("stream".into(), stream);
            }
            match cur_item {
                Some(Item::Track(t)) => {
                    if let Some(tr) = lib.track(*t) {
                        r.insert("duration".into(), json!(tr.duration_ms as f64 / 1000.0));
                        r.insert("can_seek".into(), json!(1));
                        // Audiobooks: where we are in the whole book, so
                        // apps can show a book rather than a song.
                        if tr.kind == crate::library::Kind::Audiobook
                            && let Some(al) = tr.album_id.and_then(|a| lib.album(a))
                        {
                            let ids = lib.album_track_ids(al.id);
                            let chapter = ids.iter().position(|x| x == t).unwrap_or(0);
                            let pos = self.book_position(&m).map(|(_, ms)| ms);
                            r.insert("audiobook".into(), json!({"album_id": al.id, "title": al.title, "author": al.artist,
                                "duration_ms": al.duration_ms, "position_ms": pos, "chapter": chapter + 1, "chapters": ids.len(),
                                "last_night": mp.bedtime_pick.as_ref().filter(|pick| pick.album == al.id)}));
                        }
                    }
                    r.insert("remote".into(), json!(0));
                }
                Some(Item::Url { url, .. }) if let Some(meta) = crate::plugins::tracks::meta(&lib.db, url) => {
                    // A plugin's song plays like a file: known length, seekable.
                    r.insert("remote".into(), json!(1));
                    r.insert("duration".into(), json!(meta.duration_ms as f64 / 1000.0));
                    r.insert("can_seek".into(), json!(1));
                    r.insert("current_title".into(), json!(meta.title));
                    let mut m = meta.json();
                    m["id"] = json!(url);
                    m["url"] = json!(url);
                    m["remote"] = json!(1);
                    r.insert("remoteMeta".into(), m);
                }
                Some(Item::Url { title, url }) => {
                    r.insert("remote".into(), json!(1));
                    let pod_ms = mp.cur.as_ref().filter(|c| c.recorded_listener.is_some()).map(|c| c.duration_ms).unwrap_or(0);
                    if pod_ms > 0 {
                        r.insert("duration".into(), json!(pod_ms as f64 / 1000.0));
                        r.insert("can_seek".into(), json!(1u8));
                    } else {
                        r.insert("can_seek".into(), json!(0));
                    }
                    let current = mp.remote_title.as_deref().unwrap_or(title);
                    r.insert("current_title".into(), json!(current));
                    if let Some(h) = &mp.radio {
                        r.insert("programme".into(), json!({"title": h.programme, "station": h.station, "synopsis": h.synopsis, "start_ms": h.prog_start_ms, "end_ms": h.prog_end_ms}));
                    }
                    let meta = match &mp.radio {
                        Some(h) if !h.title.is_empty() => json!({"id": url, "title": h.title, "artist": h.artist, "album": h.album(), "artwork_url": h.image, "url": url, "remote": 1, "song_start_ms": h.song_start_ms}),
                        Some(h) => json!({"id": url, "title": h.programme, "artist": h.station, "artwork_url": h.image, "url": url, "remote": 1}),
                        None => json!({"id": url, "title": mp.remote_title.clone().unwrap_or_else(|| title.clone()), "artist": title, "url": url, "remote": 1,
                            "artwork_url": self.server.plugins.source(url).and_then(|plugin| plugin.bbc_episode_artwork(url))}),
                    };
                    r.insert("remoteMeta".into(), meta);
                }
                None => {}
            }
            // playlist window
            let (s, c) = if current_only { (idx, 1) } else { (start.unwrap_or(idx), count) };
            if c > 0 {
                let ids: Vec<u32> = mp.queue.iter().skip(s).take(c).filter_map(|i| if let Item::Track(t) = i { Some(*t) } else { None }).collect();
                let infos: std::collections::HashMap<u32, crate::library::TrackInfo> = lib.tracks_info(&ids).into_iter().map(|t| (t.id, t)).collect();
                let want_stats = tags.contains('R') || tags.contains('O');
                let loop_: Vec<Value> = mp
                    .queue
                    .iter()
                    .enumerate()
                    .skip(s)
                    .take(c)
                    .map(|(i, item)| {
                        let mut f = match item {
                            Item::Track(t) => match infos.get(t) {
                                Some(ti) => crate::fields::track(ti, tags, if want_stats { lib.stats_for(&ti.path) } else { None }),
                                None => crate::fields::missing(*t),
                            },
                            Item::Url { url, title } => {
                                let mut m = Map::new();
                                m.insert("id".into(), json!(format!("-{}", i + 1)));
                                m.insert("title".into(), json!(if title.is_empty() { url } else { title }));
                                m.insert("url".into(), json!(url));
                                m.insert("remote".into(), json!(1));
                                if let Some(meta) = crate::plugins::tracks::meta(&lib.db, url)
                                    && let Value::Object(fields) = meta.json()
                                {
                                    m.extend(fields);
                                }
                                if let Some(episode) = crate::podcasts::episode_id(url)
                                    && let Some((_, _, ep, show, img)) = crate::podcasts::episode_source(&lib, episode)
                                {
                                    m.insert("title".into(), json!(ep));
                                    m.insert("artist".into(), json!(show));
                                    m.insert("artwork_url".into(), json!(img));
                                    m.insert("podcast".into(), json!(1));
                                    if let Some(key) = crate::podcasts::episode_show(&lib, episode).and_then(|id| crate::podcasts::show_key(&lib, id)) {
                                        m.insert("show".into(), json!({"provider": crate::plugins::APPLE_PODCASTS, "id": key}));
                                    }
                                }
                                if let Some(art) = self.server.plugins.source(url).and_then(|plugin| plugin.bbc_episode_artwork(url)) {
                                    m.insert("artwork_url".into(), json!(art));
                                }
                                if let Some(plugin) = self.server.plugins.source(url).filter(|plugin| plugin.recorded_source(url))
                                    && crate::podcasts::episode_id(url).is_none()
                                {
                                    m.insert("podcast".into(), json!(1));
                                    if let Some(episode) = plugin.episode_metadata(url) {
                                        m.insert("artist".into(), json!(episode.show));
                                        if !episode.programme_id.is_empty() {
                                            // Lets apps link the show back to its episode list.
                                            m.insert("show".into(), json!({"provider": plugin.manifest.id, "id": episode.programme_id}));
                                        }
                                    }
                                }
                                if i == mp.cur.as_ref().map(|c| c.pos).unwrap_or(mp.index)
                                    && let Some(h) = &mp.radio
                                {
                                    if h.title.is_empty() {
                                        m.insert("title".into(), json!(h.programme));
                                        m.insert("artist".into(), json!(h.station));
                                    } else {
                                        m.insert("title".into(), json!(h.title));
                                        m.insert("artist".into(), json!(h.artist));
                                        m.insert("album".into(), json!(h.album()));
                                        m.insert("song_start_ms".into(), json!(h.song_start_ms));
                                    }
                                    m.insert("artwork_url".into(), json!(h.image));
                                    m.insert("remote_title".into(), json!(h.station));
                                    m.insert("programme".into(), json!({"title": h.programme, "station": h.station, "synopsis": h.synopsis, "start_ms": h.prog_start_ms, "end_ms": h.prog_end_ms}));
                                }
                                m
                            }
                        };
                        f.insert("playlist index".into(), json!(i));
                        f.insert("queue_role".into(), json!(mp.queue.role(i)));
                        Value::Object(f)
                    })
                    .collect();
                r.insert("playlist_loop".into(), Value::Array(loop_));
            }
        }
        // Lyrion leaves the key out when there's no artwork. Home Assistant
        // fails to update the player if it's null.
        for key in ["remoteMeta", "playlist_loop"] {
            match r.get_mut(key) {
                Some(Value::Array(items)) => items.iter_mut().for_each(drop_null_artwork),
                Some(meta) => drop_null_artwork(meta),
                None => {}
            }
        }
        Value::Object(r)
    }

    // ------------------------------------------------------------ commands

    pub fn cmd_play(&mut self, id: &str) {
        if self.check_power_on(id).is_err() {
            return;
        }
        let m = self.master_of(id);
        let Some(mp) = self.players.get(&m) else { return };
        match mp.mode {
            Mode::Pause => self.cmd_pause(id, Some(false)),
            Mode::Play => {}
            Mode::Stop => {
                if !mp.queue.is_empty() {
                    let i = mp.index;
                    if self.server.bedtime_now(&m) && let Some(Item::Track(track)) = mp.queue.get(i)
                        && let Some((album, _)) = self.lib().book_of_track(*track)
                    {
                        let _ = self.cmd_bedtime(id, album, None);
                        return;
                    }
                    let seek = mp.interrupted.as_ref().filter(|(item, _)| mp.queue.get(i) == Some(item))
                        .map_or_else(|| self.resume_point(&m, i), |(_, ms)| *ms);
                    let _ = self.start_item(&m, i, seek);
                }
            }
        }
    }

    /// Where Play should start queue item `pos` after a stop: an audiobook
    /// chapter or podcast episode picks up at the player's saved place
    /// (music starts at the top).
    fn resume_point(&self, m: &str, pos: usize) -> u32 {
        let lib = self.lib();
        match self.players.get(m).and_then(|p| p.queue.get(pos)) {
            Some(Item::Track(t)) => {
                let Some((album, _)) = lib.book_of_track(*t) else { return 0 };
                let book_ms = self.book_resume_ms(m, album);
                let parts = lib.book_parts(album);
                let (i, offset) = crate::library::Library::book_locate(&parts, book_ms);
                if parts.get(i).map(|p| p.track_id) == Some(*t) { offset } else { 0 }
            }
            Some(Item::Url { .. }) => self.recorded_queue_resume(m, pos),
            None => 0,
        }
    }

    fn recorded_queue_resume(&self, master: &str, pos: usize) -> u32 {
        let Some(Item::Url { url, .. }) = self.players.get(master).and_then(|player| player.queue.get(pos)) else { return 0 };
        self.server.plugins.recorded_resume(&self.lib(), &self.server.listener_key(master), url)
    }

    pub fn cmd_pause(&mut self, id: &str, on: Option<bool>) {
        self.pause_transport(id, on);
    }

    fn pause_transport(&mut self, id: &str, on: Option<bool>) {
        let m = self.master_of(id);
        let Some(mode) = self.players.get(&m).map(|p| p.mode) else { return };
        let on = on.unwrap_or(mode == Mode::Play);
        if on && self.casting(&m) { self.stop_group(&m); return; }
        if !on && self.check_power_on(id).is_err() {
            return;
        }
        self.book_save(&m);
        match (mode, on) {
            (Mode::Play, true) => {
                for id in self.active_members(&m) {
                    self.send(&id, Strm::simple(b'p', 0).encode());
                    let tr = &mut self.players.get_mut(&id).unwrap().tr;
                    tr.paused = true;
                    tr.halted = false;
                }
                self.players.get_mut(&m).unwrap().mode = Mode::Pause;
                for id in self.group(&m) {
                    self.notify(&id, &["playlist", "pause", "1"]);
                }
            }
            (Mode::Pause, false) => {
                if self.server.bedtime_now(&m) && !self.group(&m).iter().any(|id| self.players[id].bedtime_end.is_some())
                    && let Some((album, _)) = self.book_position(&m)
                {
                    let _ = self.cmd_bedtime(id, album, None);
                    return;
                }
                if let Err((who, d)) = self.time_check(&m) {
                    self.notify(&who, &["parental", "denied", d.message()]);
                    return;
                }
                let members = self.active_members(&m);
                if members.len() > 1 {
                    let start = self.group_start_time(members.iter().map(String::as_str), 200);
                    let ahead = self.paused_ahead(&members);
                    for (id, ahead) in members.iter().zip(ahead) {
                        self.unpause_at(id, start.wrapping_add(ahead));
                    }
                } else {
                    for id in &members {
                        self.send(id, Strm::simple(b'u', 0).encode());
                        self.players.get_mut(id).unwrap().tr.paused = false;
                    }
                }
                let player = self.players.get_mut(&m).unwrap();
                player.mode = Mode::Play;
                if player.tr.waiting_since.is_some() { player.tr.waiting_since = Some(Instant::now()); }
                for id in self.group(&m) {
                    self.notify(&id, &["playlist", "pause", "0"]);
                }
            }
            (Mode::Stop, false) => self.cmd_play(id),
            _ => {}
        }
    }

    pub fn cmd_stop(&mut self, id: &str) {
        let m = self.master_of(id);
        self.stop_group(&m);
        self.set_adult_in_charge(&m, None);
        for member in self.group(&m) {
            self.end_bedtime(&member);
        }
    }

    pub fn cmd_jump(&mut self, id: &str, pos: usize) -> Result<(), String> {
        let m = self.master_of(id);
        let n = self.players.get(&m).map(|p| p.queue.len()).unwrap_or(0);
        if n == 0 {
            return Ok(());
        }
        let pos = pos.min(n - 1);
        if self.server.bedtime_now(&m) && let Some(Item::Track(track)) = self.players[&m].queue.get(pos)
            && let Some((album, _)) = self.lib().book_of_track(*track)
        {
            let continuing = self.book_position(&m).is_some_and(|(current, _)| current == album)
                && self.group(&m).iter().any(|id| self.players[id].bedtime_end.is_some());
            if !continuing {
                return self.cmd_bedtime(id, album, None).map(|_| ());
            }
        }
        self.start_selected_item(&m, pos)
    }

    pub fn cmd_jump_rel(&mut self, id: &str, delta: i64) {
        let m = self.master_of(id);
        let Some(mp) = self.players.get(&m) else { return };
        let n = mp.queue.len() as i64;
        if n == 0 {
            return;
        }
        let stopped = mp.mode == Mode::Stop;
        let cur = mp.cur.as_ref().map(|c| c.pos).unwrap_or(mp.index) as i64;
        // "previous" within the first seconds restarts the track in LMS; keep it simple:
        if delta < 0 && self.elapsed_ms(&m) > 5000 {
            let _ = self.start_item(&m, cur as usize, 0);
            return;
        }
        let mut pos = cur + delta;
        if pos < 0 {
            pos = if mp.repeat == 2 { n - 1 } else { 0 };
        }
        if pos >= n {
            // Stopped, a skip always starts something: past the end, the first item.
            if mp.repeat == 2 || stopped {
                pos = 0;
            } else {
                self.stop_group(&m);
                let p = self.players.get_mut(&m).unwrap();
                p.queue.context.finished = true;
                p.index = 0;
                self.mark(&m);
                return;
            }
        }
        let _ = self.start_selected_item(&m, pos as usize);
    }

    fn start_selected_item(&mut self, master: &str, pos: usize) -> Result<(), String> {
        let backwards = pos < self.queue_index(master);
        self.start_item(master, pos, self.recorded_queue_resume(master, pos))?;
        if backwards {
            self.players.get_mut(master).unwrap().queue.regroup(pos + 1);
            self.touch_playlist(master);
        }
        self.fill_dj_queue(master, false, true);
        Ok(())
    }

    pub fn cmd_seek(&mut self, id: &str, ms: u32) {
        let m = self.master_of(id);
        if self.casting(&m) { return; }
        let Some(mp) = self.players.get(&m) else { return };
        let pos = mp.cur.as_ref().map(|c| c.pos).unwrap_or(mp.index);
        if mp.queue.is_empty() {
            return;
        }
        // A seek back to zero is still the same listen.
        let progress = mp.cur.as_ref().and_then(|cur| cur.scrobble.clone());
        if self.start_item(&m, pos, ms).is_ok() && ms == 0 && let Some(mut progress) = progress
            && let Some(cur) = self.players.get_mut(&m).and_then(|p| p.cur.as_mut()) && cur.pos == pos {
            progress.seek(0);
            cur.scrobble = Some(progress);
        }
    }

    /// Send the volume `vol`, the same on both channels (balance is in the stream).
    pub fn send_volume(&self, id: &str, vol: u8) {
        self.send(id, slimproto::audg(vol, true));
    }

    /// Output gain before transient fades. Local-volume clients still honour
    /// an assigned parental volume ceiling and stop timers.
    pub fn output_volume(&self, id: &str) -> u8 {
        let Some(p) = self.players.get(id) else { return 0 };
        let volume = if p.local_volume() { 100 } else if p.muted { 0 } else { p.listening_volume() };
        self.server.profile_for_player(id).and_then(|(_, p)| p.max_volume).map_or(volume, |max| volume.min(max))
    }

    pub fn cmd_volume(&mut self, id: &str, v: i32) {
        let max = self.server.profile_for_player(id).and_then(|(_, p)| p.max_volume);
        let Some(p) = self.players.get_mut(id) else { return };
        if p.local_volume() { return }
        let mut v = v.clamp(0, 100) as u8;
        if let Some(mx) = max {
            v = v.min(mx);
        }
        // The same volume again changes nothing (devices re-send theirs).
        if p.listening_volume() == v && !p.muted {
            return;
        }
        if p.bedtime_volume_active {
            p.prefs.bedtime_volume = Some(v);
        } else {
            p.volume = v;
        }
        p.muted = false;
        self.send_volume(id, v);
        self.mark(id);
        self.notify(id, &["mixer", "volume", &v.to_string()]);
    }

    pub fn cmd_volume_rel(&mut self, id: &str, d: i32) {
        let v = self.players.get(id).map(|p| p.listening_volume() as i32).unwrap_or(0);
        self.cmd_volume(id, v + d);
    }

    pub fn cmd_mute(&mut self, id: &str, on: Option<bool>) {
        let Some(p) = self.players.get_mut(id) else { return };
        if p.local_volume() { return }
        let on = on.unwrap_or(!p.muted);
        p.muted = on;
        self.send_volume(id, self.output_volume(id));
        self.mark(id);
        self.notify(id, &["mixer", "muting", if on { "1" } else { "0" }]);
    }

    /// Power on/off as requested by a user. Switching on is refused while a
    /// parental rule says the player must stay off.
    pub fn cmd_power(&mut self, id: &str, on: bool) -> Result<(), String> {
        if on && let Err(msg) = self.check_power_on(id) {
            if let Some(p) = self.players.get_mut(id) {
                p.denied = Some(msg.into());
            }
            self.send(id, slimproto::aude(false));
            self.notify(id, &["parental", "denied", msg]);
            self.notify(id, &["power", "0"]);
            return Err(msg.into());
        }
        self.set_power(id, on);
        Ok(())
    }

    fn set_power(&mut self, id: &str, on: bool) {
        let Some(p) = self.players.get_mut(id) else { return };
        if p.power == on {
            return;
        }
        p.power = on;
        if let Some(conn) = &mut p.conn {
            conn.startup = None;
        }
        self.send(id, slimproto::aude(on));
        let m = self.master_of(id);
        if !on {
            self.server.set_adult_in_charge(&[id.to_string()], None);
            if m == id && self.active_members(&m).is_empty() {
                self.stop_group(&m);
            } else if m == id {
                // Master powered off but slaves still on: keep group playing.
                self.send(id, Strm::simple(b'q', 0).encode());
                self.players.get_mut(id).unwrap().tr.reset_stream();
            } else {
                self.send(id, Strm::simple(b'q', 0).encode());
                self.players.get_mut(id).unwrap().tr.reset_stream();
            }
            self.restore_bedtime_volume(id);
        }
        // Powered on into a playing group: the sync tick re-joins it seamlessly.
        self.mark(id);
        self.notify(id, &["power", if on { "1" } else { "0" }]);
    }


    pub fn stop_plugin_streams(&mut self, plugin: &crate::plugins::Plugin) {
        if plugin.active() { return; }
        let masters: Vec<_> = self.players.iter().filter_map(|(id, player)| {
            if player.master.is_some() { return None; }
            let current = player.cur.as_ref()?;
            matches!(&current.item, Item::Url { url, .. } if plugin.owns(url)).then(|| (id.clone(), current.seq))
        }).collect();
        for (id, seq) in masters {
            for member in self.group(&id) {
                if let Some(player) = self.players.get_mut(&member) {
                    player.plans.retain(|(plan_seq, _)| *plan_seq != seq);
                }
            }
            crate::shared::close(&format!("{id}/{seq}"));
            if let Some((key, _)) = self.players.get(&id).and_then(|p| p.cur.as_ref()).and_then(|c| c.mix.as_ref()).and_then(|mix| mix.fresh.as_ref()) {
                crate::shared::close(key);
            }
            self.stop_group(&id);
        }
    }

    /// Drop a player's connection (e.g. after it was blocked).
    pub fn kick(&mut self, id: &str) {
        if let Some(p) = self.players.get_mut(id) {
            if p.conn.take().is_some() {
                p.tr.reset_stream();
                tracing::info!("player {id} disconnected by an administrator");
                self.server.audit("player.disconnected", None, Some(id), format!("{}: blocked by an administrator", p.name));
                self.notify(id, &["client", "disconnect"]);
            }
        }
    }

    pub fn is_cast(&self, id: &str) -> bool {
        self.players.get(id).map(|p| p.model == "chromecast").unwrap_or(false)
    }

    /// Title/artist/album/artwork for what a Cast device is about to play.
    pub fn cast_metadata(&self, id: &str, seq: u32) -> Value {
        let m = self.master_of(id);
        let Some(mp) = self.players.get(&m) else { return json!({}) };
        let item = [mp.cur.as_ref(), mp.next.as_ref()].into_iter().flatten().find(|p| p.seq == seq).map(|p| p.item.clone());
        match item {
            Some(Item::Track(t)) => match self.lib().track(t) {
                Some(tr) => json!({"title": tr.title, "artist": tr.artist_names(), "album": tr.album, "art": format!("/music/{t}/cover_600x600_m.jpg"), "live": false}),
                None => json!({}),
            },
            Some(Item::Url { url, .. }) if let Some(meta) = crate::plugins::tracks::meta(&self.lib().db, &url) => {
                json!({"title": meta.title, "artist": meta.artist, "album": meta.album, "art": meta.art, "live": false})
            }
            Some(Item::Url { title, url }) => {
                // Podcast episodes: the show's artwork and name.
                if let Some((_, _, ep, show, img)) = crate::podcasts::episode_id(&url).and_then(|e| crate::podcasts::episode_source(&self.lib(), e)) {
                    return json!({"title": ep, "artist": show, "art": img, "live": false});
                }
                if let Some(art) = self.server.plugins.source(&url).and_then(|plugin| plugin.bbc_episode_artwork(&url)) {
                    return json!({"title": title, "art": art, "live": false});
                }
                // Broadcast metadata, falling back to the station listing.
                if let Some(h) = &mp.radio {
                    let t = if h.title.is_empty() { h.programme.clone() } else { h.title.clone() };
                    let a = if h.title.is_empty() { h.station.clone() } else { h.artist.clone() };
                    return json!({"title": t, "artist": a, "album": h.album(), "art": h.image, "live": true});
                }
                if let Some(plugin) = self.server.plugins.source(&url)
                    && let Some(station) = plugin.live_id(&url).and_then(|id| plugin.cached_station(id))
                {
                    let programme = station["on_now"].as_str().filter(|s| !s.is_empty());
                    return json!({"title": programme.or(station["title"].as_str()), "artist": station["title"],
                        "art": station["image"].as_str().or(station["logo"].as_str()), "live": true});
                }
                json!({"title": if title.is_empty() { url } else { title }, "live": true})
            }
            None => json!({}),
        }
    }

    /// `id sync target`: `id` joins `target`'s group.
    pub fn cmd_sync(&mut self, id: &str, target: &str) -> Result<(), String> {
        if !self.players.contains_key(target) || id == target {
            return Err("unknown player".into());
        }
        if self.casting(&self.master_of(id)) || self.casting(&self.master_of(target)) {
            return Err("Stop casting before changing the group".into());
        }
        if [id, target].iter().any(|id| self.players.get(*id).is_some_and(|p| crate::casting::is_output(&p.model))) {
            return Err("AirPlay and AriaCast speakers play independently".into());
        }
        if self.is_cast(id) || self.is_cast(target) {
            return Err("Cast devices can't play in sync with other players".into());
        }
        let web = |c: &Self, p: &str| c.players.get(p).map(|x| x.model == crate::webplayer::MODEL).unwrap_or(false);
        if web(self, id) || web(self, target) {
            return Err("Browser players can't play in sync with other players".into());
        }
        let tm = self.master_of(target);
        if self.master_of(id) == tm {
            return Ok(());
        }
        self.check_power_on(id)?;
        self.check_power_on(target)?;
        self.cmd_unsync(id);
        self.send(id, Strm::simple(b'q', 0).encode());
        if let Some(p) = self.players.get_mut(id) {
            p.master = Some(tm.clone());
            p.mode = Mode::Stop;
            p.cur = None;
            p.next = None;
            p.tr.reset_stream();
        }
        // Joining a group means listening to it: a player that was switched
        // off would otherwise follow the group in silence.
        if let Some(p) = self.players.get_mut(id)
            && !p.power
        {
            p.power = true;
            self.send(id, slimproto::aude(true));
            self.notify(id, &["power", "1"]);
        }
        self.mark(id);
        if self.players.get(&tm).map(|p| p.mode == Mode::Play).unwrap_or(false) {
            // Join without interrupting the rooms already playing.
            self.rejoin_member(&tm, id);
        }
        for m in self.group(&tm) {
            self.notify(&m, &["sync", target]);
        }
        Ok(())
    }

    pub fn cmd_unsync(&mut self, id: &str) {
        let m = self.master_of(id);
        if self.casting(&m) { self.stop_group(&m); }
        let group = self.group(&m);
        if group.len() < 2 {
            if let Some(p) = self.players.get_mut(id) {
                p.master = None;
            }
            return;
        }
        if m == id {
            // Promote the first slave and hand over the queue.
            let new_m = group[1].clone();
            let old = self.players.get_mut(id).unwrap();
            let queue = std::mem::take(&mut old.queue);
            let (index, mode, repeat, shuffle, playlist_ts) = (old.index, old.mode, old.repeat, old.shuffle, old.playlist_ts);
            let queue_dj = old.prefs.queue_dj;
            let cur = old.cur.take();
            let next = old.next.take();
            old.mode = Mode::Stop;
            old.queue = queue.clone();
            for gid in &group[1..] {
                self.players.get_mut(gid).unwrap().master = if *gid == new_m { None } else { Some(new_m.clone()) };
                self.mark(gid);
            }
            let nm = self.players.get_mut(&new_m).unwrap();
            nm.queue = queue;
            nm.prefs.queue_dj = queue_dj;
            nm.index = index;
            nm.mode = mode;
            nm.repeat = repeat;
            nm.shuffle = shuffle;
            nm.cur = cur;
            nm.next = next;
            nm.playlist_ts = playlist_ts;
            self.mark(&new_m);
        } else if let Some(p) = self.players.get_mut(id) {
            p.master = None;
            p.mode = Mode::Stop;
        }
        self.send(id, Strm::simple(b'q', 0).encode());
        if let Some(p) = self.players.get_mut(id) {
            p.tr.reset_stream();
        }
        self.mark(id);
        self.notify(id, &["sync", "-"]);
    }

    pub fn cmd_name(&mut self, id: &str, name: &str) {
        let Some(p) = self.players.get_mut(id) else { return };
        p.name = name.to_string();
        p.prefs.name = Some(name.to_string());
        self.server.state.lock().players.entry(id.to_string()).or_default().name = Some(name.to_string());
        self.send(id, slimproto::setd_name(name));
        self.mark(id);
        self.notify(id, &["name", name]);
    }

    pub fn set_battery(&mut self, id: &str, battery: Battery) -> Result<(), String> {
        let p = self.players.get_mut(id).ok_or("Unknown player")?;
        let changed = p.battery.is_none_or(|(old, _)| old != battery);
        p.battery = Some((battery, Instant::now()));
        if changed {
            self.notify(id, &["battery"]);
        }
        Ok(())
    }

    /// A connected player's battery. Players repeat their report every few
    /// minutes, so an old one means they've stopped (or lost the battery).
    fn battery(&self, id: &str) -> Option<Battery> {
        let p = self.players.get(id).filter(|p| p.conn.is_some())?;
        p.battery.filter(|(_, at)| at.elapsed() < Duration::from_secs(20 * 60)).map(|(battery, _)| battery)
    }

    /// Save something on a preset button (1 to 6).
    pub fn set_preset(&mut self, id: &str, number: u8, preset: crate::state::Preset) -> Result<(), String> {
        let p = self.players.get_mut(id).ok_or("Unknown player")?;
        p.prefs.presets.insert(number, preset);
        self.mark(id);
        self.notify(id, &["jivefavorites", "set_preset"]);
        Ok(())
    }

    pub fn preset(&self, id: &str, number: u8) -> Option<crate::state::Preset> {
        self.players.get(id)?.prefs.presets.get(&number).cloned()
    }

    /// Which presets are set, as SqueezePlay's `preset_loop` lists them.
    pub fn preset_loop(&self, id: &str) -> Vec<u8> {
        (1..=6).map(|n| u8::from(self.preset(id, n).is_some())).collect()
    }

    pub fn cmd_sleep(&mut self, id: &str, secs: u32) {
        let fading = self.players.get(id).and_then(|p| p.sleep_at)
            .is_some_and(|t| t.saturating_duration_since(Instant::now()).as_secs_f32() < SLEEP_FADE_SECS);
        if let Some(p) = self.players.get_mut(id) {
            p.sleep_at = if secs == 0 { None } else { Some(Instant::now() + Duration::from_secs(secs as u64)) };
        }
        // Cancelled or put back mid-fade: the volume comes back up.
        if fading && self.players.get(id).is_some_and(|p| !p.local_volume()) {
            self.send_volume(id, self.output_volume(id));
        }
        self.mark(id);
        self.notify(id, &["sleep", &secs.to_string()]);
    }

    pub fn cmd_repeat(&mut self, id: &str, mode: Option<u8>) {
        let m = self.master_of(id);
        let Some(p) = self.players.get_mut(&m) else { return };
        let old = p.repeat;
        let new = mode.unwrap_or((old + 1) % 3).min(2);
        if old == new { return; }
        p.repeat = new;
        let replan = p.cur.as_ref().zip(p.next.as_ref()).filter(|(cur, next)| {
            (new == 1 && next.pos != cur.pos)
                || (old == 1 && new != 1 && (new == 0 || p.queue.len() > 1))
                || (old == 2 && new == 0 && next.pos <= cur.pos)
        }).map(|(cur, _)| (cur.pos, p.mode == Mode::Pause));
        if let Some((pos, paused)) = replan {
            // A different track may already be buffered on the client.
            let elapsed = self.elapsed_ms(&m);
            if self.start_item(&m, pos, elapsed).is_ok() && paused {
                self.cmd_pause(&m, Some(true));
            }
        }
        self.mark(&m);
        for member in self.group(&m) {
            self.notify(&member, &["playlist", "repeat", &new.to_string()]);
        }
    }

    pub fn cmd_shuffle(&mut self, id: &str, mode: Option<u8>) {
        let m = self.master_of(id);
        let Some(p) = self.players.get_mut(&m) else { return };
        let new = mode.unwrap_or(if p.shuffle > 0 { 0 } else { 1 }).min(2);
        if (new > 0) != (p.shuffle > 0) {
            let keep = if p.mode != Mode::Stop || !p.queue.is_empty() { Some(p.cur.as_ref().map(|c| c.pos).unwrap_or(p.index)) } else { None };
            let np = p.queue.set_shuffle(new > 0, keep);
            if let Some(np) = np {
                p.index = np;
                if let Some(c) = p.cur.as_mut() {
                    c.pos = np;
                }
            }
            // The prepared "next" no longer follows; it will be recomputed if not yet sent.
            p.next = None;
        }
        p.shuffle = new;
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "shuffle", &new.to_string()]);
    }

    /// Replace the queue and start playing at `start`.
    pub fn queue_load(&mut self, id: &str, items: Vec<Item>, start: usize, play: bool) -> Result<(), String> {
        self.queue_load_at(id, items, start, play, 0)
    }

    pub fn queue_load_at(&mut self, id: &str, items: Vec<Item>, start: usize, play: bool, seek_ms: u32) -> Result<(), String> {
        self.load_ordered(id, items, start, play, seek_ms, None)
    }

    pub fn load_ordered(&mut self, id: &str, items: Vec<Item>, start: usize, play: bool, seek_ms: u32, shuffle: Option<bool>) -> Result<(), String> {
        let m = self.master_of(id);
        if play && self.server.bedtime_now(&m) && let Some(Item::Track(track)) = items.get(start)
            && let Some((album, _)) = self.lib().book_of_track(*track)
        {
            return self.cmd_bedtime(id, album, None).map(|_| ());
        }
        let (items, start) = self.without_explicit(&m, items, Some(start))?;
        // A kept queue isn't replaced: the new things go on the end, and
        // start playing only if nothing is.
        if let Some(p) = self.players.get(&m)
            && p.prefs.keep_queue
            && !p.queue.is_empty()
        {
            let playing = p.mode == Mode::Play;
            let (first, n) = self.enqueue(id, items, Placement::After)?;
            if play && !playing && n > 0 && self.players[&m].shuffle == 0 {
                return self.start_item(&m, first + start.min(n - 1), seek_ms);
            }
            return Ok(());
        }
        self.replace_queue_at(id, items, start, play, seek_ms, shuffle)
    }

    pub(super) fn replace_queue(&mut self, id: &str, items: Vec<Item>, start: usize, play: bool) -> Result<(), String> {
        self.replace_queue_at(id, items, start, play, 0, None)
    }

    fn replace_queue_at(&mut self, id: &str, items: Vec<Item>, start: usize, play: bool, seek_ms: u32, shuffle: Option<bool>) -> Result<(), String> {
        let m = self.master_of(id);
        // Every replacement goes through here, so every one can be undone
        // (unless it brings in the very same queue).
        if self.players.get(&m).is_some_and(|p| p.queue.canonical() != items.as_slice()) {
            self.snapshot_queue(&m, "replaced");
        }
        if let Some(p) = self.players.get_mut(&m) {
            p.prefs.borrowed_queue = false;
        }
        if self.players.get(&m).is_some_and(|p| p.mode == Mode::Play) {
            self.book_save(&m);
        }
        let members = self.group(&m);
        if members.iter().any(|member| self.players[member].bedtime_volume_active) {
            self.stop_group(&m);
        }
        for member in members {
            self.end_bedtime(&member);
        }
        self.server.prepare_lyrics(&items);
        // A new queue takes the DJ and protect choices of whoever started it.
        let listener = self.server.listener_prefs(&m);
        let protect = listener.as_ref().and_then(|l| l.new_queue_protected);
        if let Some(keep) = protect {
            self.server.state.lock().players.entry(m.clone()).or_default().keep_queue = keep;
        }
        let Some(p) = self.players.get_mut(&m) else { return Err("unknown player".into()) };
        p.prefs.queue_dj = listener.and_then(|l| l.new_queue_dj);
        if let Some(keep) = protect {
            p.prefs.keep_queue = keep;
        }
        p.queue = Queue::from_items(items);
        if let Some(on) = shuffle { p.shuffle = u8::from(on); }
        if p.shuffle > 0 {
            p.queue.set_shuffle(true, if shuffle == Some(true) { None } else { Some(start) });
        }
        let start = if p.shuffle > 0 { 0 } else { start };
        p.index = start;
        p.cur = None;
        p.next = None;
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "load"]);
        if play && !self.players[&m].queue.is_empty() {
            return self.start_item(&m, start, seek_ms);
        }
        Ok(())
    }

    /// Baby mode keeps explicit songs out of the queue rather than queueing
    /// them and skipping them later. Explicit songs among others are left
    /// out (moving `start` to match); asking for an explicit song itself, or
    /// for nothing but explicit songs, is refused.
    fn without_explicit(&self, id: &str, items: Vec<Item>, start: Option<usize>) -> Result<(Vec<Item>, usize), String> {
        let start = start.unwrap_or(0);
        if !self.baby_mode(id) {
            return Ok((items, start));
        }
        let ids: Vec<TrackId> = items.iter().filter_map(|i| match i { Item::Track(t) => Some(*t), _ => None }).collect();
        let explicit: HashSet<TrackId> = self.lib().tracks_info(&ids).into_iter()
            .filter(|t| t.explicit()).map(|t| t.id).collect();
        if explicit.is_empty() {
            return Ok((items, start));
        }
        let is_explicit = |i: &Item| matches!(i, Item::Track(t) if explicit.contains(t));
        if items.get(start).is_some_and(is_explicit) || items.iter().all(is_explicit) {
            return Err(if self.player_baby_mode(id) { BABY_MODE_REFUSAL } else { "You've chosen to leave out explicit songs" }.into());
        }
        let start = items[..start.min(items.len())].iter().filter(|i| !is_explicit(i)).count();
        Ok((items.into_iter().filter(|i| !is_explicit(i)).collect(), start))
    }

    pub fn queue_add(&mut self, id: &str, items: Vec<Item>) -> Result<usize, String> {
        self.enqueue(id, items, Placement::Add).map(|(_, n)| n)
    }

    pub fn queue_insert(&mut self, id: &str, items: Vec<Item>) -> Result<usize, String> {
        self.enqueue(id, items, Placement::Next).map(|(_, n)| n)
    }

    fn shift_positions(&mut self, m: &str, f: impl Fn(usize) -> Option<usize>) {
        let p = self.players.get_mut(m).unwrap();
        let len = p.queue.len();
        p.index = f(p.index).unwrap_or(p.index).min(len.saturating_sub(1));
        if let Some(c) = p.cur.as_mut()
            && let Some(np) = f(c.pos) {
                c.pos = np;
            }
        if let Some(n) = p.next.as_mut() {
            match f(n.pos) {
                Some(np) => n.pos = np,
                None => p.next = None,
            }
        }
    }

    /// A stale stream already on the wire is handled at track-start.
    fn drop_stale_next(&mut self, m: &str) {
        let p = &self.players[m];
        let (Some(c), Some(n)) = (&p.cur, &p.next) else { return };
        if n.pos == c.pos + 1 || p.repeat == 1 {
            return;
        }
        self.players.get_mut(m).unwrap().next = None;
    }

    pub fn queue_delete(&mut self, id: &str, pos: usize) {
        let m = self.master_of(id);
        let Some(p) = self.players.get_mut(&m) else { return };
        if p.mode == Mode::Play && p.cur.as_ref().is_some_and(|c| c.pos == pos) {
            self.book_save(&m);
        }
        let p = self.players.get_mut(&m).unwrap();
        let suggested = p.queue.role(pos) == Role::Auto;
        let Some(removed) = p.queue.remove(pos) else { return };
        if let Item::Track(t) = removed && suggested {
            p.queue.rejected.push(t);
            if p.queue.rejected.len()>64 {p.queue.rejected.remove(0);}
        }
        p.dj_last_attempt = None;
        p.dj_trimmed = Some(Instant::now());
        let was_current = p.cur.as_ref().map(|c| c.pos == pos).unwrap_or(false) && p.mode != Mode::Stop;
        if was_current {
            p.cur = None;
        }
        let paused = p.mode == Mode::Pause;
        if pos == p.index { self.finish_pending(&m, pos); }
        self.shift_positions(&m, |q| if q == pos { None } else if q > pos { Some(q - 1) } else { Some(q) });
        self.drop_stale_next(&m);
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "delete"]);
        if was_current {
            let len = self.players[&m].queue.len();
            if pos < len {
                let _ = self.start_item_in_mode(&m, pos, 0, paused);
            } else {
                self.stop_group(&m);
            }
        }
    }

    pub fn queue_move(&mut self, id: &str, from: usize, to: usize) {
        let m = self.master_of(id);
        let Some(p) = self.players.get_mut(&m) else { return };
        if from >= p.queue.len() || to >= p.queue.len() {
            return;
        }
        let pending = p.queue.context.pending;
        let index = p.index;
        let first = p.queue.upcoming(index);
        if from == to { return; }
        if p.queue.role(from) == Role::Source || p.queue.role(to) == Role::Source {
            p.queue.context.key.clear();
        }
        if to >= first && (pending || from != index) && p.queue.role(from) != p.queue.role(to) {
            p.queue.set_role(from, p.queue.role(to));
        }
        p.queue.move_item(from, to);
        self.shift_positions(&m, |q| {
            Some(if q == from {
                to
            } else if from < to && q > from && q <= to {
                q - 1
            } else if to < from && q >= to && q < from {
                q + 1
            } else {
                q
            })
        });
        if pending { self.players.get_mut(&m).unwrap().index = index; }
        self.drop_stale_next(&m);
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "move", &from.to_string(), &to.to_string()]);
    }

    pub fn queue_clear(&mut self, id: &str) {
        let m = self.master_of(id);
        self.snapshot_queue(&m, "cleared");
        self.cmd_stop(id);
        if let Some(p) = self.players.get_mut(&m) {
            p.queue.clear();
            p.prefs.queue_dj = None;
            p.index = 0;
        }
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "clear"]);
    }

    pub fn queue_index(&self, id: &str) -> usize {
        self.players.get(&self.master_of(id)).map_or(0, |p| p.cur.as_ref().map_or(p.index, |cur| cur.pos))
    }

    pub fn restore_saved_queue(&mut self, id: &str, items: Vec<Item>) -> Result<(), String> {
        self.check_power_on(id)?;
        let master = self.master_of(id);
        let members = self.group(&master);
        for item in &items {
            self.item_allowed(item, &members).map_err(|denial| denial.message())?;
        }
        self.cmd_stop(id);
        self.cmd_shuffle(id, Some(0));
        self.replace_queue(id, items, 0, false)
    }

    pub fn queue_track_ids(&self, id: &str) -> Vec<TrackId> {
        self.players.get(&self.master_of(id)).into_iter().flat_map(|p| p.queue.iter()).filter_map(|item| {
            match item {
                Item::Track(id) => Some(*id),
                Item::Url { .. } => None,
            }
        }).collect()
    }

    /// Take songs that have just turned out to be explicit out of the queue of
    /// every player that may not play them (baby mode or a parental profile).
    pub fn pull_from_restricted(&mut self, ids: &[TrackId]) {
        let masters: HashSet<String> = self.players.keys().map(|id| self.master_of(id)).collect();
        for m in masters {
            let queued: HashSet<TrackId> = self.queue_track_ids(&m).into_iter().filter(|t| ids.contains(t)).collect();
            if queued.is_empty() {
                continue;
            }
            let baby = self.baby_mode(&m);
            let views: Vec<_> = self.group(&m).iter().filter_map(|id| self.server.view_for_player(id)).collect();
            let blocked: HashSet<TrackId> = queued.into_iter()
                .filter(|t| baby || views.iter().any(|v| !v.tracks.get(*t))).collect();
            if blocked.is_empty() {
                continue;
            }
            let n = self.queue_delete_where(&m, |item| matches!(item, Item::Track(id) if blocked.contains(id)));
            tracing::info!("{m}: took {n} newly explicit song(s) out of the queue");
            for member in self.group(&m) {
                self.notify(&member, &["playlist", "delete"]);
            }
        }
    }

    /// Remove queue items matching a predicate (e.g. every track from an album).
    pub fn queue_delete_where(&mut self, id: &str, pred: impl Fn(&Item) -> bool) -> usize {
        let m = self.master_of(id);
        let Some(p) = self.players.get(&m) else { return 0 };
        let current = p.cur.as_ref().filter(|cur| pred(&cur.item)).map(|cur| cur.pos);
        let mode = p.mode;
        let playing = mode != Mode::Stop;
        let staged_removed = p.next.as_ref().is_some_and(|next| pred(&next.item)
            && self.group(&m).iter().any(|id| self.players[id].tr.sent.contains(&next.seq)));
        let resume = if staged_removed && playing && current.is_none() {
            p.cur.as_ref().map(|cur| (cur.pos, self.elapsed_ms(&m)))
        } else { None };
        if current.is_some() && playing {
            self.book_save(&m);
        }
        let p = self.players.get_mut(&m).unwrap();
        let removed = p.queue.retain(|item| !pred(item));
        if removed.is_empty() {
            return 0;
        }
        p.dj_last_attempt = None;
        p.dj_trimmed = Some(Instant::now());
        if current.is_some() {
            p.cur = None;
        }
        let shifted = |pos| {
            let before = removed.partition_point(|removed_pos| *removed_pos < pos);
            (pos - before, removed.get(before) == Some(&pos))
        };
        let index = shifted(p.index).0;
        self.shift_positions(&m, |pos| {
            let (new_pos, was_removed) = shifted(pos);
            (!was_removed).then_some(new_pos)
        });
        let len = self.players[&m].queue.len();
        self.players.get_mut(&m).unwrap().index = index.min(len.saturating_sub(1));
        self.finish_pending(&m, index);
        self.drop_stale_next(&m);
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "delete"]);
        if let Some(current) = current.filter(|_| playing) {
            let next = shifted(current).0;
            if next < len {
                if self.start_item(&m, next, 0).is_ok() && mode == Mode::Pause {
                    self.cmd_pause(&m, Some(true));
                }
            } else {
                self.stop_group(&m);
            }
        } else if let Some((pos, elapsed)) = resume
            && self.start_item(&m, shifted(pos).0, elapsed).is_ok() && mode == Mode::Pause
        {
            self.cmd_pause(&m, Some(true));
        }
        removed.len()
    }
}

/// Resolve a remote URL: follow playlists (.pls/.m3u) and detect the format.
fn drop_null_artwork(meta: &mut Value) {
    if let Some(fields) = meta.as_object_mut()
        && fields.get("artwork_url").is_some_and(Value::is_null)
    {
        fields.remove("artwork_url");
    }
}

async fn resolve_remote_url(url: &str, restricted: Option<(&reqwest::Client, &crate::plugins::Plugin)>) -> Result<(String, StrmFormat), String> {
    let default;
    let client = if let Some((client, _)) = restricted { client } else {
        default = crate::outbound::client()
            .timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
        &default
    };
    let mut url = url.to_string();
    for _ in 0..3 {
        let parsed = crate::outbound::url(&url)?;
        if restricted.is_some_and(|(_, plugin)| !plugin.stream_allowed(parsed.as_str())) {
            return Err("Playlist destination outside plugin permissions".into());
        }
        // Probe HLS as well: the hostname must pass the public DNS policy
        // before handing the URL to an external decoder.
        let resp = client.get(parsed).send().await.map_err(|e| e.to_string())?;
        let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        let final_url = resp.url().clone();
        let lower = final_url.path().to_ascii_lowercase();
        if lower.ends_with(".m3u8") || lower.ends_with(".mpd") {
            return Ok((final_url.into(), StrmFormat::auto(b'f')));
        }
        if !(ct.contains("scpls") || ct.contains("mpegurl") || ct.contains("text") || lower.ends_with(".pls") || lower.ends_with(".m3u")) {
            return Ok((final_url.into(), crate::stream::remote_format(&ct).unwrap_or_else(|| StrmFormat::auto(b'm'))));
        }
        let bytes = crate::outbound::bounded(resp, 2 << 20).await?;
        let body = String::from_utf8_lossy(&bytes);
        if body.contains("#EXT-X-") {
            return Ok((final_url.into(), StrmFormat::auto(b'f')));
        }
        let next = body
            .lines()
            .map(|l| l.trim())
            .find_map(|l| {
                if l.starts_with("http") {
                    Some(l.to_string())
                } else {
                    l.split_once('=').filter(|(k, _)| k.to_ascii_lowercase().starts_with("file")).map(|(_, v)| v.trim().to_string())
                }
            })
            .ok_or("empty playlist")?;
        url = next;
    }
    Err("too many playlist redirects".into())
}

/// Keep `value` for stream `seq`, replacing what an earlier send of the same
/// stream left, and only the last few streams.
fn remember<T>(list: &mut VecDeque<(u32, T)>, seq: u32, value: T) {
    list.retain(|(s, _)| *s != seq);
    list.push_back((seq, value));
    while list.len() > 4 {
        list.pop_front();
    }
}

#[cfg(test)]
mod remember_tests {
    use super::*;

    #[test]
    fn a_rejoin_replaces_the_stream_it_sent_before() {
        let mut plans = VecDeque::new();
        remember(&mut plans, 7, 0);
        remember(&mut plans, 8, 0);
        // Re-joined part-way through stream 8: it must be served from there.
        remember(&mut plans, 8, 55_806);
        assert_eq!(plans.iter().find(|(s, _)| *s == 8).map(|(_, o)| *o), Some(55_806));
        assert_eq!(plans.len(), 2);
        for seq in 9..20 {
            remember(&mut plans, seq, 0);
        }
        assert_eq!(plans.iter().map(|(s, _)| *s).collect::<Vec<_>>(), [16, 17, 18, 19]);
    }
}

#[cfg(test)]
mod timer_tests {
    use super::*;

    #[test]
    fn timers_survive_a_round_trip_through_wall_time() {
        let at = Instant::now() + Duration::from_secs(900);
        let back = timer_from_wall(Some(timer_to_wall(at))).unwrap();
        let left = back.saturating_duration_since(Instant::now()).as_secs();
        assert!((898..=900).contains(&left), "{left}");
        // Ran out while the server was down: due at once.
        let wall = chrono::Utc::now().timestamp_millis();
        assert!(timer_from_wall(Some(wall - 60_000)).unwrap() <= Instant::now());
        // Long gone: dropped.
        assert!(timer_from_wall(Some(wall - 13 * 60 * 60 * 1000)).is_none());
        assert!(timer_from_wall(None).is_none());
    }
}
