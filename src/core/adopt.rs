//! Carrying on with what a player is already playing when this server
//! starts (or its link to the streamer comes back) while the streamer kept
//! the player going. See `crate::streamer`.
//!
//! Every second the core sends the streamer a note on each player it
//! reaches through it: what is playing and what follows, which streams the
//! player was sent, where each one started. When a server process meets the
//! player again through the streamer, it takes that note back, with the
//! streams registered for the player and whatever the player reported in
//! between, and continues from there: no stop, no new stream, no seek.

use super::*;
use serde::{Deserialize, Serialize};

/// What the streamer hands back with a player it kept going.
pub struct Adoption {
    /// The last note (`Note` as JSON).
    pub meta: Option<String>,
    pub plans: Vec<(u32, Plan)>,
    /// Its reports while no server was connected, oldest first.
    pub missed: Vec<(ClientMsg, Instant)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(super) struct Note {
    mode: String,
    cur: Option<PlayingNote>,
    next: Option<PlayingNote>,
    sent: Vec<u32>,
    playing_seq: Option<u32>,
    decoded_seq: Option<u32>,
    offsets: Vec<(u32, u32)>,
    paused: bool,
    ready: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct PlayingNote {
    seq: u32,
    pos: usize,
    item: Item,
    offset_ms: u32,
    duration_ms: u32,
    started: bool,
    book: Option<(u32, u64)>,
    from_ms: u32,
    remote: Option<(String, StrmFormat)>,
}

impl PlayingNote {
    fn of(p: &Playing) -> Self {
        PlayingNote {
            seq: p.seq, pos: p.pos, item: p.item.clone(), offset_ms: p.offset_ms, duration_ms: p.duration_ms,
            started: p.started, book: p.book, from_ms: p.from_ms, remote: p.remote.clone(),
        }
    }

    fn playing(self, now: Instant) -> Playing {
        Playing {
            input: None, mix: None, seq: self.seq, pos: self.pos, item: self.item, offset_ms: self.offset_ms,
            duration_ms: self.duration_ms, started: self.started, started_at: self.started.then_some(now),
            remote: self.remote, book: self.book, from_ms: self.from_ms, album_listener: None,
            recorded_listener: None, recorded_saved_position_ms: self.offset_ms, scrobble: None,
        }
    }
}

fn mode_of(s: &str) -> Mode {
    match s {
        "play" => Mode::Play,
        "pause" => Mode::Pause,
        _ => Mode::Stop,
    }
}

impl Core {
    /// The note on a player, or `None` when what it plays can't be carried
    /// on by another process (a live input, an internet stream this server
    /// fetches itself).
    pub(super) fn note(&self, id: &str) -> Option<Note> {
        let p = self.players.get(id)?;
        let carried = |seq: &u32| p.plans.iter().find(|(s, _)| s == seq).is_none_or(|(_, plan)| plan.portable());
        if !p.tr.sent.iter().all(carried) || p.cur.as_ref().is_some_and(|c| c.input.is_some()) {
            return None;
        }
        Some(Note {
            mode: p.mode.as_str().into(),
            cur: p.cur.as_ref().map(PlayingNote::of),
            next: p.next.as_ref().map(PlayingNote::of),
            sent: p.tr.sent.iter().copied().collect(),
            playing_seq: p.tr.playing_seq,
            decoded_seq: p.tr.decoded_seq,
            offsets: p.tr.offsets.iter().copied().collect(),
            paused: p.tr.paused,
            ready: p.tr.ready,
        })
    }

    /// Send the streamer the note on each player it carries (only changes go).
    pub fn note_for_streamer(&self) {
        for (id, p) in &self.players {
            if p.conn.as_ref().is_some_and(|c| c.streamer) {
                let note = serde_json::to_string(&self.note(id)).unwrap_or_else(|_| "null".into());
                crate::streamer::link::meta(id, note);
            }
        }
    }

    /// The streamer restarted, so its players' connections are gone; they
    /// come back as new ones. Note where each was, to carry on when it's
    /// back, as after a server restart.
    pub fn streamer_restarted(&mut self) {
        let ids: Vec<String> = self.players.iter().filter(|(_, p)| p.conn.as_ref().is_some_and(|c| c.streamer)).map(|(id, _)| id.clone()).collect();
        for id in &ids {
            let place = self.playback_place(id);
            if let Some(place) = &place {
                tracing::info!("{id}: the streamer restarted; will carry on from item {} at {} ms", place.index, place.ms);
            }
            let solo = self.group(id).len() == 1 && self.master_of(id) == *id;
            let p = self.players.get_mut(id).unwrap();
            p.prefs.resume = place;
            p.conn = None;
            p.tr.reset_stream();
            if solo || p.master.is_none() {
                p.mode = Mode::Stop;
                p.cur = None;
                p.next = None;
            }
            self.mark(id);
            self.notify(id, &["client", "disconnect"]);
        }
    }

    /// A player reached through the streamer. With `adopt`, the streamer
    /// kept it going while this server was away.
    pub fn on_streamer_connect(&mut self, helo: Helo, conn_id: u64, tx: mpsc::Sender<Bytes>, ip: IpAddr, adopt: Option<Adoption>) {
        let mac = helo.mac.clone();
        // The link came back to the same server process: only the
        // connection changes.
        if adopt.is_some() && let Some(p) = self.players.get_mut(&mac) && let Some(conn) = p.conn.as_mut().filter(|c| c.streamer) {
            conn.id = conn_id;
            conn.tx = tx;
            conn.ip = ip;
            tracing::info!("{mac}: back through the streamer");
            for (msg, at) in adopt.into_iter().flat_map(|a| a.missed) {
                self.on_slim(&mac, msg, at);
            }
            return;
        }
        let note = adopt.as_ref().and_then(|a| a.meta.as_deref()).and_then(|m| serde_json::from_str::<Option<Note>>(m).ok()).flatten();
        let known = self.players.contains_key(&mac);
        let adopting = note.is_some() && !known;
        let mut helo = helo;
        if adopting {
            // Its outputs are on: don't switch them on again (a pop).
            helo.reconnect = true;
        }
        self.connect_player(helo, conn_id, tx, ip, adopting);
        let Some(p) = self.players.get_mut(&mac) else { return };
        if let Some(conn) = p.conn.as_mut() {
            conn.streamer = true;
        }
        // Back after the streamer restarted (see `streamer_restarted`).
        if known && !adopting && let Some(place) = p.prefs.resume.take() {
            self.mark(&mac);
            self.resume_after_restart(&mac, place);
            return;
        }
        let Some(adopt) = adopt else { return };
        let Some(note) = note.filter(|_| adopting) else {
            if adopt.meta.is_some() {
                tracing::info!("{mac}: nothing to carry on through the streamer");
            }
            return;
        };
        let valid = |c: &Option<PlayingNote>| c.as_ref().is_none_or(|c| p.queue.get(c.pos) == Some(&c.item));
        if !valid(&note.cur) || !valid(&note.next) || p.master.is_some() && note.cur.is_some() {
            tracing::warn!("{mac}: the queue changed under what it was playing; starting it again");
            p.mode = Mode::Stop;
            if p.power {
                self.send(&mac, Strm::simple(b'q', 0).encode());
            }
            if let Some(place) = self.players.get_mut(&mac).unwrap().prefs.resume.take() {
                self.resume_after_restart(&mac, place);
            }
            return;
        }
        let now = Instant::now();
        let top = note.sent.iter().copied().chain(note.cur.iter().chain(&note.next).map(|c| c.seq)).max().unwrap_or(0);
        p.mode = mode_of(&note.mode);
        p.cur = note.cur.map(|c| c.playing(now));
        p.next = note.next.map(|c| c.playing(now));
        if let Some(cur) = &p.cur {
            p.index = cur.pos;
        }
        p.tr.sent = note.sent.into_iter().collect();
        p.tr.playing_seq = note.playing_seq;
        p.tr.decoded_seq = note.decoded_seq;
        p.tr.offsets = note.offsets.into_iter().collect();
        p.tr.paused = note.paused;
        p.tr.ready = note.ready;
        p.plans = adopt.plans.into_iter().collect();
        p.idle_since = None;
        let place = p.prefs.resume.take();
        if place.is_some() {
            self.mark(&mac);
        }
        if top > self.seq && top < u32::MAX / 2 {
            self.seq = top;
        }
        let p = &self.players[&mac];
        tracing::info!("{mac}: carried on through the streamer: {} item {:?} (stream {:?}), {} report(s) missed",
            p.mode.as_str(), p.cur.as_ref().map(|c| c.pos), p.tr.playing_seq, adopt.missed.len());
        for (msg, at) in adopt.missed {
            self.on_slim(&mac, msg, at);
        }
        for id in self.group(&mac) {
            self.notify(&id, &["playlist", "newsong"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slimproto::parse_stat;

    fn helo(mac: &str) -> Helo {
        Helo { device_id: 12, mac: mac.into(), caps: vec!["flc".into(), "pcm".into(), "mp3".into()], reconnect: false, ..Default::default() }
    }

    fn stat(event: &[u8; 4], elapsed_ms: u32) -> ClientMsg {
        let mut p = event.to_vec();
        p.resize(53, 0);
        p[43..47].copy_from_slice(&elapsed_ms.to_be_bytes());
        ClientMsg::Stat(parse_stat(&p))
    }

    /// What a fresh server process makes of a player the streamer kept
    /// playing: the same stream, the same place, nothing sent to stop it.
    #[tokio::test]
    async fn a_new_server_carries_on_with_the_playing_stream() {
        let (server, _rx) = crate::server::Server::new(crate::config::Config { data_dir: test_dir("adopt"), ..Default::default() });
        let mut core = Core { server: server.clone(), players: BTreeMap::new(), seq: 5, dirty: HashSet::new(), ir_last: Default::default(), fades: Default::default(), announcing: Default::default(), announced: vec![], announcements: 0, sounding: Default::default(), pressed: Default::default() };
        let mac = "aa:bb:cc:00:00:01";
        let item = Item::Url { url: "http://example.invalid/a.mp3".into(), title: "A".into() };
        // The previous process's player: playing stream 41, 30 s in.
        {
            let mut st = server.state.lock();
            let prefs = st.players.entry(mac.into()).or_default();
            prefs.power = true;
            prefs.queue = vec![crate::state::SavedItem::from_item(&server.lib, &item).unwrap()];
            prefs.resume = Some(crate::state::Resume { index: 0, ms: 30_000, paused: false, at: chrono::Utc::now().timestamp_millis() });
        }
        let note = Note {
            mode: "play".into(),
            cur: Some(PlayingNote { seq: 41, pos: 0, item: item.clone(), offset_ms: 0, duration_ms: 180_000, started: true, book: None, from_ms: 0, remote: Some(("http://example.invalid/a.mp3".into(), StrmFormat::auto(b'm'))) }),
            next: None,
            sent: vec![41],
            playing_seq: Some(41),
            decoded_seq: None,
            offsets: vec![(41, 0)],
            paused: false,
            ready: true,
        };
        let plan = Plan::Direct { path: "/m/a.mp3".into(), mime: "audio/mpeg".into() };
        let (tx, mut out) = mpsc::channel(64);
        let adopt = Adoption {
            meta: Some(serde_json::to_string(&Some(note)).unwrap()),
            plans: vec![(41, plan)],
            missed: vec![(stat(b"STMt", 31_000), Instant::now())],
        };
        core.on_streamer_connect(helo(mac), 1 << 48, tx, "127.0.0.1".parse().unwrap(), Some(adopt));
        let p = &core.players[mac];
        assert_eq!(p.mode, Mode::Play);
        assert_eq!(p.cur.as_ref().map(|c| c.seq), Some(41));
        assert_eq!(p.tr.playing_seq, Some(41));
        assert!(p.prefs.resume.is_none(), "the saved place must not start it again");
        assert!(p.conn.as_ref().unwrap().streamer);
        assert!(core.seq >= 41);
        assert!((30_900..32_000).contains(&core.elapsed_ms(mac)), "{}", core.elapsed_ms(mac));
        // Nothing that stops, restarts or seeks the player.
        while let Ok(frame) = out.try_recv() {
            if &frame[2..6] == b"strm" {
                assert!(!matches!(frame[6], b'q' | b's' | b'f'), "sent strm {}", frame[6] as char);
            }
        }
    }

    #[tokio::test]
    async fn a_note_says_when_a_stream_cannot_be_carried() {
        let (server, _rx) = crate::server::Server::new(crate::config::Config { data_dir: test_dir("note"), ..Default::default() });
        let mut core = Core { server, players: BTreeMap::new(), seq: 5, dirty: HashSet::new(), ir_last: Default::default(), fades: Default::default(), announcing: Default::default(), announced: vec![], announcements: 0, sounding: Default::default(), pressed: Default::default() };
        let mac = "aa:bb:cc:00:00:02";
        let (tx, _out) = mpsc::channel(64);
        core.on_connect(helo(mac), 1, tx, "127.0.0.1".parse().unwrap());
        let p = core.players.get_mut(mac).unwrap();
        p.tr.sent.push_back(9);
        p.plans.push_back((9, Plan::Shared { key: "k".into(), url: "u".into(), start: 0, from_ms: 0, on_demand: false, carry: None }));
        assert!(core.note(mac).is_none());
        let p = core.players.get_mut(mac).unwrap();
        p.plans.clear();
        p.plans.push_back((9, Plan::FlacFrom { path: "/m/a.flac".into(), header_end: 1, offset: 2 }));
        assert_eq!(core.note(mac).unwrap().sent, vec![9]);
    }

    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("trill-test-{name}-{}-{}", std::process::id(), fastrand::u32(..)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
