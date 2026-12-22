use super::*;

#[derive(Default)]
pub(super) struct LinkHealth {
    pub(super) disconnected: Option<Instant>,
    pub(super) ending: bool,
    pub(super) native: Option<NativeReport>,
    pub(super) last_event: u32,
    last_rtt: Option<(Instant, u32)>,
    weak_until: Option<Instant>,
    low_samples: u8,
    /// The most a stream to this player may carry, in kbit/s, after it
    /// stalled: it steps down on each stall and back up after a quiet spell.
    cap_kbps: Option<u32>,
    last_stall: Option<Instant>,
    last_step: Option<Instant>,
}

/// How long after the last stall before the cap goes up a step.
const QUIET_BEFORE_STEP_UP: Duration = Duration::from_secs(15 * 60);
/// The least time between two step-downs (each restarts the stream).
const BETWEEN_STEP_DOWNS: Duration = Duration::from_secs(20);

impl LinkHealth {
    /// Is the link slow enough that streams are being held down?
    pub(super) fn slow(&self) -> bool {
        self.cap_kbps.is_some() || self.weak_until.is_some_and(|t| t > Instant::now())
    }
}

pub(super) struct NativeReport {
    pub(super) at: Instant,
    pub(super) buffered_ms: u32,
    pub(super) target_ms: u32,
    pub(super) throughput_kbps: u32,
    pub(super) limit_kbps: u32,
    pub(super) flags: u8,
}

pub(super) fn native_session(helo: &Helo) -> Option<&str> {
    helo.cap("TrillSession").filter(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl PlayerRt {
    pub(super) fn native_session(&self) -> Option<&str> {
        native_session(&self.helo)
    }

    /// Logitech's own hardware.
    pub(super) fn hardware_network(&self) -> bool {
        matches!(self.helo.device_id, 2 | 4 | 5 | 7 | 10)
            || matches!(self.model.as_str(), "baby" | "radio" | "fab4" | "touch" | "controller")
    }

    fn wifi_signal(&self) -> Option<u16> {
        // Hardware uses values above 100 for wired connections.
        (self.conn.is_some() && self.hardware_network()
            && (1..=100).contains(&self.tr.signal)).then_some(self.tr.signal)
    }
}

impl Core {
    pub(super) fn native_buffer_seconds(&self, id: &str) -> u16 {
        let Some(p) = self.players.get(id) else { return 0 };
        if p.native_session().is_none() || p.prefs.network_mode == 0 || !p.power
            || self.master_of(id) != id || self.group(id).len() > 1
            || p.sleep_at.is_some() || p.bedtime_end.is_some() || p.prefs.stop_at.is_some()
            || self.server.profile_for_player(id).is_some()
        {
            return 0;
        }
        p.prefs.network_buffer_secs.min(300)
    }

    pub(super) fn can_resume_native(&self, id: &str, helo: &Helo) -> bool {
        let Some(p) = self.players.get(id) else { return false };
        let session = p.native_session();
        let on_player = helo.cap("ResumeSeq").and_then(|seq| seq.parse::<u32>().ok());
        // A player on its own copy of the track played on without Trill.
        let local = p.cur.as_ref().is_some_and(|cur| p.tr.local.contains(&cur.seq));
        session.is_some() && session == helo.cap("TrillSession") && !p.tr.network.ending
            && p.mode == Mode::Play && !p.tr.paused
            && on_player.is_some_and(|seq| p.tr.sent.contains(&seq))
            && (local || self.native_buffer_seconds(id) > 0 && p.cur.as_ref().is_some_and(|cur| {
                p.plans.iter().any(|(seq, plan)| *seq == cur.seq && plan.resumable())
            }))
            && p.tr.network.disconnected.is_none_or(|t| t.elapsed() < Duration::from_secs(if local { 3 * 3600 } else { 315 }))
    }

    pub(super) fn sample_link_health(&mut self, id: &str, s: &Stat, at: Instant) {
        let playing = self.players.get(&self.master_of(id)).is_some_and(|p| p.mode == Mode::Play);
        let Some(p) = self.players.get_mut(id) else { return };
        let wifi = p.wifi_signal();
        let link = &mut p.tr.network;
        if s.server_timestamp != 0 {
            let rtt = server_ms32(&self.server, at).wrapping_sub(s.server_timestamp);
            if rtt < 10_000 {
                link.last_rtt = Some((at, rtt));
            }
        }
        let low_buffer = playing && p.tr.playing_seq.is_some() && s.event == *b"STMt"
            && s.stream_buffer_size > 0 && s.stream_buffer_fullness < s.stream_buffer_size / 16
            && s.output_buffer_size > 0 && s.output_buffer_fullness < s.output_buffer_size / 8;
        if low_buffer {
            link.low_samples = link.low_samples.saturating_add(1);
        } else if s.event == *b"STMt" {
            link.low_samples = 0;
        }
        if wifi.is_some_and(|v| v < 40)
            || (wifi.is_some() && (link.low_samples >= 6 || s.event == *b"STMo")
                && link.last_rtt.is_some_and(|(_, rtt)| rtt >= 80))
        {
            link.weak_until = Some(at + Duration::from_secs(90));
        }
    }

    pub(super) fn send_network_settings(&self, id: &str, handshake: bool) {
        let Some(p) = self.players.get(id).filter(|p| p.native_session().is_some()) else { return };
        let max = self.native_buffer_seconds(id);
        let rtt = p.tr.network.last_rtt.filter(|(at, _)| at.elapsed() < Duration::from_secs(10))
            .map_or(u16::MAX, |(_, ms)| ms as u16);
        let [hi, lo] = max.to_be_bytes();
        let [rtt_hi, rtt_lo] = rtt.to_be_bytes();
        self.send(id, slimproto::frame(b"nset", &[hi, lo, u8::from(handshake), rtt_hi, rtt_lo]));
    }

    /// Can Trill send this player smaller MP3 instead? Trill's own apps
    /// buffer for themselves; the browser player is fed separately.
    fn can_lower_bandwidth(&self, p: &PlayerRt) -> bool {
        p.native_session().is_none() && p.model != crate::webplayer::MODEL
            && p.caps.has("mp3") && std::path::Path::new(crate::media_worker::LAME).is_file()
    }

    /// The MP3 bitrate to send instead of a stream of `natural` kbit/s, if
    /// this player's connection can't carry that.
    pub(super) fn low_bandwidth_kbps(&self, id: &str, natural: u32) -> Option<u32> {
        let p = &self.players[id];
        if !self.can_lower_bandwidth(p) {
            return None;
        }
        let link = &p.tr.network;
        let cap = match p.prefs.network_mode {
            2 => Some(link.cap_kbps.unwrap_or(128).min(128)),
            1 => link.cap_kbps.or_else(|| link.weak_until.is_some_and(|t| t > Instant::now()).then_some(128)),
            _ => None,
        }?;
        (natural > cap).then_some(cap)
    }

    /// What the stream now playing on `id` carries, in kbit/s.
    fn current_kbps(&self, id: &str) -> Option<u32> {
        let p = self.players.get(id)?;
        let seq = p.tr.playing_seq?;
        let plan = p.plans.iter().find(|(s, _)| *s == seq).map(|(_, plan)| plan)?;
        let file = match self.players.get(&self.master_of(id)).and_then(|mp| mp.cur.as_ref()).map(|cur| &cur.item) {
            Some(Item::Track(t)) => self.lib().track(*t).map_or(0, |tr| u32::from(tr.bitrate_kbps)),
            _ => 0,
        };
        Some(crate::stream::estimated_kbps(plan, file))
    }

    /// The player ran out of audio while playing. If its link is what's
    /// short, cut what it's sent (about in half) and restart the stream
    /// where it is: a moment's gap now, instead of stalling again and again.
    pub(super) fn on_stall(&mut self, id: &str) {
        let now = Instant::now();
        let alone = self.master_of(id) == id && self.group(id).len() <= 1;
        let Some(p) = self.players.get_mut(id) else { return };
        if p.mode != Mode::Play || p.tr.paused || p.tr.playing_seq.is_none() {
            return;
        }
        p.tr.network.last_stall = Some(now);
        if !alone || p.prefs.network_mode == 0
            || p.tr.network.last_step.is_some_and(|t| now.duration_since(t) < BETWEEN_STEP_DOWNS)
        {
            return;
        }
        // Only library tracks can be re-encoded at another rate.
        if !p.cur.as_ref().is_some_and(|cur| matches!(cur.item, Item::Track(_))) || !self.can_lower_bandwidth(&self.players[id]) {
            return;
        }
        let Some(now_kbps) = self.current_kbps(id) else { return };
        let ceiling = self.players[id].tr.network.cap_kbps.map_or(now_kbps, |cap| cap.min(now_kbps));
        let Some(&next) = crate::stream::LOW_BANDWIDTH_KBPS.iter().find(|&&k| k <= ceiling / 2)
            .or_else(|| crate::stream::LOW_BANDWIDTH_KBPS.iter().rev().find(|&&k| k < ceiling))
        else {
            tracing::info!("{id}: stalled again at the lowest rate ({now_kbps} kbit/s); nothing lower to send");
            return;
        };
        let link = &mut self.players.get_mut(id).unwrap().tr.network;
        link.cap_kbps = Some(next);
        link.last_step = Some(now);
        tracing::info!("{id}: stalled on a {now_kbps} kbit/s stream; restarting it at {next} kbit/s");
        let at = self.elapsed_ms(id);
        let pos = self.players[id].cur.as_ref().map(|cur| cur.pos);
        if let Some(pos) = pos {
            let _ = self.start_item(id, pos, at);
        }
    }

    /// After a quiet spell, let a held-down player's streams up a step (the
    /// next stream takes it; nothing playing is cut).
    pub(super) fn relax_bandwidth_caps(&mut self) {
        let now = Instant::now();
        for p in self.players.values_mut() {
            let link = &mut p.tr.network;
            let Some(cap) = link.cap_kbps else { continue };
            let quiet = link.last_stall.is_none_or(|t| now.duration_since(t) >= QUIET_BEFORE_STEP_UP)
                && link.last_step.is_none_or(|t| now.duration_since(t) >= QUIET_BEFORE_STEP_UP);
            if !quiet {
                continue;
            }
            let up = crate::stream::LOW_BANDWIDTH_KBPS.iter().rev().find(|&&k| k > cap).copied();
            link.cap_kbps = up.filter(|&k| k < crate::stream::LOW_BANDWIDTH_KBPS[0]);
            link.last_step = Some(now);
            tracing::info!("{}: no stalls for a while; stream cap now {:?} kbit/s", p.id, link.cap_kbps);
        }
    }

    pub(super) fn player_network(&self, id: &str) -> Value {
        let p = &self.players[id];
        let native = p.native_session().is_some();
        let wifi = p.wifi_signal();
        let mp = &self.players[&self.master_of(id)];
        let playing = mp.mode != Mode::Stop;
        let throttled_kbps = mp.cur.as_ref().filter(|_| playing).and_then(|cur| {
            p.plans.iter().find_map(|(seq, plan)| match plan {
                Plan::LowBandwidth { kbps, .. } if *seq == cur.seq => Some(*kbps),
                _ => None,
            })
        });
        let throttled = throttled_kbps.is_some();
        let rtt = p.tr.network.last_rtt.filter(|(at, _)| p.conn.is_some() && at.elapsed() < Duration::from_secs(12))
            .map(|(_, ms)| ms);
        let report = p.tr.network.native.as_ref().filter(|r| playing && p.conn.is_some() && r.at.elapsed() < Duration::from_secs(5));
        let weak = wifi.is_some_and(|v| v < 40) || rtt.is_some_and(|rtt| rtt >= 120)
            || p.tr.network.slow()
            || report.is_some_and(|r| r.flags & 4 != 0);
        let capacity = p.tr.stream_buf.0;
        let hardware_fill = (playing && p.tr.playing_seq.is_some() && wifi.is_some() && capacity > 0)
            .then(|| (u64::from(p.tr.stream_buf.1) * 100 / u64::from(capacity)).min(100));
        json!({
            "native": native,
            "can_lower_bandwidth": self.can_lower_bandwidth(p),
            "wifi_percent": wifi,
            "rtt_ms": rtt,
            "weak": weak,
            "buffer_percent": hardware_fill,
            "buffered_ms": report.map(|r| r.buffered_ms),
            "target_ms": report.map(|r| r.target_ms),
            "throughput_kbps": report.and_then(|r| (r.throughput_kbps > 0).then_some(r.throughput_kbps)),
            "limit_kbps": if throttled { Some(384) } else { report.and_then(|r| (r.limit_kbps > 0).then_some(r.limit_kbps)) },
            "stream_kbps": throttled_kbps,
            "reconnecting": p.tr.network.disconnected.is_some() || report.is_some_and(|r| r.flags & 2 != 0),
            "buffering": report.is_some_and(|r| r.flags & 1 != 0) || wifi.is_some() && p.tr.network.low_samples >= 3,
            "low_bandwidth_next": !throttled && self.low_bandwidth_kbps(id, u32::MAX).is_some(),
            "stream_cap_kbps": p.tr.network.cap_kbps,
        })
    }

    /// The extended, framed media response is restricted to this native session
    /// and the tracks that are currently assigned to it.
    pub fn native_media(&self, id: &str, seq: u32, session: &str) -> Option<Plan> {
        let p = self.players.get(id)?;
        if p.native_session() != Some(session) || !p.power || p.tr.network.ending
            || !p.tr.sent.contains(&seq) || self.player_time_check(id).is_err()
        {
            return None;
        }
        let m = &self.players[&self.master_of(id)];
        let track = m.cur.iter().chain(&m.next).find(|c| c.seq == seq)?;
        self.item_allowed(&track.item, &[id.to_string()]).ok()?;
        self.plan_for(id, seq)
    }
}
