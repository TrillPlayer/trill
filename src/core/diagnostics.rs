use super::*;

// One rolling window per transport. No samples in preferences or on disk.
const WINDOW: u64 = 600_000;
const LIMIT: usize = 1201;
struct Sample {
    ms: u64,
    kbps: u32,
    rtt: u16,
    fill: u16,
    drift_ms: Option<i32>,
}

#[derive(Default)]
pub(super) struct History {
    samples: VecDeque<Sample>,
    previous: Option<(u64, u64)>,
    watch_until: u64,
}

impl History {
    pub(super) fn watching(&self, ms: u64) -> bool {
        ms < self.watch_until
    }

    fn push(&mut self, sample: Sample) {
        while self.samples.len() >= LIMIT
            || self
                .samples
                .front()
                .is_some_and(|s| sample.ms.saturating_sub(s.ms) > WINDOW)
        {
            self.samples.pop_front();
        }
        if self.samples.len() == self.samples.capacity() {
            self.samples
                .reserve_exact((LIMIT - self.samples.len()).min(128));
        }
        self.samples.push_back(sample);
    }

    fn rate(&mut self, ms: u64, bytes: u64) -> Option<u32> {
        let (then, before) = self.previous.replace((ms, bytes))?;
        let dt = ms.checked_sub(then)?;
        if dt == 0 || dt > 10_000 {
            return None;
        }
        u32::try_from(bytes.checked_sub(before)?.saturating_mul(8) / dt).ok()
    }
}

fn percent((size, used): (u32, u32)) -> Option<u16> {
    (size > 0).then(|| (u64::from(used) * 100 / u64::from(size)).min(100) as u16)
}

impl Core {
    pub(super) fn record_stat(&mut self, id: &str, s: &Stat, at: Instant) {
        let ms = self.server.ms_at(at);
        let master = self.master_of(id);
        let mode = self.players[&master].mode;
        let drift_ms = self.sync_drift_ms(id, &master, at);
        let p = self.players.get_mut(id).unwrap();
        let report_life = p.report_life(5);
        let tr = &mut p.tr;
        let history = &mut tr.history;
        let active = p.power && mode != Mode::Stop;
        let interval = if history.watching(ms) {
            500
        } else if active && mode == Mode::Play {
            1000
        } else {
            5000
        };
        // Allow some jitter on the replies, including unsolicited status packets.
        if history
            .samples
            .back()
            .is_some_and(|last| ms.saturating_sub(last.ms) < interval - 100)
        {
            return;
        }
        let report = tr
            .network
            .native
            .as_ref()
            .filter(|r| at.saturating_duration_since(r.at) < report_life);
        let rate = history.rate(ms, s.bytes_received);
        let web = p.model == crate::webplayer::MODEL;
        let (kbps, fill) = if !active || web {
            history.previous = None;
            (None, None)
        } else {
            let fill = report
                .and_then(|r| percent((r.target_ms, r.buffered_ms)))
                .or_else(|| percent(tr.output_buf))
                .or_else(|| percent(tr.stream_buf));
            (report.map(|r| r.throughput_kbps).or(rate), fill)
        };
        let rtt = ms as u32;
        let rtt = rtt.wrapping_sub(s.server_timestamp);
        history.push(Sample {
            ms,
            drift_ms,
            kbps: kbps.unwrap_or(u32::MAX),
            fill: fill.unwrap_or(u16::MAX),
            rtt: if !web && s.server_timestamp != 0 && rtt < 10_000 {
                rtt as u16
            } else {
                u16::MAX
            },
        });
    }

    pub(super) fn playback_state(&self, id: &str) -> &'static str {
        let p = &self.players[id];
        let master = &self.players[&self.master_of(id)];
        if p.conn.is_none() {
            return "Disconnected";
        }
        if !p.power {
            return "Off";
        }
        match master.mode {
            Mode::Stop => "Idle",
            Mode::Pause => "Paused",
            Mode::Play if p.tr.playing_seq.is_none() => "Starting",
            Mode::Play
                if p.tr
                    .network
                    .native
                    .as_ref()
                    .is_some_and(|r| r.at.elapsed() < p.report_life(5) && r.flags & 1 != 0) =>
            {
                "Buffering"
            }
            Mode::Play => "Playing",
        }
    }

    pub(super) fn stream_details(&self, p: &PlayerRt, m: &str) -> Option<Value> {
        let cur = self.players[m].cur.as_ref()?;
        let (_, plan) = p.plans.iter().find(|(seq, _)| *seq == cur.seq)?;
        let source = match cur.item {
            Item::Track(t) => self.lib().track(t).map(|tr| SourceInfo {
                format: tr.format,
                sample_rate: tr.sample_rate,
                bits: tr.bits,
                channels: tr.channels,
            }),
            _ => None,
        };
        let (how, why) = crate::stream::describe(
            plan,
            source,
            &p.caps,
            matches!(plan, Plan::Shared { .. }) && self.active_members(m).len() > 1,
        );
        let input = source.map(|s| format!("{:?}", s.format).to_uppercase());
        let codec = match plan {
            _ if p.model == crate::webplayer::MODEL => {
                return Some(
                    json!({"codec":"MP3","input":input,"how":"converted","why":"the browser uses an MP3 stream"}),
                );
            }
            Plan::Direct { mime, .. } => input.as_deref().unwrap_or(mime),
            Plan::FlacFrom { .. } | Plan::Pcm { flac: true, .. } | Plan::Mixed { out: crate::announce::mix::Out::Flac, .. } => "FLAC",
            Plan::Adts { .. } | Plan::Aac { .. } => "AAC",
            Plan::LowBandwidth { .. } => "MP3",
            Plan::Shared { carry: Some(c), .. } | Plan::Passthrough { carry: c, .. } => match c {
                crate::stream::Carry::Mp3 => "MP3",
                crate::stream::Carry::Flac => "FLAC",
                crate::stream::Carry::Aac { .. } => "AAC",
            },
            _ => "PCM",
        };
        Some(json!({"codec":codec,"input":input,"how":how,"why":why}))
    }

    pub fn diagnostics(&mut self, id: &str, since: u64) -> Value {
        let now = self.server.now_ms();
        let Some(p) = self.players.get_mut(id) else {
            return json!({"state":"Disconnected"});
        };
        let Some(conn) = &p.conn else {
            return json!({"state":"Disconnected"});
        };
        let address = conn.ip.to_canonical().to_string();
        let connected = conn.connected_at.elapsed().as_secs();
        p.tr.history.watch_until = now + 4000;
        let samples: Vec<_> =
            p.tr.history
                .samples
                .iter()
                .filter(|s| now.saturating_sub(s.ms) <= WINDOW && (s.ms > since || since > now))
                .map(|s| {
                    (
                        s.ms,
                        (s.rtt != u16::MAX).then_some(s.rtt),
                        (s.kbps != u32::MAX).then_some(s.kbps),
                        (s.fill != u16::MAX).then_some(s.fill),
                        s.drift_ms,
                    )
                })
                .collect();
        let p = &self.players[id];
        let m = self.master_of(id);
        let master = &self.players[&m];
        let active = p.power && master.mode != Mode::Stop;
        let stream = if active {
            self.stream_details(p, &m)
        } else {
            None
        };
        json!({"now":now,"synced":self.group(&m).len() > 1,"samples":samples,"address":address,"connected_s":connected,
            "uptime_s":(p.tr.jiffies > 0).then_some(p.tr.jiffies / 1000),
            "state":self.playback_state(id),"stream":stream,"network":self.player_network(id),
            "output_percent":if active && p.model != crate::webplayer::MODEL { percent(p.tr.output_buf) } else { None }})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_empty_stream_that_never_started_expires() {
        let mut tr = Transport::new();
        let sent = Instant::now();
        let deadline = sent + Duration::from_secs(120);
        tr.waiting_since = Some(sent);
        assert!(!tr.start_timed_out(sent));
        assert!(tr.start_timed_out(deadline));
        tr.output_buf = (128, 64);
        assert!(!tr.start_timed_out(deadline));
        tr.output_buf = (128, 0);
        tr.playing_seq = Some(1);
        assert!(!tr.start_timed_out(deadline));
        tr.reset_stream();
        assert!(!tr.start_timed_out(deadline));
    }

    #[test]
    fn bounded_history() {
        assert_eq!(std::mem::size_of::<Sample>(), 24);
        let mut history = History::default();
        for ms in 0..2000 {
            history.push(Sample {
                ms,
                rtt: 1,
                kbps: 2,
                fill: 3,
                drift_ms: Some(-12),
            });
        }
        assert_eq!(history.samples.len(), LIMIT);
        assert_eq!(history.samples.capacity(), LIMIT);
        history.push(Sample {
            ms: WINDOW + 2000,
            rtt: 0,
            kbps: 0,
            fill: 0,
            drift_ms: None,
        });
        assert_eq!(history.samples.len(), 1);
    }

    #[test]
    fn byte_counter_resets_and_gaps() {
        let mut h = History::default();
        assert_eq!(h.rate(1, 123), None);
        assert_eq!(h.rate(501, 10123), Some(160));
        assert_eq!(h.rate(1001, 1), None);
        assert_eq!(h.rate(1501, 1), Some(0));
        assert_eq!(h.rate(20000, 3000), None);
        assert_eq!(percent((0, 0)), None);
        assert_eq!(percent((400, 100)), Some(25));
    }
}
