//! Shared server context.

use crate::config::Config;
use crate::core::{Core, CoreMsg};
use crate::library::query::View;
use crate::library::scan::ScanProgress;
use crate::library::{Kind, Library, SharedLibrary, TrackId};
use crate::parental::Profile;
use crate::state::Persisted;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::{broadcast, mpsc, oneshot};

/// An LMS-style notification, e.g. `["playlist", "newsong", "Title", "3"]`.
#[derive(Clone, Debug)]
pub struct Event {
    pub player: Option<String>,
    pub cmd: Vec<String>,
}

pub struct Server {
    pub cfg: Config,
    pub uuid: String,
    pub lib: SharedLibrary,
    pub state: Mutex<Persisted>,
    dirty: AtomicBool,
    core_tx: mpsc::UnboundedSender<CoreMsg>,
    pub events: broadcast::Sender<Event>,
    pub scan: Arc<ScanProgress>,
    pub intake: crate::intake::Queue,
    pub plugins: crate::plugins::Catalogue,
    views: Mutex<HashMap<String, Arc<View>>>,
    pub start: Instant,
    rescan_pending: Mutex<Option<bool>>,
    /// Recently seen API/CLI clients, for the household settings page.
    pub callers: Mutex<VecDeque<crate::access::Seen>>,
    pub songboard_write: tokio::sync::Mutex<()>,
    /// Songs just added to a queue that need lyrics looked up (see `prepare_lyrics`).
    lyrics_prep: mpsc::UnboundedSender<TrackId>,
    lyrics_prep_rx: Mutex<Option<mpsc::UnboundedReceiver<TrackId>>>,
}

impl Server {
    pub fn new(cfg: Config) -> (Arc<Server>, mpsc::UnboundedReceiver<CoreMsg>) {
        let _ = std::fs::create_dir_all(&cfg.data_dir);
        let db_path = cfg.data_dir.join("trill.db");
        let lib = match Library::open(&db_path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cannot open database {}: {e}", db_path.display());
                std::process::exit(1);
            }
        };
        let state = Persisted::load(&lib.db);
        let plugins = crate::plugins::Catalogue::load(&lib.db, &cfg.data_dir, cfg.lyrics.fetch);
        let c = lib.counts(Kind::Music);
        tracing::info!("library: {} tracks, {} albums, {} audiobooks", c.tracks, c.albums, c.books);
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(256);
        let (lyrics_prep, lyrics_prep_rx) = mpsc::unbounded_channel();
        let s = Arc::new(Server {
            uuid: cfg.uuid.clone().filter(|u| !u.trim().is_empty()).map(|u| u.trim().to_string()).unwrap_or_else(|| state.uuid.clone()),
            cfg,
            lib: Arc::new(lib),
            state: Mutex::new(state),
            dirty: AtomicBool::new(false),
            core_tx: tx,
            events,
            scan: Arc::new(ScanProgress::default()),
            intake: crate::intake::Queue::default(),
            plugins,
            views: Mutex::new(HashMap::new()),
            start: Instant::now(),
            rescan_pending: Mutex::new(None),
            callers: Mutex::new(VecDeque::new()),
            songboard_write: tokio::sync::Mutex::new(()),
            lyrics_prep,
            lyrics_prep_rx: Mutex::new(Some(lyrics_prep_rx)),
        });
        (s, rx)
    }

    /// Look up lyrics for songs just added to a queue that have none yet, so
    /// their words can mark them explicit before they play. Only the first
    /// few of a big add: the rest are checked when someone views them.
    pub fn prepare_lyrics(&self, items: &[crate::queue::Item]) {
        if !self.plugins.can_provide("lyrics") {
            return;
        }
        for item in items.iter().take(50) {
            if let crate::queue::Item::Track(id) = item {
                let _ = self.lyrics_prep.send(*id);
            }
        }
    }

    /// Fetch queued songs' lyrics one at a time, gently.
    pub async fn run_lyrics_prep(self: Arc<Self>) {
        let Some(mut rx) = self.lyrics_prep_rx.lock().take() else { return };
        while let Some(id) = rx.recv().await {
            let Some(t) = self.lib.track(id) else { continue };
            if t.kind != Kind::Music || t.lyrics {
                continue;
            }
            let lib = self.lib.clone();
            if let Err(e) = tokio::spawn(async move { lib.lyrics(id, true).await }).await {
                tracing::warn!("lyrics lookup for track {id} failed: {e}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
    }

    pub fn core(&self, msg: CoreMsg) {
        let _ = self.core_tx.send(msg);
    }

    /// Run a closure on the core actor and await its result. Work that
    /// holds the core up (and with it every player's timing) is logged with
    /// where it came from.
    #[track_caller]
    pub fn call<R: Send + 'static, F: FnOnce(&mut Core) -> R + Send + 'static>(&self, f: F) -> impl Future<Output = R> + use<R, F> {
        let (tx, rx) = oneshot::channel();
        let from = std::panic::Location::caller();
        self.core(CoreMsg::Call(Box::new(move |c| {
            let started = std::time::Instant::now();
            let result = f(c);
            let took = started.elapsed();
            if took > std::time::Duration::from_millis(25) {
                tracing::debug!(target: "trill::slow", "core busy {} ms for {}:{}", took.as_millis(), from.file(), from.line());
            }
            let _ = tx.send(result);
        })));
        async move { rx.await.expect("core actor stopped") }
    }

    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    pub fn ms_at(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.start).as_millis() as u64
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn save_state_if_dirty(&self) {
        if self.dirty.swap(false, Ordering::Relaxed) {
            let st = self.state.lock().clone();
            if let Err(e) = st.save(&self.lib.db) {
                tracing::error!("saving state: {e}");
            }
        }
    }

    pub fn emit(&self, player: Option<&str>, cmd: &[&str]) {
        let _ = self.events.send(Event { player: player.map(|s| s.to_string()), cmd: cmd.iter().map(|s| s.to_string()).collect() });
    }

    /// The rule set a player follows: its own, else that of the child
    /// listening on it (or who usually does), so a child's rules follow
    /// them onto their players.
    pub fn profile_for_player(&self, mac: &str) -> Option<(String, Profile)> {
        let (own, listener, assigned) = {
            let st = self.state.lock();
            let p = st.players.get(mac)?;
            (p.profile.clone(), p.listener, p.assumed_user)
        };
        let name = own.or_else(|| {
            listener.into_iter().chain(assigned.filter(|id| Some(*id) != listener)).find_map(|id| {
                let user = crate::users::get(&self.lib.db, id)?;
                (user.role == crate::users::Role::Child).then_some(user.profile).flatten()
            })
        })?;
        let st = self.state.lock();
        let p = st.profiles.get(&name)?.clone();
        Some((name, p))
    }

    pub fn book_age_for_player(&self, mac: &str) -> Option<u8> {
        let (listener, assigned) = {
            let st = self.state.lock();
            let player = st.players.get(mac)?;
            (player.listener, player.assumed_user)
        };
        let age = |id| {
            let user = crate::users::get(&self.lib.db, id)?;
            if user.role != crate::users::Role::Child { return None; }
            user.book_age.or_else(|| user.profile.is_none().then_some(0))
        };
        assigned.and_then(age).into_iter()
            .chain(listener.filter(|id| Some(*id) != assigned).and_then(age))
            .min()
    }

    fn view_for_profile(&self, name: &str, profile: &Profile, book_age: Option<u8>) -> Option<Arc<View>> {
        let book_age = profile.audiobook_age(book_age);
        if profile.is_unrestricted() && book_age.is_none() {
            return None;
        }
        let key = serde_json::json!([name, book_age]).to_string();
        let mut views = self.views.lock();
        if let Some(v) = views.get(&key)
            && v.generation == self.lib.generation() {
                return Some(v.clone());
            }
        let v = Arc::new(self.lib.build_view(&key, profile, book_age));
        views.insert(key, v.clone());
        Some(v)
    }

    pub fn view_for_profile_name(&self, name: &str, book_age: Option<u8>) -> Option<Arc<View>> {
        let p = self.state.lock().profiles.get(name).cloned().or_else(|| {
            book_age.map(|_| Profile { all_audiobooks: true, ..Default::default() })
        })?;
        self.view_for_profile(name, &p, book_age)
    }

    /// The restricted library view for a player, if it has a parental profile.
    pub fn view_for_player(&self, mac: &str) -> Option<Arc<View>> {
        let age = self.book_age_for_player(mac);
        match self.profile_for_player(mac) {
            Some((name, mut p)) if p.block_explicit && p.adults_allow_explicit && self.adult_in_charge(mac) => {
                p.block_explicit = false;
                self.view_for_profile(&format!("{name}\u{1f}adult"), &p, age)
            }
            Some((name, p)) => self.view_for_profile(&name, &p, age),
            None => self.view_for_profile_name("", age),
        }
    }

    pub fn invalidate_views(&self) {
        self.views.lock().clear();
    }

    /// This machine's host name (for the Host header check).
    pub fn machine_name(&self) -> String {
        std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default()
    }

    pub fn ip_allowed(&self, ip: std::net::IpAddr) -> bool {
        self.cfg.network.ip_allowed(ip)
    }

    /// May this player join? Known players are always admitted unless blocked.
    pub fn admit_player(&self, mac: &str, model: &str, ip: std::net::IpAddr) -> bool {
        let mut st = self.state.lock();
        let known = st.players.contains_key(mac);
        let pending_before = st.security.pending_players.len();
        let ok = st.security.admit_player(mac, model, ip, known);
        let changed = st.security.pending_players.len() != pending_before;
        drop(st);
        if !ok {
            tracing::info!("player {mac} ({model}, {ip}) refused: not approved");
            if changed {
                self.mark_dirty();
                self.emit(None, &["security", "pending", mac]);
            }
        }
        ok
    }

    /// Whose data (audiobook places, podcasts, favourites) a player uses:
    /// its current listener, else its assumed user, else (nobody known) the
    /// player itself, as before people existed.
    pub fn listener_key(&self, player: &str) -> String {
        let st = self.state.lock();
        match st.players.get(player).and_then(|p| p.listener.or(p.assumed_user)) {
            Some(u) => crate::users::user_key(u),
            None => player.to_string(),
        }
    }

    /// Playback is starting on `player`: the signed-in person who started it
    /// is now listening; from an app or the player itself, its assumed user
    /// (or whoever was listening before).
    pub fn set_listener(&self, player: &str, user: Option<i64>) {
        let mut st = self.state.lock();
        let Some(p) = st.players.get_mut(player) else { return };
        let new = user.or(p.assumed_user).or(p.listener);
        if p.listener != new {
            p.listener = new;
            drop(st);
            self.mark_dirty();
        }
    }

    /// Whether a signed-in adult started what's playing on `player`.
    pub fn adult_in_charge(&self, player: &str) -> bool {
        self.state.lock().players.get(player).is_some_and(|p| p.adult_in_charge.is_some())
    }

    pub fn set_adult_in_charge(&self, players: &[String], user: Option<i64>) {
        let mut st = self.state.lock();
        let mut changed = false;
        for id in players {
            if let Some(p) = st.players.get_mut(id)
                && p.adult_in_charge != user
            {
                p.adult_in_charge = user;
                changed = true;
            }
        }
        drop(st);
        if changed {
            self.mark_dirty();
        }
    }

    pub fn ffmpeg(&self) -> Option<PathBuf> {
        self.cfg.ffmpeg.clone()
    }

    /// Kick off a library scan in the background (coalesces concurrent requests).
    pub fn rescan(self: &Arc<Self>, full: bool) {
        if self.cfg.library.music_dirs.is_empty() && self.cfg.library.audiobook_dirs.is_empty() {
            tracing::warn!("no music or audiobook folders configured");
            return;
        }
        {
            let mut pending = self.rescan_pending.lock();
            if self.scan.running.swap(true, Ordering::SeqCst) {
                *pending = Some(pending.unwrap_or(false) || full);
                return;
            }
        }
        let s = self.clone();
        s.emit(None, &["rescan", "start"]);
        let started = chrono::Utc::now().timestamp() - 1;
        tokio::task::spawn_blocking(move || {
            let roots: Vec<(PathBuf, Kind)> = s
                .cfg
                .library.music_dirs
                .iter()
                .map(|d| (d.clone(), Kind::Music))
                .chain(s.cfg.library.audiobook_dirs.iter().map(|d| (d.clone(), Kind::Audiobook)))
                .collect();
            let res = crate::library::scan::scan(&s.lib, &roots, full, s.cfg.library.intake, &s.scan);
            let moved = s.lib.relink_book_progress();
            let ratings = s.lib.relink_book_ratings();
            if ratings > 0 {
                tracing::info!("kept {ratings} age rating(s) or approvals on books that were renamed");
            }
            if moved > 0 {
                tracing::info!("kept your place in {moved} renamed audiobook(s)");
            }
            tracing::info!("scan: {}", res.stats);
            if res.changed {
                s.invalidate_views();
                // Shop ahead: look up lyrics for songs that just arrived.
                if s.plugins.can_provide("lyrics") {
                    let new: Vec<TrackId> = s.lib.db.read(|c| {
                        let mut st = c.prepare("SELECT id FROM tracks WHERE kind = 0 AND lyrics = 0 AND added >= ?1")?;
                        st.query_map([started], |r| r.get(0))?.collect()
                    }).unwrap_or_default();
                    if !new.is_empty() {
                        tracing::info!("looking up lyrics for {} new song(s)", new.len());
                    }
                    for id in new {
                        let _ = s.lyrics_prep.send(id);
                    }
                }
            }
            // Work out which albums lack covers now, so the settings list is quick.
            let n = crate::artfetch::missing(&s.lib).len();
            tracing::debug!("{n} album(s) without artwork");
            crate::mem::trim();
            s.emit(None, &["rescan", "done"]);
            let next = {
                let mut pending = s.rescan_pending.lock();
                s.scan.running.store(false, Ordering::SeqCst);
                pending.take()
            };
            if let Some(full) = next {
                s.rescan(full);
            }
        });
    }
}
