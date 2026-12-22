//! Keeping synced players locked together.
//!
//! Feedback we get from players:
//! * Every STAT carries the player's own clock (`jiffies`, ms) and its exact
//!   play position (`elapsed_ms`) at that moment.
//! * In reply to `strm t` they echo our timestamp, which gives round-trip time.
//!
//! From that:
//! 1. **Clock mapping** per player (player jiffies -> server time). Echo
//!    replies with the lowest recent round-trip win; players that don't echo
//!    fall back to arrival times (max-filtered, like LMS).
//! 2. Each fresh STAT gives an **apparent start time** for the current track:
//!    `server_time(jiffies) - position`. Players in lock-step have equal
//!    apparent starts, independent of when they reported.
//! 3. Members are compared with the reference (the group master) using medians
//!    of recent samples. The correction threshold adapts to each player's
//!    measured jitter so noisy players (e.g. Android) aren't "hunted".
//! 4. Corrections are the protocol's two tools: `strm p <ms>` (play silence
//!    for ms, for a player that's ahead) and `strm a <ms>` (skip ahead, for one
//!    that's behind). Each correction is verified; players that ignore them
//!    stop receiving them and are re-joined instead when far out.
//!    Trill's own players also take a small rate adjustment, which closes
//!    ordinary drift inaudibly; a hold or skip is for larger errors. One that
//!    doesn't take effect is given up in favour of the rate.
//! 5. **Rejoin**: a member that isn't playing the group's track (joined late,
//!    powered on, drifted badly) is streamed the current track from the
//!    group's future position and started exactly when the group reaches it,
//!    without interrupting the other rooms.

use super::*;
use steer::Steer;
use std::collections::{HashMap, hash_map::Entry};

mod steer;

const SAMPLES: usize = 7;
const MIN_SAMPLES: usize = 3;
const REJOIN_LEAD_MS: u32 = 2500;

#[derive(Default)]
pub struct Clock {
    echo: VecDeque<(Instant, u32, u32)>,
    /// The best round trip this connection manages, easing up over time.
    floor: f32,
    arrival: VecDeque<(Instant, u32)>,
}

impl Clock {
    pub fn add_echo(&mut self, rtt: u32, offset: u32) {
        self.floor = if self.echo.is_empty() { rtt as f32 } else { (self.floor + 0.02).min(rtt as f32) };
        self.echo.push_back((Instant::now(), rtt, offset));
        if self.echo.len() > 15 {
            self.echo.pop_front();
        }
    }
    pub fn add_arrival(&mut self, offset: u32) {
        self.arrival.push_back((Instant::now(), offset));
        if self.arrival.len() > 30 {
            self.arrival.pop_front();
        }
    }
    fn recent_echo(&self) -> impl Iterator<Item = &(Instant, u32, u32)> {
        self.echo.iter().filter(|e| e.0.elapsed() < Duration::from_secs(30))
    }
    /// player_jiffies = server_ms + offset (wrapping)
    pub fn offset(&self) -> Option<u32> {
        if let Some(e) = self.recent_echo().min_by_key(|e| e.1) {
            return Some(e.2);
        }
        // Arrival-based: the sample with the least network delay has the
        // largest (jiffies - arrival) value.
        let base = self.arrival.back()?.1;
        self.arrival.iter().filter(|a| a.0.elapsed() < Duration::from_secs(60)).map(|a| a.1).max_by_key(|o| o.wrapping_sub(base) as i32)
    }
    pub fn rtt(&self) -> Option<u32> {
        self.recent_echo().map(|e| e.1).min()
    }
    /// How far to trust the clock estimate now, up to 1. Half of any extra
    /// round trip may be error; a few ms are normal.
    fn trust(&self) -> f64 {
        let late = self.rtt().map_or(0.0, |rtt| f64::from(rtt as f32 - self.floor).max(0.0) / 2.0);
        9.0 / (9.0 + late * late)
    }
    pub fn samples(&self) -> usize {
        let e = self.recent_echo().count();
        if e > 0 { e } else { self.arrival.len() / 2 }
    }
    pub fn method(&self) -> &'static str {
        if self.recent_echo().next().is_some() {
            "round-trip"
        } else if !self.arrival.is_empty() {
            "arrival time"
        } else {
            "none yet"
        }
    }
}

/// The most a player that ignores holds and skips is sped up or slowed.
const MAX_TRIM_PPM: f64 = 50_000.0;
/// How long a hold or skip may take to get through a player's audio queue.
const QUEUE_LIMIT: Duration = Duration::from_millis(4500);
/// No audio clock is this far out: a larger figure is a disturbed measurement.
const MAX_CLOCK_PPM: i32 = 2000;

#[derive(Debug, PartialEq)]
enum NativeFix {
    /// Adjust the speed.
    Steer,
    /// Leave the speed as it is until it's clear what's happening.
    Wait,
    Skip(i64),
    Hold(i64),
}

/// How early a player comes in when told to start with a leader, learned from
/// the first few starts: outputs take their own time to get going. Starting a
/// track together and joining one that's playing are learned apart.
#[derive(Default)]
pub struct StartBias(HashMap<(String, bool), i32>);

impl StartBias {
    fn get(&self, leader: &str, joining: bool) -> i32 {
        self.0.get(&(leader.to_string(), joining)).copied().unwrap_or(0)
    }

    /// It came in `early` ms ahead (or behind, if negative), after what was
    /// already allowed for.
    fn learn(&mut self, leader: &str, joining: bool, early: i64) {
        // Further out than this, something else went wrong.
        let Some(early) = i32::try_from(early).ok().filter(|ms| ms.abs() <= 1500) else { return };
        match self.0.entry((leader.to_string(), joining)) {
            Entry::Vacant(e) => { e.insert(early); }
            // Starts vary: later ones move it only part of the way.
            Entry::Occupied(mut e) => *e.get_mut() = (e.get() + early / 2).clamp(-1500, 1500),
        }
    }
}

/// How much later than the player furthest behind each one must resume, given
/// the positions they stopped at: a pause reaches each at its own moment.
fn stagger(positions: &[Option<i64>]) -> Vec<u32> {
    let level = vec![0; positions.len()];
    let Some(known) = positions.iter().copied().collect::<Option<Vec<i64>>>() else { return level };
    let first = known.iter().copied().min().unwrap_or(0);
    // More than a pause accounts for: leave it to drift correction.
    if known.iter().any(|p| p - first > 3000) { return level; }
    known.iter().map(|p| (p - first) as u32).collect()
}

/// Whether a player's audio stood still for much of the time between two
/// reports of (jiffies, elapsed). A Squeezebox being switched off stops
/// seconds before it says so, and the others mustn't wait for it.
pub(super) fn stalled(last: (u32, u32), now: (u32, u32)) -> bool {
    let dt = i64::from(now.0.wrapping_sub(last.0) as i32);
    let played = i64::from(now.1) - i64::from(last.1);
    // Going backwards is a new stream.
    (300..5000).contains(&dt) && (0..dt * 7 / 10).contains(&played)
}

struct Pending {
    err: i64,
    /// Server time (ms) after which samples reflect the correction.
    settle_after: i64,
}

#[derive(Clone, Copy)]
pub(super) struct NativeSample {
    pub seq: u32,
    pub jiffies: u32,
    /// Media position relative to the stream's seek offset.
    pub position_ms: u32,
    /// Device output duration, independent of the media rate adjustment.
    pub output_ms: u32,
    pub flags: u8,
    pub at: Instant,
}

impl NativeSample {
    fn advancing(self) -> bool {
        self.flags == 0
    }
}

#[derive(Default)]
pub struct SyncState {
    samples: VecDeque<i64>,
    samples_seq: u32,
    pending: Option<Pending>,
    fine_ok: Option<bool>,
    fails: u8,
    last_correction: Option<Instant>,
    last_rejoin: Option<Instant>,
    /// Waiting for STMl to start at this server time (ms).
    pub rejoin_at: Option<(u32, Instant)>,
    hist: VecDeque<(i64, i64)>,
    corrections: VecDeque<(i64, i64, &'static str)>,
    last_err: Option<i64>,
    comparison: Option<(Instant, u32, String)>,
    threshold: i64,
    jitter: f64,
    native: Option<NativeSample>,
    drift_anchor: Option<NativeSample>,
    unstable_until: Option<Instant>,
    native_hold_until: Option<Instant>,
    /// Recent errors since the last hold or skip.
    native_errs: VecDeque<i64>,
    /// The error a hold or skip was sent for, and when it must have worked.
    native_try: Option<(i64, Instant)>,
    native_fails: u8,
    /// When the last hold or skip was sent, its length, and whether the
    /// player has said it's under way.
    native_sent: Option<(Instant, Duration, bool)>,
    steer: Steer,
    /// A start still to be timed: whether it joined a playing group.
    starting: Option<bool>,
    native_grouped: bool,
    native_rate_ppm: i32,
    native_sent_seq: Option<u32>,
    pub(super) clock_drift_ppm: Option<i32>,
}

impl SyncState {
    pub fn clear_samples(&mut self) {
        self.samples.clear();
        self.comparison = None;
        self.pending = None;
        self.native = None;
        self.drift_anchor = None;
        self.unstable_until = None;
        self.native_hold_until = None;
        self.native_errs.clear();
        self.native_try = None;
        self.native_sent = None;
        self.starting = None;
        self.steer.restart();
        self.native_sent_seq = None;
    }
    fn observe_native(&mut self, sample: NativeSample) {
        if sample.advancing() && self.native.is_some_and(|last| last.seq == sample.seq
            && last.jiffies == sample.jiffies && last.advancing())
        {
            return;
        }
        let interval = self.native.filter(|last| last.seq == sample.seq && last.advancing())
            .map(|last| (i64::from(sample.jiffies.wrapping_sub(last.jiffies)), i64::from(sample.output_ms) - i64::from(last.output_ms)));
        let continuous = interval.is_some_and(|(dt, played)| {
            (1..=1600).contains(&dt) && (played - dt).abs() <= 75 + dt / 10
        });
        let stalled = interval.is_some_and(|(dt, played)| dt >= 150 && played < dt * 7 / 10);
        if !sample.advancing() || stalled {
            self.drift_anchor = None;
            self.unstable_until = Some(sample.at + Duration::from_millis(1500));
        } else if !continuous || self.drift_anchor.is_none() {
            self.drift_anchor = Some(sample);
        } else if let Some(anchor) = self.drift_anchor {
            let dt = sample.jiffies.wrapping_sub(anchor.jiffies);
            if dt >= 8000 {
                let played = i64::from(sample.output_ms) - i64::from(anchor.output_ms);
                let ppm = ((played - i64::from(dt)) * 1_000_000 / i64::from(dt)) as i32;
                if ppm.abs() <= MAX_CLOCK_PPM {
                    self.clock_drift_ppm = Some(self.clock_drift_ppm.map_or(ppm, |old| (3 * old + ppm) / 4));
                }
                self.drift_anchor = Some(sample);
            }
        }
        self.native = Some(sample);
    }

    /// Choose the correction for one of Trill's own players that is `err` ms
    /// ahead (or behind, if negative).
    fn native_fix(&mut self, err: i64, threshold: i64, recovering: bool, can_skip: bool, at: Instant) -> NativeFix {
        self.native_errs.push_back(err);
        if self.native_errs.len() > 3 {
            self.native_errs.pop_front();
        }
        if recovering {
            self.native_try = None;
        }
        if let Some((was, until)) = self.native_try {
            if err.abs() <= was.abs() / 2 {
                self.native_try = None;
                self.native_fails = 0;
            } else if at < until {
                return NativeFix::Wait;
            } else {
                self.native_try = None;
                self.native_fails = self.native_fails.saturating_add(1);
            }
        }
        let hard = threshold.max(if recovering { 35 } else { 60 });
        // One late report mustn't cause an audible jump.
        let steady = self.native_errs.len() == 3
            && self.native_errs.iter().all(|e| e.abs() > hard && e.signum() == err.signum());
        let size = if recovering { err } else { median(self.native_errs.make_contiguous()) };
        let allowed = self.native_fails < 2 && (err > 0 || can_skip);
        if err.abs() > hard && allowed {
            if !recovering && !steady {
                return NativeFix::Wait; // see whether it lasts
            }
            let size = size.clamp(-10_000, 3000);
            let held = Duration::from_millis(size.max(0) as u64);
            self.native_try = Some((size, at + held + QUEUE_LIMIT));
            self.native_errs.clear();
            return if size > 0 { NativeFix::Hold(size) } else { NativeFix::Skip(-size) };
        }
        NativeFix::Steer
    }

    /// Don't compare anything with this player until it has settled.
    pub(super) fn distrust(&mut self, at: Instant) {
        self.unstable_until = Some(at + Duration::from_millis(1500));
    }

    fn native_unstable(&self) -> bool {
        self.unstable_until.is_some_and(|until| until > Instant::now())
    }

}

fn median(v: &[i64]) -> i64 {
    let mut s = v.to_vec();
    s.sort_unstable();
    s[s.len() / 2]
}

fn mad(v: &[i64]) -> f64 {
    let m = median(v);
    let d: Vec<i64> = v.iter().map(|x| (x - m).abs()).collect();
    median(&d) as f64
}

fn unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Core {
    /// Record clock samples from a STAT received at `now32` (server ms).
    pub(super) fn clock_sample(&mut self, mac: &str, s: &Stat, now32: u32) {
        let Some(p) = self.players.get_mut(mac) else { return };
        if s.event_str() == "STMt" && s.server_timestamp != 0 {
            let rtt = now32.wrapping_sub(s.server_timestamp);
            if rtt < 1500 {
                p.tr.clock.add_echo(rtt, s.jiffies.wrapping_sub(s.server_timestamp.wrapping_add(rtt / 2)));
            }
        }
        if s.jiffies != 0 {
            p.tr.clock.add_arrival(s.jiffies.wrapping_sub(now32));
        }
    }

    /// The seek offset a member's stream `seq` started at.
    pub(super) fn stream_offset(p: &PlayerRt, seq: u32) -> u32 {
        p.tr.offsets.iter().rev().find(|(s, _)| *s == seq).map(|(_, o)| *o).unwrap_or(0)
    }

    fn native_sync_capable(p: &PlayerRt) -> bool {
        p.native_session().is_some() && p.helo.cap("TrillSync") == Some("1")
    }

    fn send_native_sync(&self, id: &str, seq: u32, grouped: bool, ppm: i32, seek_ms: u32) {
        let mut payload = [0; 13];
        payload[..4].copy_from_slice(&seq.to_be_bytes());
        payload[4..8].copy_from_slice(&ppm.to_be_bytes());
        payload[8..12].copy_from_slice(&seek_ms.to_be_bytes());
        payload[12] = u8::from(grouped);
        self.send(id, slimproto::frame(b"nsyn", &payload));
    }

    pub(super) fn seed_native_sync(&self, id: &str, seq: u32) {
        if let Some(p) = self.players.get(id).filter(|p| Self::native_sync_capable(p)) {
            let grouped = self.active_members(&self.master_of(id)).len() > 1;
            let ppm = if grouped { p.tr.sync.native_rate_ppm } else { 0 };
            self.send_native_sync(id, seq, grouped, ppm, 0);
        }
    }

    pub(super) fn sync_on_native(&mut self, mac: &str, sample: NativeSample) {
        let m = self.master_of(mac);
        let Some(mp) = self.players.get(&m).filter(|p| p.mode == Mode::Play) else { return };
        let Some(cur) = mp.cur.as_ref().filter(|c| c.seq == sample.seq && c.started) else { return };
        let Some(p) = self.players.get(mac).filter(|p| Self::native_sync_capable(p)) else { return };
        if p.tr.playing_seq != Some(sample.seq) || p.tr.paused || p.tr.sync.rejoin_at.is_some() {
            return;
        }
        let offset = Self::stream_offset(p, sample.seq);
        let pos = i64::from(offset) + i64::from(sample.position_ms);
        let stamp = p.tr.clock.offset().map_or_else(
            || server_ms32(&self.server, sample.at),
            |clock| sample.jiffies.wrapping_sub(clock),
        );
        let rtt = p.tr.clock.rtt().unwrap_or(0);
        let delay = i64::from(p.prefs.sync_delay_ms);
        let duration = cur.duration_ms;
        let members = self.active_members(&m);
        let grouped = members.len() > 1;
        let st = &mut self.players.get_mut(mac).unwrap().tr.sync;
        st.observe_native(sample);
        // How long a hold or skip took to be heard, from the player's reports.
        if let Some((sent, length, under_way)) = &mut st.native_sent {
            if sample.flags & 4 != 0 {
                *under_way = true;
            } else if *under_way {
                let delay = sample.at.saturating_duration_since(*sent).saturating_sub(*length);
                st.native_sent = None;
                st.steer.learn_delay(delay);
            }
        }
        let rate = st.native_rate_ppm;
        let mode_changed = st.native_grouped != grouped;
        st.native_grouped = grouped;
        let hold = st.native_hold_until.is_some_and(|until| until > sample.at);

        let reference = members.iter().find_map(|id| {
            let r = &self.players[id];
            if r.tr.playing_seq != Some(sample.seq) || r.tr.paused || r.tr.sync.rejoin_at.is_some() || r.tr.sync.native_unstable() {
                return None;
            }
            let (stamp, elapsed) = if Self::native_sync_capable(r) {
                let latest = r.tr.sync.native.filter(|s| {
                    s.seq == sample.seq && s.advancing() && s.at.elapsed() < Duration::from_millis(1250)
                })?;
                (latest.jiffies.wrapping_sub(r.tr.clock.offset()?), latest.position_ms)
            } else {
                if r.tr.stat_at.elapsed() >= Duration::from_millis(1250) { return None; }
                (r.tr.jiffies.wrapping_sub(r.tr.clock.offset()?), r.tr.elapsed_ms)
            };
            let position = i64::from(Self::stream_offset(r, sample.seq)) + i64::from(elapsed);
            Some((id, stamp, position - i64::from(r.prefs.sync_delay_ms), r.tr.clock.trust()))
        });

        // The leader plays at its own speed; the others follow it.
        let leads = reference.as_ref().is_some_and(|(id, ..)| id.as_str() == mac);
        let trust = self.players[mac].tr.clock.trust();
        let mut ppm = if grouped && !leads { rate } else { 0 };
        let mut seek_ms = 0;
        let mut pause_ms = 0;
        if grouped && !hold && sample.flags & (1 | 4) == 0
            && let Some((reference, ref_stamp, ref_pos, ref_trust)) = reference.filter(|_| !leads)
        {
            let dt = i64::from(stamp.wrapping_sub(ref_stamp) as i32);
            if dt.abs() < 1500 {
                let err = pos - delay - ref_pos - dt;
                let threshold = i64::from(self.server.cfg.sync.threshold_ms).clamp(12, 80);
                let st = &mut self.players.get_mut(mac).unwrap().tr.sync;
                tracing::trace!("{mac}: drift {err} ms vs {reference} (native, rate {rate:+} ppm)");
                st.last_err = Some(err);
                st.comparison = Some((sample.at, sample.seq, reference.clone()));
                st.threshold = threshold;
                st.hist.push_back((unix_ms(), err));
                if st.hist.len() > 120 { st.hist.pop_front(); }
                st.steer.follow(reference, sample.seq, st.clock_drift_ppm.unwrap_or(0));
                let failed = st.native_fails;
                let can_skip = duration == 0 || pos - err + 100 < i64::from(duration);
                let fix = st.native_fix(err, threshold, sample.flags & 2 != 0, can_skip, sample.at);
                let measured = match &fix {
                    NativeFix::Hold(ms) => Some(*ms),
                    NativeFix::Skip(ms) => Some(-ms),
                    _ if st.native_errs.len() == 3 => Some(median(st.native_errs.make_contiguous())),
                    _ => None,
                };
                let started = measured.and_then(|early| Some((st.starting.take()?, early)));
                match fix {
                    NativeFix::Skip(ms) => {
                        seek_ms = sample.position_ms.saturating_add(ms as u32).saturating_add((rtt / 2).min(40));
                        st.native_hold_until = Some(sample.at + Duration::from_millis(400));
                        st.native_sent = Some((sample.at, Duration::ZERO, false));
                        st.steer.restart();
                        ppm = st.steer.steady_ppm();
                        st.corrections.push_back((unix_ms(), ms, "caught up"));
                        tracing::info!("{mac}: sync catch-up of {ms} ms against {reference}");
                    }
                    NativeFix::Hold(ms) => {
                        pause_ms = ms as u32;
                        st.native_hold_until = Some(sample.at + Duration::from_millis(u64::from(pause_ms) + 300));
                        st.native_sent = Some((sample.at, Duration::from_millis(u64::from(pause_ms)), false));
                        st.steer.restart();
                        ppm = st.steer.steady_ppm();
                        st.corrections.push_back((unix_ms(), ms, "held"));
                        tracing::info!("{mac}: sync hold of {ms} ms against {reference}");
                    }
                    NativeFix::Steer => {
                        let limit = if st.native_fails >= 2 { MAX_TRIM_PPM } else { steer::GENTLE_PPM };
                        ppm = st.steer.update(err as f64, trust.min(ref_trust), limit, sample.at);
                    }
                    NativeFix::Wait => {}
                }
                if failed < 2 && st.native_fails >= 2 {
                    tracing::info!("{mac}: holds and skips have no effect on this player; adjusting its speed instead");
                }
                if st.corrections.len() > 20 { st.corrections.pop_front(); }
                if let Some((joining, early)) = started {
                    let leader = reference.clone();
                    let bias = &mut self.players.get_mut(mac).unwrap().start_bias;
                    let allowed = bias.get(&leader, joining);
                    bias.learn(&leader, joining, early);
                    tracing::info!("{mac}: came in {early} ms ahead of {leader} (allowed {allowed} ms, now {} ms)", bias.get(&leader, joining));
                }
            }
        }
        let st = &mut self.players.get_mut(mac).unwrap().tr.sync;
        if mode_changed || st.native_sent_seq != Some(sample.seq)
            || seek_ms > 0 || sample.flags & 2 != 0 || (ppm - st.native_rate_ppm).abs() >= 5
        {
            st.native_rate_ppm = ppm;
            st.steer.sent(ppm, sample.at);
            st.native_sent_seq = Some(sample.seq);
            self.send_native_sync(mac, sample.seq, grouped, ppm, seek_ms);
        }
        if pause_ms > 0 {
            self.send(mac, Strm::simple(b'p', pause_ms).encode());
        }
    }

    /// A fresh status report arrived from `mac`: take a sync sample.
    pub(super) fn sync_on_status(&mut self, mac: &str) {
        let m = self.master_of(mac);
        let Some(mp) = self.players.get(&m) else { return };
        if mp.mode != Mode::Play {
            return;
        }
        let Some(cur_seq) = mp.cur.as_ref().filter(|c| c.started).map(|c| c.seq) else { return };
        if self.active_members(&m).len() < 2 {
            return;
        }
        let Some(p) = self.players.get(mac) else { return };
        if p.tr.playing_seq != Some(cur_seq) || p.tr.paused || p.tr.sync.rejoin_at.is_some()
            || p.tr.sync.native_unstable() {
            return;
        }
        let Some(off) = p.tr.clock.offset() else { return };
        let stat_server = p.tr.jiffies.wrapping_sub(off) as i64;
        let pos = Self::stream_offset(p, cur_seq) as i64 + p.tr.elapsed_ms as i64;
        if pos < 500 {
            return; // output still settling at track start
        }
        let apparent_start = stat_server - pos + p.prefs.sync_delay_ms as i64;
        let p = self.players.get_mut(mac).unwrap();
        let st = &mut p.tr.sync;
        if st.samples_seq != cur_seq {
            st.samples.clear();
            st.samples_seq = cur_seq;
        }
        if let Some(pend) = &st.pending {
            if stat_server < pend.settle_after {
                return;
            }
        }
        st.samples.push_back(apparent_start);
        if st.samples.len() > SAMPLES {
            st.samples.pop_front();
        }
        if !Self::native_sync_capable(p) {
            self.sync_eval(&m, mac);
        }
    }

    // A positive offset means this player is ahead. The reference has no
    // error of its own, so show the inverse of its furthest peer's error.
    pub(super) fn sync_drift_ms(&self, id: &str, master: &str, at: Instant) -> Option<i32> {
        let player = &self.players[id];
        let seq = player.tr.playing_seq?;
        if !player.power || player.tr.paused || self.players[master].mode != Mode::Play {
            return None;
        }
        let members = self.active_members(master);
        if members.len() < 2 { return None; }
        let error = |peer: &str| {
            let tr = &self.players[peer].tr;
            let (when, stream, reference) = tr.sync.comparison.as_ref()?;
            if *stream != seq || tr.playing_seq != Some(seq) || tr.paused
                || at.saturating_duration_since(*when) > Duration::from_millis(1250)
                || !members.contains(reference) || self.players[reference].tr.playing_seq != Some(seq)
            {
                return None;
            }
            Some((reference, i32::try_from(tr.sync.last_err?).ok()?))
        };
        error(id).map(|(_, ms)| ms).or_else(|| members.iter()
            .filter_map(|peer| error(peer).filter(|(reference, _)| *reference == id))
            .filter_map(|(_, ms)| ms.checked_neg())
            .max_by_key(|ms| ms.unsigned_abs()))
    }

    fn sync_reference(&self, m: &str) -> Option<String> {
        let members = self.active_members(m);
        let ok = |id: &String| self.players.get(id).map(|p| !p.tr.sync.native_unstable() && p.tr.sync.samples.len() >= MIN_SAMPLES).unwrap_or(false);
        if members.first().map(ok).unwrap_or(false) {
            return members.first().cloned();
        }
        members.into_iter().find(|id| ok(id))
    }

    fn sync_eval(&mut self, m: &str, mac: &str) {
        let Some(reference) = self.sync_reference(m) else { return };
        if reference == mac {
            return;
        }
        let r = &self.players[&reference];
        if r.tr.sync.samples_seq != self.players[mac].tr.sync.samples_seq {
            return;
        }
        let rs: Vec<i64> = r.tr.sync.samples.iter().rev().take(5).copied().collect();
        let (ref_med, ref_jit) = (median(&rs), mad(&rs));
        let cfg_threshold = self.server.cfg.sync.threshold_ms as i64;
        let p = self.players.get_mut(mac).unwrap();
        let st = &mut p.tr.sync;
        if st.samples.len() < MIN_SAMPLES {
            return;
        }
        let ms: Vec<i64> = st.samples.iter().rev().take(5).copied().collect();
        let (med, jit) = (median(&ms), mad(&ms));
        // positive: this member started earlier, i.e. it is ahead
        let err = ref_med - med;
        st.jitter = jit;
        st.threshold = cfg_threshold.max((2.5 * (jit + ref_jit)).ceil() as i64);
        st.last_err = Some(err);
        st.comparison = Some((p.tr.stat_at, st.samples_seq, reference.clone()));
        st.hist.push_back((unix_ms(), err));
        if st.hist.len() > 120 {
            st.hist.pop_front();
        }
        tracing::trace!("{mac}: drift {err} ms vs {reference} (jitter {jit:.1}, threshold {})", st.threshold);
        // Did the last correction take effect?
        if let Some(pend) = st.pending.take() {
            if err.abs() <= pend.err.abs() / 2 || err.abs() <= st.threshold {
                st.fine_ok = Some(true);
                st.fails = 0;
            } else {
                st.fails += 1;
                if st.fails >= 2 {
                    st.fine_ok = Some(false);
                    tracing::info!("{mac}: player isn't applying fine sync adjustments; will re-join instead when needed");
                }
            }
        }
        if err.abs() <= st.threshold {
            return;
        }
        if st.last_correction.map(|t| t.elapsed() < Duration::from_secs(3)).unwrap_or(false) {
            return;
        }
        let rejoin_allowed = st.last_rejoin.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true);
        if st.fine_ok == Some(false) || err.abs() > 3000 {
            if err.abs() > 120 && rejoin_allowed {
                tracing::info!("{mac}: {err} ms out of sync; re-joining group");
                self.rejoin_member(m, mac);
            }
            return;
        }
        let now_server = self.server.now_ms() as i64;
        st.pending = Some(Pending { err, settle_after: now_server + err.abs() + 400 });
        st.last_correction = Some(Instant::now());
        st.samples.clear();
        let kind = if err > 0 { "paused" } else { "skipped" };
        st.corrections.push_back((unix_ms(), err.abs(), kind));
        if st.corrections.len() > 20 {
            st.corrections.pop_front();
        }
        tracing::info!("{mac}: sync correction: {kind} {} ms (vs {reference})", err.abs());
        let cmd = if err > 0 { Strm::simple(b'p', err as u32) } else { Strm::simple(b'a', (-err) as u32) };
        self.send(mac, cmd.encode());
    }

    /// Start member `id` at the group's position without disturbing the others.
    pub(super) fn rejoin_member(&mut self, m: &str, id: &str) {
        if !self.players.get(id).is_some_and(|p| p.power && p.conn.is_some()) || self.player_time_check(id).is_err() {
            return;
        }
        let Some(cur) = self.players.get(m).and_then(|p| p.cur.clone()).filter(|c| c.started) else { return };
        let remote = matches!(cur.item, Item::Url { .. });
        let early = self.start_early(id, &self.leader_for(m, id), true);
        let start = self.group_start_time([id], REJOIN_LEAD_MS + (-early).max(0) as u32);
        let lead = start.wrapping_sub(self.server.now_ms() as u32);
        let reference_delay = self.elapsed_reference(m, cur.seq).map_or(0, |p| p.prefs.sync_delay_ms);
        let seek = self.elapsed_ms(m).saturating_add(lead).saturating_add_signed(-reference_delay);
        if !remote && cur.duration_ms > 0 && seek.saturating_add(4000) > cur.duration_ms {
            return; // too close to the end; join at the next track
        }
        self.send(id, Strm::simple(b'q', 0).encode());
        if let Some(p) = self.players.get_mut(id) {
            p.tr.reset_stream();
            p.tr.sync.last_rejoin = Some(Instant::now());
            // Let it try fine corrections again on the new stream.
            p.tr.sync.fine_ok = None;
            p.tr.sync.fails = 0;
            p.tr.sync.clear_samples();
        }
        let mut playing = cur.clone();
        playing.offset_ms = seek;
        if self.send_stream(id, &playing, b'0') {
            if let Some(p) = self.players.get_mut(id) {
                p.tr.sync.rejoin_at = Some((start, Instant::now()));
                p.tr.sync.corrections.push_back((unix_ms(), 0, "re-joined"));
            }
            tracing::info!("{id}: joining group at {} ms", seek);
        }
    }

    /// STMl from a member that is re-joining: start it at the agreed time.
    pub(super) fn rejoin_ready(&mut self, id: &str) -> bool {
        let Some((start, _)) = self.players.get_mut(id).and_then(|p| p.tr.sync.rejoin_at.take()) else { return false };
        let now = self.server.now_ms() as u32;
        let delay = self.players[id].prefs.sync_delay_ms as u32;
        let has_notice = start.wrapping_sub(delay).wrapping_sub(now) as i32 > 80;
        let at = if has_notice {
            let leader = self.leader_for(&self.master_of(id), id);
            start.wrapping_add_signed(self.start_early(id, &leader, true))
        } else {
            now.wrapping_add(150).wrapping_add(delay)
        };
        self.unpause_at(id, at);
        // A late start says nothing about how the player starts.
        if has_notice { self.watch_start(id, true); }
        true
    }

    /// The player that `id` will be measured against.
    fn leader_for(&self, m: &str, id: &str) -> String {
        self.active_members(m).into_iter().find(|other| other != id).unwrap_or_default()
    }

    /// How early `id` is expected to come in against `leader`, in ms.
    pub(super) fn start_early(&self, id: &str, leader: &str, joining: bool) -> i32 {
        if id == leader { return 0; }
        self.players.get(id).map_or(0, |p| p.start_bias.get(leader, joining))
    }

    /// Time the start just sent to `id`, to do better next time.
    pub(super) fn watch_start(&mut self, id: &str, joining: bool) {
        if let Some(p) = self.players.get_mut(id) {
            p.tr.sync.starting = Some(joining);
        }
    }

    /// How much later each paused member must resume to be level again.
    pub(super) fn paused_ahead(&self, members: &[String]) -> Vec<u32> {
        let seq = members.first().and_then(|id| self.players[id].tr.playing_seq);
        stagger(&members.iter().map(|id| {
            let p = &self.players[id];
            let seq = p.tr.playing_seq.filter(|s| p.tr.halted && Some(*s) == seq)?;
            Some(i64::from(Self::stream_offset(p, seq)) + i64::from(p.tr.elapsed_ms))
        }).collect::<Vec<_>>())
    }

    /// Periodic: bring in members that aren't playing the group's track.
    pub(super) fn sync_tick(&mut self) {
        let masters: Vec<String> = self.players.keys().filter(|id| self.master_of(id) == **id).cloned().collect();
        for m in masters {
            let Some(mp) = self.players.get(&m) else { continue };
            if mp.mode != Mode::Play || mp.sync_wait.is_some() {
                continue;
            }
            let Some(cur) = mp.cur.as_ref().filter(|c| c.started) else { continue };
            let Some(age) = cur.started_at.map(|t| t.elapsed()) else { continue };
            let seq = cur.seq;
            let stragglers: Vec<String> = self
                .active_members(&m)
                .into_iter()
                .filter(|id| {
                    let p = &self.players[id];
                    let waiting = p.tr.sync.rejoin_at.map(|(_, t)| t.elapsed() < Duration::from_secs(8)).unwrap_or(false);
                    if waiting || p.tr.playing_seq == Some(seq) {
                        return false;
                    }
                    if Self::native_sync_capable(p) {
                        age >= Duration::from_millis(1800)
                            && p.tr.sync.last_rejoin.is_none_or(|at| at.elapsed() > Duration::from_secs(10))
                    } else {
                        age >= Duration::from_secs(3) && !p.tr.sent.contains(&seq)
                    }
                })
                .collect();
            for id in stragglers {
                if let Some(p) = self.players.get_mut(&id) {
                    p.tr.sync.rejoin_at = None;
                }
                self.rejoin_member(&m, &id);
            }
        }
    }

    /// Sync health for the web UI / API.
    pub fn sync_report(&self) -> Value {
        let now = unix_ms();
        let mut groups = Vec::new();
        for (id, _) in self.players.iter().filter(|(id, _)| self.master_of(id) == **id) {
            let members = self.group(id);
            if members.len() < 2 {
                continue;
            }
            let reference = self.sync_reference(id);
            let ms: Vec<Value> = members
                .iter()
                .filter_map(|mid| self.players.get(mid))
                .map(|p| {
                    let st = &p.tr.sync;
                    json!({
                        "id": p.id, "name": p.name, "model": p.model_name,
                        "connected": p.conn.is_some(), "power": p.power,
                        "reference": reference.as_deref() == Some(&p.id),
                        "clock": {"method": p.tr.clock.method(), "samples": p.tr.clock.samples(), "rtt_ms": p.tr.clock.rtt()},
                        "error_ms": st.last_err, "jitter_ms": st.jitter, "threshold_ms": st.threshold,
                        "fine_adjust": st.fine_ok, "sync_delay_ms": p.prefs.sync_delay_ms,
                        "clock_drift_ppm": st.clock_drift_ppm, "rate_adjust_ppm": st.native_rate_ppm,
                        "steering": Self::native_sync_capable(p).then(|| st.steer.report()),
                        "corrections": st.corrections.iter().rev().take(10).map(|(t, ms, k)| json!({"ago_s": (now - t) / 1000, "ms": ms, "kind": k})).collect::<Vec<_>>(),
                        "history": st.hist.iter().rev().take(60).rev().map(|(_, e)| *e).collect::<Vec<_>>(),
                    })
                })
                .collect();
            let playing = self.players.get(id).map(|p| p.mode == Mode::Play).unwrap_or(false);
            groups.push(json!({"master": id, "playing": playing, "members": ms}));
        }
        json!({"groups": groups})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_that_stops_without_saying_so_isnt_followed() {
        assert!(!stalled((1000, 500), (2000, 1498)));
        assert!(stalled((1000, 500), (2000, 900)));
        assert!(stalled((1000, 500), (2000, 500)));
        assert!(!stalled((1000, 200_000), (2000, 300)), "a new stream");
        assert!(!stalled((1000, 500), (1020, 500)), "too close together to tell");
    }

    #[test]
    fn players_that_paused_apart_resume_together() {
        // As Kitchen and a Radio stopped on 2026-12-22, 110 ms apart.
        assert_eq!(stagger(&[Some(190_877), Some(190_767)]), [110, 0]);
        assert_eq!(stagger(&[Some(5000), None]), [0, 0], "one hasn't said where it stopped");
        assert_eq!(stagger(&[Some(9000), Some(1000)]), [0, 0], "not one pause's worth");
        assert!(stagger(&[]).is_empty());
    }

    #[test]
    fn a_player_that_starts_early_is_started_later_next_time() {
        let mut bias = StartBias::default();
        bias.learn("radio", true, 300);
        assert_eq!((bias.get("radio", true), bias.get("radio", false), bias.get("other", true)), (300, 0, 0));
        // Once allowed for, what's left is small, and one odd start doesn't undo it.
        bias.learn("radio", true, -20);
        assert_eq!(bias.get("radio", true), 290);
        bias.learn("radio", true, 5000);
        assert_eq!(bias.get("radio", true), 290);
    }

    /// Play against a reference for `seconds`, `err` ms ahead. Corrections
    /// take effect 3 s late, as through a deep output queue. Returns the
    /// error after each half second, and the holds and skips sent.
    fn run(mut err: f64, seconds: usize, obeys: bool) -> (Vec<f64>, usize) {
        let (mut st, start) = (SyncState::default(), Instant::now());
        let (mut trims, mut hard) = (VecDeque::from([0; 6]), Vec::new());
        let (mut errors, mut ppm) = (Vec::new(), 0);
        for step in 0..seconds * 2 {
            let at = start + Duration::from_millis(500 * step as u64);
            match st.native_fix(err.round() as i64, 12, false, true, at) {
                NativeFix::Steer => {
                    let limit = if st.native_fails >= 2 { MAX_TRIM_PPM } else { steer::GENTLE_PPM };
                    ppm = st.steer.update(err.round(), 1.0, limit, at);
                }
                NativeFix::Wait => {}
                NativeFix::Hold(ms) => hard.push((step + 6, -ms)),
                NativeFix::Skip(ms) => hard.push((step + 6, ms)),
            }
            st.steer.sent(ppm, at);
            trims.push_back(ppm);
            err += f64::from(trims.pop_front().unwrap()) / 2000.0;
            if obeys {
                err += hard.iter().filter(|(when, _)| *when == step).map(|(_, ms)| *ms as f64).sum::<f64>();
            }
            errors.push(err);
        }
        (errors, hard.len())
    }

    #[test]
    fn a_large_error_is_corrected_once_through_a_deep_queue() {
        for err in [410.0, -773.0] {
            let (errors, sent) = run(err, 20, true);
            assert_eq!(sent, 1, "{errors:?}");
            assert!(errors[10..].iter().all(|e| e.abs() <= 12.0), "{errors:?}");
        }
    }

    #[test]
    fn a_player_that_ignores_holds_is_brought_in_by_its_speed() {
        for err in [410.0, -410.0] {
            let (errors, sent) = run(err, 60, false);
            assert_eq!(sent, 2);
            assert!(errors[100..].iter().all(|e| e.abs() <= 10.0), "{errors:?}");
        }
    }

    #[test]
    fn a_small_error_is_trimmed_without_overshoot() {
        let (errors, sent) = run(50.0, 40, true);
        assert_eq!(sent, 0);
        assert!(errors.iter().all(|e| *e > -3.0), "{errors:?}");
        assert!(errors[70..].iter().all(|e| e.abs() <= 3.0), "{errors:?}");
    }

    #[test]
    fn one_late_report_causes_no_jump() {
        let (mut st, at) = (SyncState::default(), Instant::now());
        for err in [0, 2, 300, 1, 0] {
            assert!(matches!(st.native_fix(err, 12, false, true, at), NativeFix::Steer | NativeFix::Wait));
        }
    }
}
