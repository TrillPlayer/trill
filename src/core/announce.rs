//! Announcements on players: when a message plays, and moving players on to
//! it and back.
//!
//! **Music and live radio** play on under the voice. The players fade out
//! over a tenth of a second, and while they're silent change to a stream of
//! the same song from the same place with the voice mixed in
//! (`announce::mix`). They stay on that stream to the song's end, so there's
//! nothing more to change. It is the same queue entry with the same stream
//! number throughout: history, scrobbles, places and timers see one song.
//!
//! **Anything else** (audiobooks, podcasts, paused and idle players, players
//! on slow links) gives way: the voice plays by itself, then what was there
//! comes back as it was. Players switched on for it go off again.
//!
//! A group shares one stream, so a message to one of its players is heard on
//! all of them.
//!
//! **A sound from the soundboard** goes straight to Trill's own players that
//! can play one over their music ([`Core::announce_direct`]). They're sent it
//! whole and nothing else about them changes, so it's heard at once. Other
//! players have a single stream, and get sounds as they do messages.
//!
//! Squeezeboxes and squeezelite get sounds in a stream that is mixed as it
//! plays, so that another can go into it without a new stream.
//!
//! Every message waits its turn behind others for the same players, except
//! that anything cuts off a sound from the soundboard ([`Core::announce_cut`]).
//! [`Core::announce_tick`] sees each one through: whatever happens to the
//! player meanwhile, its volume goes back to where it was.

use super::*;
use crate::announce::{Mix, Voice, mix::Out};

/// How long to wait for a song that is just starting, or a station.
const SETTLE: Duration = Duration::from_secs(8);
const FADE_STEPS: u8 = 4;
const FADE_STEP: Duration = Duration::from_millis(20);
/// How much a player is turned up for a voice unless it's set otherwise: 20
/// is 10 dB, or about twice as loud.
const LOUDER: u8 = 20;
/// How long a player switched on for a sound stays on for another.
const AWAKE: Duration = Duration::from_secs(10);
/// Messages waiting for one player.
const QUEUE: usize = 5;
/// The item standing in while a voice plays by itself.
const ITEM: &str = "trill-input:announcement";

/// Who can send a message to a player that would otherwise be left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Force {
    Nobody,
    Adult,
    Admin,
}

/// Why a player is left out.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Skip {
    pub id: String,
    pub name: String,
    pub reason: String,
    /// The sender can choose to announce there anyway.
    pub can_force: bool,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Report {
    /// The players that will play it.
    pub sent: Vec<String>,
    pub skipped: Vec<Skip>,
}

struct Message {
    id: u64,
    voice: Arc<Voice>,
    title: String,
    /// Players to switch on for it.
    wake: Vec<String>,
}

/// What a voice by itself displaced.
struct Displaced {
    /// `None`: nothing was playing.
    playing: Option<(Playing, Mode)>,
    remote_title: Option<String>,
    radio: Option<crate::plugins::Broadcast>,
    interrupted: Option<(Item, u32)>,
}

enum Stage {
    Waiting,
    Fading { seq: u32 },
    Mixed { seq: u32, mix: Arc<Mix> },
    Alone { seq: u32, mix: Arc<Mix> },
}

struct Active {
    message: Message,
    stage: Stage,
    since: Instant,
    /// Switched on for this.
    woken: Vec<String>,
    /// Turned up for it.
    raised: Vec<String>,
    displaced: Option<Displaced>,
}

/// A sound sent whole to a player.
pub(super) struct Sounding {
    until: Instant,
    /// The player was switched on for it.
    woken: bool,
}

#[derive(Default)]
pub(super) struct Announcer {
    queue: VecDeque<Message>,
    now: Option<Active>,
}

impl Core {
    /// Is a voice playing here by itself?
    pub(super) fn announcing_alone(&self, m: &str) -> bool {
        self.players.get(m).and_then(|p| p.cur.as_ref()).is_some_and(|c| matches!(&c.item, Item::Url { url, .. } if url == ITEM))
    }

    /// Why this player would be left out, and who may announce there anyway.
    fn announce_block(&self, id: &str) -> Option<(String, Force)> {
        let p = &self.players[id];
        if p.conn.is_none() { return Some(("isn't connected".into(), Force::Nobody)); }
        if self.player_time_check(id).is_err() {
            return Some(("is in its off-time".into(), Force::Admin));
        }
        if p.bedtime_end.is_some() {
            return Some(("is playing a bedtime book".into(), Force::Adult));
        }
        if p.sleep_at.is_some() {
            return Some(("has a sleep timer running".into(), Force::Adult));
        }
        None
    }

    /// Is this player reached through the relay? Those are announced to only
    /// when they're chosen.
    fn announce_away(&self, id: &str) -> bool {
        self.players[id].conn.as_ref().is_some_and(|c| crate::remote::device_of(c.ip).is_some())
    }

    /// Every player someone could choose, for the picker.
    pub fn announce_players(&self, may_force: Force) -> Vec<Value> {
        let mut players: Vec<Value> = self.connected_ids().into_iter().filter_map(|id| {
            let block = self.announce_block(&id);
            if block.as_ref().is_some_and(|(_, who)| *who == Force::Nobody) { return None; }
            let p = &self.players[&id];
            let away = self.announce_away(&id);
            // `rule` alone would do, but the app in v0.1.13 shows `note` after "It".
            let note = away.then(|| "is away from home, so “All players” leaves it out".to_string()).into_iter()
                .chain(block.iter().map(|(reason, _)| reason.clone())).collect::<Vec<_>>().join(", and ");
            let others: Vec<&str> = self.active_members(&self.master_of(&id)).iter().filter(|o| **o != id && p.power)
                .map(|o| self.players[o].name.as_str()).collect();
            Some(json!({"id": id, "name": p.name, "on": p.power, "with": others,
                "away": away, "note": (!note.is_empty()).then_some(note),
                "rule": block.as_ref().map(|(reason, _)| reason), "can_force": block.is_some_and(|(_, who)| who <= may_force)}))
        }).collect();
        players.sort_by_cached_key(|p| p["name"].as_str().unwrap_or_default().to_lowercase());
        players
    }

    /// Say `voice` on the chosen players, or with `None` on every player
    /// that is at home and switched on. `force`: how far past the listening rules the
    /// sender has asked to go; `may_force`: how far they could.
    /// `pressed`: when they sent it, as sounds can be ready out of order.
    pub fn announce(&mut self, chosen: Option<Vec<String>>, force: Force, may_force: Force, voice: Arc<Voice>, title: String, pressed: Instant) -> Report {
        let everyone = chosen.is_none();
        let chosen = chosen.unwrap_or_else(|| self.connected_ids().into_iter().filter(|id| self.players[id].power && !self.announce_away(id)).collect());
        let mut report = Report::default();
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for id in chosen {
            if self.players.contains_key(&id) {
                let members = groups.entry(self.master_of(&id)).or_default();
                if !members.contains(&id) { members.push(id); }
            }
        }
        for (m, chosen) in groups {
            let mut hear = self.active_members(&m);
            for id in &chosen {
                if !hear.contains(id) { hear.push(id.clone()); }
            }
            let blocked = hear.iter().filter_map(|id| self.announce_block(id).map(|(reason, who)| (id, reason, who)))
                .filter(|(_, _, who)| *who == Force::Nobody || *who > force)
                .max_by_key(|(_, _, who)| if *who == Force::Nobody { Force::Admin } else { *who });
            let name = |id: &str| self.players[id].name.clone();
            let names: Vec<String> = hear.iter().map(|id| name(id)).collect();
            if let Some((who, reason, needs)) = blocked {
                if everyone && needs == Force::Nobody { continue; }
                let can_force = needs != Force::Nobody && needs <= may_force;
                for id in &chosen {
                    let reason = if id == who { reason.clone() } else { format!("is playing with {}, which {reason}", name(who)) };
                    report.skipped.push(Skip { id: id.clone(), name: name(id), reason, can_force });
                }
                continue;
            }
            if voice.sound {
                let stale = self.pressed.get(&m).is_some_and(|last| *last > pressed);
                if !stale { self.pressed.insert(m.clone(), pressed); }
                if stale || self.announce_direct(&m, &hear, &voice) {
                    report.sent.extend(names);
                    continue;
                }
            }
            self.announce_hush(&hear);
            // Sounds don't wait to be heard one after another.
            let waiting = self.announcing.get_mut(&m).map_or(0, |a| {
                a.queue.retain(|q| !q.voice.sound);
                a.queue.len()
            });
            if waiting >= QUEUE {
                for id in &chosen {
                    report.skipped.push(Skip { id: id.clone(), name: self.players[id].name.clone(), reason: "already has messages waiting".into(), can_force: false });
                }
                continue;
            }
            report.sent.extend(names);
            let wake = chosen.into_iter().filter(|id| !self.players[id].power).collect();
            self.announcements += 1;
            let message = Message { id: self.announcements, voice: voice.clone(), title: title.clone(), wake };
            self.announcing.entry(m.clone()).or_default().queue.push_back(message);
            self.announce_cut(&m);
            self.announce_step(&m);
        }
        report
    }

    /// Send a sound whole to players that can all play it over their music.
    fn announce_direct(&mut self, m: &str, hear: &[String], voice: &Arc<Voice>) -> bool {
        let frames = voice.frames();
        let able = |id: &String| self.players.get(id).is_some_and(|p| p.helo.cap("TrillSounds") == Some("1")
            // Room for all of it, and for what the player needs besides.
            && p.conn.as_ref().is_some_and(|c| c.tx.capacity() > frames.len() + 32));
        if self.announcing.contains_key(m) || !hear.iter().all(|id| able(id) && !self.announce_away(id)) { return false; }
        for id in hear {
            let woken = !self.players[id].power;
            if woken { self.set_power(id, true); }
            // An amplifier that was off takes a moment to come on.
            let lead = if woken { 800 } else { 0 };
            let volume = self.announce_volume(id).unwrap_or_else(|| self.output_volume(id));
            self.send(id, slimproto::sound_head(48_000, voice.samples(48_000).len(), volume, crate::announce::mix::DUCK, lead));
            for frame in frames { self.send(id, frame.clone()); }
            let until = Instant::now() + Duration::from_millis(u64::from(voice.ms) + u64::from(lead));
            let woken = woken || self.sounding.get(id).is_some_and(|s| s.woken);
            self.sounding.insert(id.clone(), Sounding { until, woken });
        }
        tracing::debug!("{m}: a sound over whatever is playing on {} player(s)", hear.len());
        true
    }

    /// Cut off any sound sent whole to these players: a message is coming.
    fn announce_hush(&mut self, ids: &[String]) {
        for id in ids {
            let Some(sounding) = self.sounding.get_mut(id) else { continue };
            sounding.until = Instant::now();
            self.send(id, slimproto::sound_stop());
        }
    }

    /// Forget sounds that have finished, and switch players back off.
    fn sounds_tick(&mut self) {
        let over: Vec<String> = self.sounding.iter()
            .filter(|(id, s)| Instant::now() >= s.until + if s.woken { AWAKE } else { Duration::ZERO } && !self.announcing.contains_key(&self.master_of(id)))
            .map(|(id, _)| id.clone()).collect();
        let woken: Vec<String> = over.iter().filter(|id| self.sounding.remove(*id).is_some_and(|s| s.woken)).cloned().collect();
        let off: Vec<String> = woken.iter().filter(|id| {
            // Someone who has started something on a player we woke wants it on.
            let m = self.master_of(id);
            !(self.players.get(&m).is_some_and(|p| p.mode == Mode::Play) && self.active_members(&m).iter().all(|id| woken.contains(id)))
        }).cloned().collect();
        self.announce_sleep(&off);
    }

    /// If a sound is playing on `m`, or about to, go straight on to the next
    /// message instead.
    fn announce_cut(&mut self, m: &str) {
        let Some(a) = self.announcing.get_mut(m) else { return };
        if a.queue.is_empty() || !a.now.as_ref().is_some_and(|n| n.message.voice.sound) { return; }
        // Into the stream that's playing, if it can go there.
        let cur = self.players.get(m).filter(|p| p.mode == Mode::Play).and_then(|p| p.cur.as_ref()).and_then(|c| c.mix.as_ref());
        if let (Some(now), Some(message)) = (&mut a.now, a.queue.front())
            && message.voice.sound && message.wake.is_empty()
            && let Stage::Mixed { mix, .. } | Stage::Alone { mix, .. } = &now.stage
            && cur.is_some_and(|x| Arc::ptr_eq(x, mix)) && mix.press(message.voice.clone())
        {
            let alone = matches!(now.stage, Stage::Alone { .. });
            now.message = a.queue.pop_front().unwrap();
            if alone {
                let title = now.message.title.clone();
                self.players.get_mut(m).unwrap().remote_title = Some(title.clone());
                self.announce_shown(m, &title);
            }
            return;
        }
        let (Some(mut now), Some(mut message)) = (a.now.take(), a.queue.pop_front()) else { return };
        let playing = self.players.get(m).filter(|p| p.mode == Mode::Play).and_then(|p| p.cur.as_ref());
        match &now.stage {
            Stage::Waiting => return self.announce_next(m, message, now.displaced, now.woken),
            // The fade carries on, by the number it began with.
            Stage::Fading { .. } if message.wake.is_empty() => {
                message.id = now.message.id;
                now.message = message;
                self.announcing.entry(m.into()).or_default().now = Some(now);
                return;
            }
            // The music is already down, so there's nothing to fade.
            Stage::Mixed { seq, mix } if message.wake.is_empty()
                && playing.is_some_and(|c| c.seq == *seq && c.mix.as_ref().is_some_and(|x| Arc::ptr_eq(x, mix))) =>
            {
                let (seq, id) = (*seq, message.id);
                self.announced.push((m.into(), mix.clone()));
                let members = self.active_members(m);
                for gone in now.raised.iter().filter(|id| !members.contains(id)) {
                    self.send_volume(gone, self.output_volume(gone));
                }
                let next = Active { message, stage: Stage::Fading { seq }, since: Instant::now(), woken: now.woken, raised: vec![], displaced: now.displaced };
                self.announcing.entry(m.into()).or_default().now = Some(next);
                return self.announce_swap(m, id);
            }
            _ => {}
        }
        let alone = match &now.stage { Stage::Alone { seq, .. } => Some(*seq), _ => None };
        let a = self.announcing.entry(m.into()).or_default();
        a.queue.push_front(message);
        a.now = Some(now);
        if alone.is_some_and(|seq| self.input_active(m, seq)) { self.announce_ended(m) } else { self.announce_done(m) }
    }

    /// See every message through; four times a second.
    pub(super) fn announce_tick(&mut self) {
        self.sounds_tick();
        let busy: Vec<String> = self.announcing.keys().cloned().collect();
        for m in busy {
            self.announce_step(&m);
        }
        // A recording is kept until its song ends, as the player may fetch
        // the stream again, and no longer.
        let mut spent = std::mem::take(&mut self.announced);
        spent.retain(|(m, mix)| {
            let playing = self.players.get(m).and_then(|p| p.cur.as_ref()).and_then(|c| c.mix.as_ref()).is_some_and(|cur| Arc::ptr_eq(cur, mix));
            if !playing { mix.forget(); }
            playing
        });
        self.announced = spent;
    }

    fn announce_step(&mut self, m: &str) {
        let Some(a) = self.announcing.get_mut(m) else { return };
        let Some(now) = &a.now else {
            let Some(message) = a.queue.pop_front() else {
                self.announcing.remove(m);
                return;
            };
            self.announce_next(m, message, None, vec![]);
            return;
        };
        let since = now.since.elapsed();
        match &now.stage {
            Stage::Waiting => self.announce_begin(m),
            // The timer that steps the fade was lost.
            Stage::Fading { .. } if since > Duration::from_secs(3) => self.announce_wait(m),
            Stage::Fading { .. } => {}
            Stage::Mixed { seq, mix } => {
                let (seq, mix) = (*seq, mix.clone());
                let here = self.players.get(m).and_then(|p| p.cur.as_ref()).is_some_and(|c| c.seq == seq && c.mix.as_ref().is_some_and(|x| Arc::ptr_eq(x, &mix)));
                if !here || self.players[m].mode == Mode::Stop {
                    self.announce_done(m);
                    return;
                }
                let into = self.elapsed_ms(m).saturating_sub(mix.at_ms);
                if mix.quiet_ms().is_some_and(|(from, _)| into >= from + 60) {
                    self.announce_volumes_back(m);
                }
                let paused = self.players[m].mode == Mode::Pause;
                if into >= mix.full_ms() || !paused && since > Duration::from_millis(u64::from(mix.full_ms()) + 20_000) {
                    self.announce_done(m);
                }
            }
            Stage::Alone { seq, mix } => {
                let (seq, limit) = (*seq, Duration::from_millis(u64::from(mix.voice_end_ms()) + 12_000));
                if !self.input_active(m, seq) {
                    // Someone chose something else to play, or stopped it.
                    self.announce_done(m);
                } else if since > limit {
                    tracing::warn!("{m}: the announcement didn't finish; carrying on without it");
                    self.announce_ended(m);
                }
            }
        }
    }

    fn announce_next(&mut self, m: &str, message: Message, displaced: Option<Displaced>, mut woken: Vec<String>) {
        for id in &message.wake {
            if self.players.get(id).is_some_and(|p| !p.power && p.conn.is_some()) {
                // Not cmd_power: an admin may have chosen to go past its rules.
                self.set_power(id, true);
                woken.push(id.clone());
            }
        }
        let active = Active { message, stage: Stage::Waiting, since: Instant::now(), woken, raised: vec![], displaced };
        self.announcing.entry(m.into()).or_default().now = Some(active);
        self.announce_begin(m);
    }

    fn announcement(&mut self, m: &str) -> Option<&mut Active> {
        self.announcing.get_mut(m)?.now.as_mut()
    }

    /// Back to waiting, with the volume as it was.
    fn announce_wait(&mut self, m: &str) {
        for id in self.active_members(m) {
            self.send_volume(&id, self.output_volume(&id));
        }
        if let Some(now) = self.announcement(m) {
            now.stage = Stage::Waiting;
        }
    }

    /// Can the voice go over what's playing, rather than interrupt it?
    fn can_mix(&self, m: &str, cur: &Playing) -> bool {
        if cur.book.is_some() || cur.recorded_listener.is_some() { return false; }
        // A slow connection gets less than the mix would take.
        if self.active_members(m).iter().any(|id| !self.tunnelled(id) && self.low_bandwidth_kbps(id, 900).is_some()) { return false; }
        if let Some(input) = &cur.input {
            return !self.announcing_alone(m) && matches!(input.rate, 44_100 | 48_000);
        }
        match &cur.item {
            Item::Track(t) => self.lib().track(*t).is_some_and(|t| t.kind == crate::library::Kind::Music),
            Item::Url { url, .. } => cur.remote.is_some() && crate::podcasts::episode_id(url).is_none(),
        }
    }

    /// A lone Trill player has its radio compressed. The mix needs it
    /// decoded, so it's fetched again: (stream key, song position it starts at).
    /// `Err`: still on its way.
    fn announce_radio(&self, m: &str, message: u64, cur: &Playing) -> Result<Option<(String, u32)>, ()> {
        let Item::Url { url: source, .. } = &cur.item else { return Ok(None) };
        let lone = self.group(m).len() == 1 && self.players[m].native_session().is_some();
        if !lone || cur.input.is_some() || crate::plugins::tracks::is_track(source) { return Ok(None); }
        if let Some(fresh) = cur.mix.as_ref().and_then(|mix| mix.fresh.clone()) { return Ok(Some(fresh)); }
        let Some((url, _)) = &cur.remote else { return Ok(None) };
        let key = format!("{m}/{}/announce-{message}", cur.seq);
        let on_demand = self.server.plugins.source(source).is_some_and(|plugin| plugin.live_id(source).is_none());
        if crate::shared::warm(&key, url, on_demand) < 1500 { return Err(()); }
        Ok(Some((key, self.elapsed_ms(m))))
    }

    /// Start on the message now, if the player is ready for it.
    fn announce_begin(&mut self, m: &str) {
        let Some(now) = self.announcement(m) else { return };
        let (id, waited) = (now.message.id, now.since.elapsed());
        // The group changed hands, or everyone went.
        let master = self.master_of(m);
        if master != m {
            if let Some(a) = self.announcing.remove(m) {
                let messages = a.now.map(|n| n.message).into_iter().chain(a.queue);
                self.announcing.entry(master).or_default().queue.extend(messages);
            }
            return;
        }
        if self.active_members(m).is_empty() || self.fades.contains_key(m) {
            self.announce_done(m);
            return;
        }
        let p = &self.players[m];
        let playing = p.cur.as_ref().filter(|_| p.mode == Mode::Play).cloned();
        let Some(cur) = playing else { return self.announce_alone(m) };
        let settling = !cur.started || p.sync_wait.is_some() || self.elapsed_reference(m, cur.seq).is_none();
        if settling && waited < SETTLE { return; }
        if !settling && self.can_mix(m, &cur) && self.announce_radio(m, id, &cur).is_err() && waited < SETTLE { return; }
        // Fade out. The last step changes over to the voice.
        let Some(now) = self.announcement(m) else { return };
        now.stage = Stage::Fading { seq: cur.seq };
        now.since = Instant::now();
        let (server, m) = (self.server.clone(), m.to_string());
        tokio::spawn(async move {
            for step in 1..=FADE_STEPS {
                let m = m.clone();
                server.core(CoreMsg::Call(Box::new(move |c| c.announce_fade(&m, id, step))));
                tokio::time::sleep(FADE_STEP).await;
            }
            tokio::time::sleep(FADE_STEP).await;
            server.core(CoreMsg::Call(Box::new(move |c| c.announce_swap(&m, id))));
        });
    }

    /// Is this the fade in progress, on what it began with?
    fn announce_fading(&self, m: &str, message: u64) -> bool {
        let Some(now) = self.announcing.get(m).and_then(|a| a.now.as_ref()).filter(|n| n.message.id == message) else { return false };
        let Stage::Fading { seq } = now.stage else { return false };
        self.players.get(m).is_some_and(|p| p.mode == Mode::Play && p.cur.as_ref().is_some_and(|c| c.seq == seq))
    }

    fn announce_fade(&mut self, m: &str, message: u64, step: u8) {
        if !self.announce_fading(m, message) { return; }
        for id in self.active_members(m) {
            // A Cast or AirPlay speaker takes too long over each change of
            // volume, and some chime at it.
            if self.is_cast(&id) || crate::casting::is_output(&self.players[&id].model) { continue; }
            // Volume is already logarithmic, so even steps are an even fade.
            let left = u32::from(self.output_volume(&id)) * u32::from(FADE_STEPS - step) / u32::from(FADE_STEPS);
            self.send_volume(&id, left as u8);
        }
    }

    fn announce_swap(&mut self, m: &str, message: u64) {
        let Some(now) = self.announcing.get(m).and_then(|a| a.now.as_ref()).filter(|n| n.message.id == message) else { return };
        if !matches!(now.stage, Stage::Fading { .. }) { return; }
        if !self.announce_fading(m, message) {
            // The song changed, or someone paused it, during the fade.
            return self.announce_wait(m);
        }
        let voice = now.message.voice.clone();
        let mut cur = self.players[m].cur.clone().unwrap();
        let fresh = self.announce_radio(m, message, &cur);
        if !cur.started || !self.can_mix(m, &cur) || fresh.is_err() {
            return self.announce_alone(m);
        }
        let at = self.elapsed_ms(m);
        let members = self.active_members(m);
        for id in &members {
            self.send(id, Strm::simple(b'q', 0).encode());
            let p = self.players.get_mut(id).unwrap();
            p.tr.reset_stream();
            // This time the phone needs the server's stream, not its own copy.
            p.tr.local.retain(|seq| *seq != cur.seq);
        }
        // The volume goes back before the new audio, which starts silent. A
        // player that applies volume ahead of a long buffer has dropped that
        // buffer with the old stream, so the fade can't land on the voice.
        let raised = self.announce_volumes(&members);
        let live = voice.sound && self.announce_live(&members);
        let mix = Mix::over(voice, at, !raised.is_empty(), fresh.unwrap_or_default(), live);
        tracing::info!("{m}: announcement over stream {} at {at} ms on {} player(s)", cur.seq, members.len());
        cur.offset_ms = at;
        cur.started_at = Some(Instant::now());
        cur.mix = Some(mix.clone());
        let p = self.players.get_mut(m).unwrap();
        p.cur = Some(cur.clone());
        p.next = None;
        p.sync_wait = None;
        if let Some(now) = self.announcement(m) {
            now.raised = raised;
            now.since = Instant::now();
            now.stage = Stage::Mixed { seq: cur.seq, mix };
        }
        self.launch(m, &cur);
    }

    /// Play the voice by itself, in place of whatever is there.
    fn announce_alone(&mut self, m: &str) {
        let Some(now) = self.announcement(m) else { return };
        let (voice, title, woken, displaced) = (now.message.voice.clone(), now.message.title.clone(), !now.woken.is_empty(), now.displaced.take());
        let displaced = displaced.unwrap_or_else(|| {
            if self.players[m].mode == Mode::Play { self.book_save(m); }
            let at = self.elapsed_ms(m);
            let p = self.players.get_mut(m).unwrap();
            let playing = p.cur.clone().filter(|_| p.mode != Mode::Stop).map(|mut cur| {
                cur.offset_ms = at;
                (cur, p.mode)
            });
            let interrupted = p.interrupted.take();
            // If this is cut short, Play still carries on from here.
            p.interrupted = playing.as_ref().filter(|(cur, _)| cur.input.is_none() && cur.duration_ms > 0)
                .map(|(cur, _)| (cur.item.clone(), at)).or_else(|| interrupted.clone());
            Displaced { playing, remote_title: p.remote_title.take(), radio: p.radio.take(), interrupted }
        });
        let members = self.active_members(m);
        for id in &members {
            self.send(id, Strm::simple(b'q', 0).encode());
            self.players.get_mut(id).unwrap().tr.reset_stream();
        }
        let raised = self.announce_volumes(&members);
        // An amplifier that was off takes a moment to come on.
        let live = voice.sound && self.announce_live(&members);
        let mix = Mix::alone(voice, if woken { 800 } else if live { 20 } else { 100 }, live);
        let pos = self.players[m].cur.as_ref().map_or(self.players[m].index, |c| c.pos);
        let mut cur = self.make_playing(m, pos, Item::Url { url: ITEM.into(), title: title.clone() }, 0);
        let tee = crate::shared::Tee::new();
        tee.finish();
        cur.input = Some(Arc::new(crate::casting::Input { tee, rate: crate::shared::RATE, token: crate::security::random_hex(16), signed_in: true }));
        cur.mix = Some(mix.clone());
        cur.offset_ms = 0;
        // Not a song starting: no history, no scrobble.
        cur.started = true;
        tracing::info!("{m}: announcement by itself on {} player(s)", members.len());
        let p = self.players.get_mut(m).unwrap();
        p.cur = Some(cur.clone());
        p.next = None;
        p.sync_wait = None;
        p.mode = Mode::Play;
        p.remote_title = Some(title.clone());
        if let Some(now) = self.announcement(m) {
            now.displaced = Some(displaced);
            now.raised = raised;
            now.since = Instant::now();
            now.stage = Stage::Alone { seq: cur.seq, mix };
        }
        self.launch(m, &cur);
        self.announce_shown(m, &title);
    }

    /// Do these all start on a stream that comes only as fast as it's heard?
    /// Trill's own players and Cast gather seconds first.
    fn announce_live(&self, members: &[String]) -> bool {
        members.iter().all(|id| {
            let p = &self.players[id];
            p.native_session().is_none() && p.model != "trill-player" && p.model != "ariacast" && p.model != crate::webplayer::MODEL
                && !self.is_cast(id) && !crate::casting::is_output(&p.model) && !self.announce_away(id)
        })
    }

    fn announce_shown(&mut self, m: &str, title: &str) {
        for id in self.group(m) {
            self.notify(&id, &["playlist", "newsong", title, "0"]);
        }
    }

    /// A voice by itself has finished: put back what it displaced.
    pub(super) fn announce_ended(&mut self, m: &str) {
        let Some(mut now) = self.announcing.get_mut(m).and_then(|a| a.now.take()) else { return self.stop_group(m) };
        if let Stage::Alone { mix, .. } = &now.stage { mix.forget(); }
        for id in std::mem::take(&mut now.raised) {
            self.send_volume(&id, self.output_volume(&id));
        }
        // More to say: say it before going back.
        if let Some(message) = self.announcing.get_mut(m).and_then(|a| a.queue.pop_front()) {
            return self.announce_next_alone(m, message, now);
        }
        self.announcing.remove(m);
        let members = self.active_members(m);
        for id in &members {
            self.send(id, Strm::simple(b'q', 0).encode());
            self.players.get_mut(id).unwrap().tr.reset_stream();
        }
        let displaced = now.displaced.take();
        let seq = self.new_seq();
        let p = self.players.get_mut(m).unwrap();
        p.next = None;
        p.sync_wait = None;
        p.cur = None;
        p.mode = Mode::Stop;
        p.remote_title = None;
        let mut back = None;
        if let Some(d) = displaced {
            p.interrupted = d.interrupted;
            p.remote_title = d.remote_title;
            p.radio = d.radio;
            back = d.playing;
        }
        match back {
            // A live session can't be picked up again once its players left.
            Some((mut cur, mode)) if cur.input.as_ref().is_none() => {
                cur.seq = seq;
                cur.mix = None;
                cur.started_at = Some(Instant::now());
                if matches!(cur.item, Item::Url { .. }) {
                    if cur.recorded_listener.is_some() {
                        cur.from_ms = cur.offset_ms;
                    } else if cur.duration_ms == 0 && !matches!(&cur.item, Item::Url { url, .. } if crate::plugins::tracks::is_track(url)) {
                        // Live: join it where it is now.
                        cur.offset_ms = 0;
                    }
                }
                tracing::info!("{m}: carrying on at {} ms after the announcement", cur.offset_ms);
                p.cur = Some(cur.clone());
                p.mode = mode;
                self.launch(m, &cur);
                let title = self.item_title(&cur.item);
                self.announce_shown(m, &title);
            }
            _ => {
                for id in self.group(m) {
                    self.notify(&id, &["playlist", "stop"]);
                }
            }
        }
        self.mark(m);
        self.announce_sleep(&now.woken);
    }

    fn announce_next_alone(&mut self, m: &str, message: Message, before: Active) {
        // Still off the air: `displaced` keeps what to go back to.
        if let Some(p) = self.players.get_mut(m) {
            p.mode = Mode::Stop;
        }
        self.announce_next(m, message, before.displaced, before.woken);
    }

    /// Finished with this message, one way or another; on to the next.
    fn announce_done(&mut self, m: &str) {
        self.announce_volumes_back(m);
        let Some(now) = self.announcing.get_mut(m).and_then(|a| a.now.take()) else { return };
        match now.stage {
            Stage::Mixed { mix, .. } => self.announced.push((m.into(), mix)),
            Stage::Alone { mix, .. } => mix.forget(),
            _ => {}
        }
        // Someone who has started something on a player we woke wants it on.
        let playing = self.players.get(m).is_some_and(|p| p.mode == Mode::Play);
        let alone = self.active_members(m).iter().all(|id| now.woken.contains(id));
        if !(playing && alone) {
            self.announce_sleep(&now.woken);
        }
        self.announce_step(m);
    }

    fn announce_sleep(&mut self, woken: &[String]) {
        for id in woken {
            self.set_power(id, false);
        }
    }

    /// Set each player's volume for the voice; returns those turned up.
    fn announce_volumes(&mut self, members: &[String]) -> Vec<String> {
        let mut raised = vec![];
        for id in members {
            let own = self.output_volume(id);
            let volume = self.announce_volume(id).unwrap_or(own);
            if volume > own { raised.push(id.clone()); }
            self.send_volume(id, volume);
        }
        raised
    }

    fn announce_volumes_back(&mut self, m: &str) {
        for id in self.announcement(m).map(|n| std::mem::take(&mut n.raised)).unwrap_or_default() {
            self.send_volume(&id, self.output_volume(&id));
        }
    }

    /// The volume a player's messages play at, if it's louder than its own.
    fn announce_volume(&self, id: &str) -> Option<u8> {
        let p = self.players.get(id)?;
        if p.muted || p.local_volume() || self.is_cast(id) || crate::casting::is_output(&p.model) || !p.prompt_volume() { return None; }
        let max = self.server.profile_for_player(id).and_then(|(_, p)| p.max_volume).unwrap_or(100);
        let own = self.output_volume(id);
        let wanted = match p.prefs.announce_volume {
            Some(least) => least,
            // Turned right down is meant to be silent.
            None if own == 0 => 0,
            None => own.saturating_add(LOUDER).min(100),
        };
        Some(wanted.min(max).max(own))
    }

    /// What `id` was playing before a voice took over, to carry on after a restart.
    pub(super) fn announce_displaced(&self, id: &str) -> Option<crate::state::Resume> {
        let now = self.announcing.get(id)?.now.as_ref()?;
        let (cur, mode) = now.displaced.as_ref()?.playing.as_ref()?;
        let p = self.players.get(id)?;
        (p.power && p.master.is_none() && p.queue.get(cur.pos) == Some(&cur.item)).then(|| crate::state::Resume {
            index: cur.pos, ms: cur.offset_ms, paused: *mode == Mode::Pause, at: chrono::Utc::now().timestamp_millis(),
        })
    }

    /// Before the server stops: players switched on for a message go off.
    pub(super) fn announce_stop(&mut self) {
        let woken: Vec<String> = self.announcing.values_mut().filter_map(|a| a.now.as_mut()).flat_map(|n| std::mem::take(&mut n.woken))
            .chain(std::mem::take(&mut self.sounding).into_iter().filter(|(_, s)| s.woken).map(|(id, _)| id)).collect();
        self.announce_sleep(&woken);
    }

    /// The stream for a player whose song has an announcement in it.
    pub(super) fn mixed_plan(&self, id: &str, playing: &Playing, mix: &Arc<Mix>) -> Option<(Plan, StrmFormat)> {
        let p = self.players.get(id)?;
        let start_ms = playing.offset_ms.saturating_sub(mix.at_ms);
        // A player waits for so many bytes before it starts, and a short
        // message compressed can be fewer than that in all.
        let short = self.is_announcement(playing) && p.native_session().is_none();
        let flac = !mix.live && !short && p.caps.has("flc") && p.model != crate::webplayer::MODEL && !crate::casting::is_output(&p.model)
            && !(self.server.cfg.sync.squeezebox_pcm && p.hardware_network() && self.active_members(&self.master_of(id)).len() > 1);
        let mut song = 1.0;
        let file = |path: std::path::PathBuf, info: SourceInfo, sound| {
            let rate = if p.model == "ariacast" { 48_000 }
                else if p.model == crate::webplayer::MODEL || crate::casting::is_output(&p.model) || info.sample_rate.is_multiple_of(44_100) || p.caps.max_rate < 48_000 { 44_100 }
                else { 48_000 };
            (Plan::Pcm { path, seek_ms: playing.offset_ms, out_rate: rate, bits: 16, channels: 2, sound, flac: false }, rate)
        };
        let base = match &playing.item {
            _ if self.is_announcement(playing) => None,
            _ if let Some(input) = &playing.input => {
                let start = u64::from(playing.offset_ms) * u64::from(input.rate) / 1000 * 4;
                Some((Plan::Live { input: Arc::downgrade(input), start, rate: input.rate }, input.rate))
            }
            Item::Track(t) => {
                let track = self.lib().track(*t)?;
                let gain = self.replay_gain_param(id, *t);
                if gain > 0 { song = gain as f32 / 65_536.0; }
                let info = SourceInfo { format: track.format, sample_rate: track.sample_rate, bits: track.bits, channels: track.channels };
                let sound = p.prefs.sound_all.then(|| crate::stream::sound(p.prefs.soften, p.prefs.even_out, p.prefs.balance)).flatten();
                Some(file(track.path.clone(), info, sound))
            }
            Item::Url { url: source, .. } if crate::plugins::tracks::is_track(source) => {
                let path = std::path::PathBuf::from(&playing.remote.as_ref()?.0);
                let info = crate::plugins::tracks::source_info(&path);
                Some(file(path, info, None))
            }
            Item::Url { url: source, .. } => {
                let (key, start) = match &mix.fresh {
                    Some((key, from)) => (key.clone(), playing.offset_ms.saturating_sub(*from)),
                    None => (format!("{}/{}", self.master_of(id), playing.seq), playing.offset_ms.saturating_sub(playing.from_ms)),
                };
                let on_demand = self.server.plugins.source(source).is_some_and(|plugin| plugin.live_id(source).is_none());
                let url = playing.remote.as_ref()?.0.clone();
                Some((Plan::Shared { key, url, start: crate::shared::offset_for_ms(start), from_ms: 0, on_demand, carry: None }, crate::shared::RATE))
            }
        };
        let (base, rate) = base.map_or((None, if p.model == "ariacast" { 48_000 } else { 44_100 }), |(plan, rate)| (Some(Box::new(plan)), rate));
        let (out, fmt) = if self.tunnelled(id) {
            // As its music goes: a phone may be on mobile data.
            let kbps = self.low_bandwidth_kbps(id, 192).unwrap_or(192).max(64);
            (Out::Aac(kbps * 1000), StrmFormat::auto(b'a'))
        } else if flac { (Out::Flac, StrmFormat::auto(b'f')) } else { (Out::Pcm, StrmFormat::pcm(rate, 16, 2)) };
        let token = playing.input.as_ref().map(|i| i.token.clone());
        Some((Plan::Mixed { mix: mix.clone(), base, start_ms, rate, song, out, token }, fmt))
    }

    fn is_announcement(&self, playing: &Playing) -> bool {
        matches!(&playing.item, Item::Url { url, .. } if url == ITEM)
    }
}

impl PlayerRt {
    /// Does a change of volume take effect at once? Trill players before
    /// 0.1.11 put it on audio that is still seconds from being heard.
    fn prompt_volume(&self) -> bool {
        if self.model != "trill-player" { return true; }
        let mut parts = self.firmware.split(['.', '-']).map(|n| n.parse::<u32>().unwrap_or(0));
        let mut next = || parts.next().unwrap_or(0);
        (next(), next(), next()) >= (0, 1, 11)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "02:00:00:00:00:0a";
    const B: &str = "02:00:00:00:00:0b";

    struct Fixture(Arc<Server>, BTreeMap<&'static str, mpsc::Receiver<Bytes>>);
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0.cfg.data_dir); }
    }

    impl Fixture {
        async fn new() -> Fixture {
            let mut cfg = crate::config::Config::default();
            cfg.data_dir = std::env::temp_dir().join(format!("trill-announce-core-{}", crate::security::random_hex(8)));
            let (server, rx) = Server::new(cfg);
            tokio::spawn(run(server.clone(), rx));
            let mut players = BTreeMap::new();
            for (n, id) in [A, B].into_iter().enumerate() {
                let (tx, rx) = mpsc::channel(4096);
                let helo = Helo { device_id: 12, mac: id.into(), caps: vec!["flc".into(), "mp3".into(), "pcm".into()], ..Default::default() };
                server.call(move |c| c.on_connect(helo, n as u64 + 1, tx, "127.0.0.1".parse().unwrap())).await;
                players.insert(id, rx);
            }
            Fixture(server, players)
        }

        /// Have `id` playing `url` at `ms`; as a podcast if `recorded`.
        async fn play(&mut self, id: &'static str, recorded: bool, ms: u32) -> u32 {
            let seq = self.0.call(move |c| {
                let item = Item::Url { title: "Show".into(), url: "http://127.0.0.1:9/show.mp3".into() };
                let mut cur = c.make_playing(id, 0, item.clone(), 0);
                cur.remote = Some(("http://127.0.0.1:9/show.mp3".into(), StrmFormat::auto(b'm')));
                cur.started = true;
                cur.started_at = Some(Instant::now());
                if recorded { cur.recorded_listener = Some("u:1".into()); cur.duration_ms = 600_000; }
                let seq = cur.seq;
                let p = c.players.get_mut(id).unwrap();
                p.queue.append(vec![item]);
                p.mode = Mode::Play;
                p.volume = 40;
                // At its own volume, unless a test says otherwise.
                p.prefs.announce_volume.get_or_insert(1);
                p.cur = Some(cur);
                p.tr.sent.push_back(seq);
                p.tr.playing_seq = Some(seq);
                p.tr.elapsed_ms = ms;
                p.tr.stat_at = Instant::now();
                seq
            }).await;
            self.heard(id);
            seq
        }

        /// Press a sound for A; `ago`: the press took that long to arrive.
        async fn press(&self, ms: u32, ago: u64) -> Report {
            self.0.call(move |c| c.announce(Some(vec![A.into()]), Force::Nobody, Force::Nobody, Voice::tone(ms, true), "x".into(), Instant::now() - Duration::from_millis(ago))).await
        }

        async fn announce(&self, players: Option<Vec<&str>>, force: Force) -> Report {
            let players = players.map(|p| p.into_iter().map(String::from).collect());
            self.0.call(move |c| c.announce(players, force, Force::Admin, Voice::test(1000), "Announcement from Ada".into(), Instant::now())).await
        }

        /// The commands sent to a player since last asked: `v40` for a
        /// volume, `q`, `s` and so on for stream commands.
        fn heard(&mut self, id: &str) -> Vec<String> {
            let mut out = vec![];
            while let Ok(f) = self.1.get_mut(id).unwrap().try_recv() {
                match &f[2..6] {
                    b"audg" => out.push(format!("v{}", (u32::from_be_bytes(f[6..10].try_into().unwrap()) * 100).div_ceil(128))),
                    b"strm" if f[6] != b't' => out.push((f[6] as char).to_string()),
                    b"trls" if f[6] != b'd' => out.push(format!("sound {}", f[6] as char)),
                    b"aude" => out.push(format!("power{}", f[6])),
                    _ => {}
                }
            }
            out
        }

        async fn stat(&self, id: &'static str, event: &'static [u8; 4], elapsed_ms: u32) {
            self.0.call(move |c| c.on_stat(id, Stat { event: *event, elapsed_ms, jiffies: fastrand::u32(..), ..Default::default() }, Instant::now())).await;
        }

        async fn until(&self, what: &str, mut check: impl FnMut(&Core) -> bool + Send + Clone + 'static) {
            for _ in 0..200 {
                let mut check = check.clone();
                if self.0.call(move |c| check(c)).await { return; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let _ = &mut check;
            panic!("never: {what}");
        }
    }

    #[tokio::test]
    async fn music_ducks_and_nothing_else_changes() {
        let mut f = Fixture::new().await;
        let seq = f.play(A, false, 30_000).await;
        assert_eq!(f.announce(Some(vec![A]), Force::Nobody).await.sent.len(), 1);
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        let heard = f.heard(A);
        // Down to nothing, then the volume is back before the new stream.
        let stop = heard.iter().position(|s| s == "q").unwrap();
        assert_eq!(heard[stop - 1], "v0", "{heard:?}");
        assert!(heard[..stop].iter().all(|s| s.starts_with('v')));
        assert_eq!(heard[stop + 1..], ["v40", "s"]);
        let (offset, same, plan) = f.0.call(move |c| {
            let cur = c.players[A].cur.as_ref().unwrap();
            (cur.offset_ms, cur.seq == seq && cur.started && cur.input.is_none(), c.plan_for(A, seq).unwrap())
        }).await;
        assert!(same, "still the same play of the same item");
        assert!((30_050..31_500).contains(&offset), "{offset}");
        assert!(matches!(plan, Plan::Mixed { start_ms: 0, rate: 44_100, out: Out::Flac, token: None, .. }));
        // It reports where it is from there.
        f.stat(A, b"STMs", 0).await;
        assert!(f.0.call(|c| c.elapsed_ms(A)).await - offset < 200);
        // When the music is back, the message is finished with, but its song
        // may still be fetched again, until something else plays.
        f.stat(A, b"STMt", 4_000).await;
        f.until("finished", |c| c.announcing.is_empty()).await;
        let mix = f.0.call(|c| c.players[A].cur.as_ref().unwrap().mix.clone().unwrap()).await;
        assert!(!mix.forgotten());
        f.0.call(|c| c.cmd_stop(A)).await;
        f.until("forgotten", |c| c.announced.is_empty()).await;
        assert!(mix.forgotten());
    }

    #[tokio::test]
    async fn sounds_go_whole_to_players_that_can_play_them_over_music() {
        let mut f = Fixture::new().await;
        f.0.call(|c| c.players.get_mut(A).unwrap().helo.caps_kv.push(("TrillSounds".into(), "1".into()))).await;
        let seq = f.play(A, false, 30_000).await;
        // Mashed: each goes at once, and nothing happens to the music.
        for _ in 0..3 { assert_eq!(f.press(5_000, 0).await.sent.len(), 1); }
        assert_eq!(f.heard(A), ["sound s"; 3]);
        // One that was pressed earlier but took longer to get ready is left out.
        f.press(5_000, 500).await;
        assert!(f.heard(A).is_empty());
        assert!(f.0.call(move |c| c.announcing.is_empty() && c.players[A].cur.as_ref().is_some_and(|c| c.seq == seq && c.mix.is_none())).await);
        // A message cuts it off and goes the usual way; a sound waits behind it.
        f.announce(Some(vec![A]), Force::Nobody).await;
        assert_eq!(f.heard(A)[0], "sound q");
        f.press(500, 0).await;
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        assert!(!f.heard(A).contains(&"sound s".to_string()));
    }

    #[tokio::test]
    async fn a_player_woken_for_sounds_goes_off_after_them() {
        let mut f = Fixture::new().await;
        f.0.call(|c| {
            c.players.get_mut(A).unwrap().helo.caps_kv.push(("TrillSounds".into(), "1".into()));
            c.players.get_mut(A).unwrap().power = false;
        }).await;
        f.heard(A);
        f.press(50, 0).await;
        assert_eq!(f.heard(A), ["power1", "sound s"]);
        f.press(50, 0).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(f.heard(A), ["sound s"], "it stays on for another");
        f.0.call(|c| c.sounding.get_mut(A).unwrap().until -= AWAKE).await;
        f.until("off", |c| !c.players[A].power && c.sounding.is_empty()).await;
        // Unless something else was started on it.
        f.press(50, 0).await;
        f.play(A, false, 1_000).await;
        f.0.call(|c| c.sounding.get_mut(A).unwrap().until -= AWAKE * 2).await;
        f.until("done", |c| c.sounding.is_empty()).await;
        assert!(f.0.call(|c| c.players[A].power).await);
    }

    #[tokio::test]
    async fn a_group_changes_together() {
        let mut f = Fixture::new().await;
        f.0.call(|c| c.cmd_sync(B, A).unwrap()).await;
        f.play(A, false, 5_000).await;
        let report = f.announce(Some(vec![B]), Force::Nobody).await;
        assert_eq!(report.sent.len(), 2, "everyone in the group hears it");
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        // B is turned up, as players are unless they're set otherwise.
        for (id, volume) in [(A, "v40"), (B, "v60")] {
            let heard = f.heard(id);
            assert_eq!(heard.iter().rev().take(3).rev().collect::<Vec<_>>(), ["q", volume, "s"], "{heard:?}");
        }
        assert!(f.0.call(|c| c.players[A].sync_wait.is_some()).await, "they wait to start together");
    }

    #[tokio::test]
    async fn spoken_audio_waits_and_carries_on() {
        let mut f = Fixture::new().await;
        f.play(A, true, 90_000).await;
        f.announce(Some(vec![A]), Force::Nobody).await;
        f.until("alone", |c| c.announcing_alone(A)).await;
        assert!(f.0.call(|c| c.playback_place(A).unwrap().ms >= 90_000).await, "a restart now would carry on with it");
        assert!(matches!(f.0.call(|c| c.players[A].plans.back().unwrap().1.clone()).await, Plan::Mixed { base: None, token: Some(_), .. }));
        f.stat(A, b"STMs", 0).await;
        f.stat(A, b"STMu", 1_200).await;
        let (mode, cur, title) = f.0.call(|c| { let p = &c.players[A]; (p.mode, p.cur.clone().unwrap(), p.remote_title.clone()) }).await;
        assert_eq!(mode, Mode::Play);
        assert_eq!(title, None);
        assert!((90_000..91_500).contains(&cur.offset_ms) && cur.from_ms == cur.offset_ms && cur.input.is_none() && cur.mix.is_none());
        assert_eq!(f.heard(A).last().unwrap(), "s");
        assert!(f.0.call(|c| c.announcing.is_empty()).await);
    }

    #[tokio::test]
    async fn a_player_that_was_off_goes_off_again() {
        let mut f = Fixture::new().await;
        f.0.call(|c| c.set_power(A, false)).await;
        f.heard(A);
        // "All players" leaves it be; choosing it wakes it.
        assert_eq!(f.announce(None, Force::Nobody).await.sent.len(), 1);
        assert!(!f.0.call(|c| c.players[A].power).await);
        f.announce(Some(vec![A]), Force::Nobody).await;
        f.announce(Some(vec![A]), Force::Nobody).await;
        for last in [false, true] {
            assert!(f.0.call(|c| c.players[A].power && c.announcing_alone(A)).await);
            f.stat(A, b"STMs", 0).await;
            f.stat(A, b"STMu", 1_200).await;
            assert_eq!(f.0.call(|c| c.players[A].power).await, !last, "it stays on for the second message");
        }
        assert_eq!(f.0.call(|c| c.players[A].mode).await, Mode::Stop);
        assert!(f.heard(A).contains(&"power0".into()));
    }

    #[tokio::test]
    async fn pausing_or_choosing_something_else_wins() {
        let mut f = Fixture::new().await;
        f.0.call(|c| c.players.get_mut(A).unwrap().prefs.announce_volume = Some(70)).await;
        f.play(A, true, 1_000).await;
        f.announce(Some(vec![A]), Force::Nobody).await;
        f.until("alone", |c| c.announcing_alone(A)).await;
        assert!(f.heard(A).contains(&"v70".into()));
        f.0.call(|c| c.cmd_stop(A)).await;
        f.until("given up", |c| c.announcing.is_empty()).await;
        assert_eq!(f.0.call(|c| c.players[A].mode).await, Mode::Stop);
        assert_eq!(f.heard(A).last().unwrap(), "v40");
        assert!(f.0.call(|c| c.players[A].interrupted.is_some()).await, "Play still knows the place");
    }

    #[tokio::test]
    async fn volume_goes_up_for_the_voice_and_back() {
        let mut f = Fixture::new().await;
        f.0.call(|c| c.players.get_mut(A).unwrap().prefs.announce_volume = Some(70)).await;
        f.play(A, false, 1_000).await;
        f.announce(Some(vec![A]), Force::Nobody).await;
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        assert_eq!(f.heard(A).iter().rev().take(2).rev().collect::<Vec<_>>(), ["v70", "s"]);
        f.stat(A, b"STMs", 0).await;
        f.stat(A, b"STMt", 1_900).await;
        f.until("back", |c| c.announcing[A].now.as_ref().is_some_and(|n| n.raised.is_empty())).await;
        assert_eq!(f.heard(A), ["v40"]);
        let (quiet, louder) = f.0.call(|c| {
            c.players.get_mut(A).unwrap().muted = true;
            let muted = c.announce_volume(A);
            let p = c.players.get_mut(A).unwrap();
            p.muted = false;
            p.volume = 90;
            (muted, c.announce_volume(A))
        }).await;
        assert_eq!((quiet, louder), (None, Some(90)), "muted stays muted, and a loud player isn't turned down");
        let unset = f.0.call(|c| [40, 90, 0].map(|own| {
            let p = c.players.get_mut(A).unwrap();
            (p.volume, p.prefs.announce_volume) = (own, None);
            c.announce_volume(A)
        })).await;
        assert_eq!(unset, [Some(60), Some(100), Some(0)], "louder than the player, unless it's silent");
    }

    #[tokio::test]
    async fn a_sound_gives_way_to_whatever_is_next() {
        let mut f = Fixture::new().await;
        let send = async |f: &Fixture, ms: u32, sound: bool| {
            f.0.call(move |c| c.announce(Some(vec![A.into()]), Force::Nobody, Force::Nobody, Voice::tone(ms, sound), "x".into(), Instant::now())).await
        };
        let ends = |c: &mut Core| c.players[A].cur.as_ref().and_then(|c| c.mix.as_ref()).map(|m| m.voice_end_ms());
        f.play(A, false, 5_000).await;
        // One still fading in is replaced, and nothing is played twice.
        send(&f, 1_000, true).await;
        send(&f, 2_000, true).await;
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        let lead = f.0.call(ends).await.unwrap() - 2_000;
        f.heard(A);
        // Another goes into the stream that's playing.
        send(&f, 3_000, true).await;
        assert_eq!(f.0.call(ends).await, Some(3_000 + lead));
        assert!(f.heard(A).is_empty());
        // A message cuts off a sound too...
        send(&f, 4_000, false).await;
        assert_eq!(f.0.call(ends).await, Some(4_000 + lead));
        // ...but nothing cuts off a message. Only the last sound waits for it.
        for ms in [500, 600, 700] { assert_eq!(send(&f, ms, true).await.sent.len(), 1); }
        assert_eq!(f.0.call(ends).await, Some(4_000 + lead));
        assert_eq!(f.0.call(|c| c.announcing[A].queue.iter().map(|q| q.voice.ms).collect::<Vec<_>>()).await, [700]);
    }

    #[tokio::test]
    async fn sounds_by_themselves_give_way_and_then_the_book_carries_on() {
        let mut f = Fixture::new().await;
        f.play(A, true, 90_000).await;
        let send = async |f: &Fixture, ms: u32| {
            f.0.call(move |c| c.announce(Some(vec![A.into()]), Force::Nobody, Force::Nobody, Voice::tone(ms, true), "x".into(), Instant::now())).await
        };
        send(&f, 1_000).await;
        f.until("alone", |c| c.announcing_alone(A)).await;
        send(&f, 2_000).await;
        let ms = f.0.call(|c| c.players[A].cur.as_ref().unwrap().mix.as_ref().unwrap().voice_end_ms()).await;
        assert!((2_000..2_500).contains(&ms), "{ms}");
        assert!(f.0.call(|c| c.playback_place(A).unwrap().ms >= 90_000).await, "the book is still what comes back");
        f.stat(A, b"STMs", 0).await;
        f.stat(A, b"STMu", 2_200).await;
        f.until("the book", |c| !c.announcing_alone(A) && c.players[A].mode == Mode::Play).await;
        assert!(f.0.call(|c| c.elapsed_ms(A) >= 90_000).await);
    }

    #[tokio::test]
    async fn sleeping_players_are_left_alone() {
        let mut f = Fixture::new().await;
        f.play(A, false, 1_000).await;
        f.0.call(|c| c.players.get_mut(A).unwrap().bedtime_end = Some(Instant::now() + Duration::from_secs(900))).await;
        let report = f.announce(None, Force::Nobody).await;
        assert_eq!((report.sent.len(), report.skipped.len()), (1, 1));
        assert!(report.skipped[0].can_force && report.skipped[0].reason.contains("bedtime"));
        assert_eq!(f.announce(Some(vec![A]), Force::Adult).await.sent.len(), 1);
        // An off-time takes an admin.
        f.0.call(|c| {
            c.players.get_mut(B).unwrap().bedtime_end = None;
            c.server.state.lock().players.entry(B.into()).or_default().bedtime_off_until = Some(chrono::Utc::now().timestamp() + 600);
        }).await;
        let asked = f.0.call(|c| c.announce(Some(vec![B.into()]), Force::Adult, Force::Adult, Voice::test(100), "x".into(), Instant::now())).await;
        assert!(asked.sent.is_empty() && !asked.skipped[0].can_force);
        f.stat(B, b"STMs", 0).await;
        f.stat(B, b"STMu", 1_200).await;
        assert_eq!(f.announce(Some(vec![B]), Force::Admin).await.sent.len(), 1);
        f.until("past the rules", |c| c.announcing_alone(B)).await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        assert!(f.0.call(|c| c.announcing_alone(B)).await, "the rules don't cut it off");
    }

    #[tokio::test]
    async fn too_many_messages_wait() {
        let f = Fixture::new().await;
        for _ in 0..=QUEUE { assert_eq!(f.announce(Some(vec![A]), Force::Nobody).await.sent.len(), 1); }
        let report = f.announce(Some(vec![A]), Force::Admin).await;
        assert!(report.sent.is_empty() && !report.skipped[0].can_force);
    }

    /// Bring A back through the relay.
    async fn away(f: &mut Fixture) {
        let (tx, rx) = mpsc::channel(4096);
        let caps = ["flc", "mp3", "aac", "pcm"].map(String::from).to_vec();
        let helo = Helo { device_id: 12, mac: A.into(), caps, ..Default::default() };
        f.0.call(move |c| c.on_connect(helo, 9, tx, "127.77.0.3".parse().unwrap())).await;
        f.1.insert(A, rx);
    }

    #[tokio::test]
    async fn away_from_home_only_when_chosen() {
        let mut f = Fixture::new().await;
        away(&mut f).await;
        let listed = f.0.call(|c| c.announce_players(Force::Adult)).await;
        let of = |id| listed.iter().find(|p| p["id"] == id).unwrap();
        assert!(of(A)["away"] == true && of(A)["note"].as_str().unwrap().contains("All players"));
        assert!(of(B)["away"] == false && of(B)["note"].is_null());
        let everyone = f.announce(None, Force::Admin).await;
        assert_eq!((everyone.sent.len(), everyone.skipped.len()), (1, 0));
        assert!(!f.0.call(|c| c.announcing.contains_key(A)).await);

        let seq = f.play(A, false, 30_000).await;
        // Its own copy of the song was playing; the mix has to come from here.
        f.0.call(move |c| {
            let p = c.players.get_mut(A).unwrap();
            p.tr.local.push_back(seq);
            // And its connection is a slow one.
            p.prefs.network_mode = 2;
        }).await;
        assert_eq!(f.announce(Some(vec![A]), Force::Nobody).await.sent.len(), 1);
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        let (plan, local) = f.0.call(move |c| (c.plan_for(A, seq).unwrap(), c.players[A].tr.local.contains(&seq))).await;
        assert!(!local);
        assert!(matches!(plan, Plan::Mixed { base: Some(_), out: Out::Aac(64_000..=192_000), .. }), "{plan:?}");
        // The rules still hold there.
        f.0.call(|c| c.players.get_mut(A).unwrap().sleep_at = Some(Instant::now() + Duration::from_secs(60))).await;
        assert_eq!(f.announce(Some(vec![A]), Force::Nobody).await.skipped.len(), 1);
    }

    #[tokio::test]
    async fn volume_survives_a_dropped_link() {
        let mut f = Fixture::new().await;
        away(&mut f).await;
        f.0.call(|c| c.players.get_mut(A).unwrap().prefs.announce_volume = Some(70)).await;
        f.play(A, false, 1_000).await;
        f.announce(Some(vec![A]), Force::Nobody).await;
        f.until("mixed", |c| c.players[A].cur.as_ref().is_some_and(|c| c.mix.is_some())).await;
        f.0.call(|c| c.on_disconnect(A, 9, "gone")).await;
        away(&mut f).await;
        assert!(f.heard(A).contains(&"v40".into()), "told its own volume as it comes back");
        assert_eq!(f.0.call(|c| c.players[A].volume).await, 40);
    }
}
