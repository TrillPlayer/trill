//! External audio temporarily owns the transport. It is never a queue entry.
use super::*;

impl Core {
    pub(crate) fn casting(&self, id: &str) -> bool {
        self.players.get(id).and_then(|p| p.cur.as_ref()).is_some_and(|c| c.input.is_some())
    }

    pub(crate) fn input_allowed(&self, m: &str, signed_in: bool) -> bool {
        !self.baby_mode(m)
            && self.group(m).iter().all(|id| {
                self.players
                    .get(id)
                    // Public receivers require opt-in. A signed-in household
                    // adult can also use unadvertised rooms unless opted out.
                    .is_some_and(|p| p.prefs.casting.unwrap_or(signed_in) && !p.prefs.baby_mode && p.bedtime_end.is_none())
                    && self.server.profile_for_player(id).is_none()
                    && self.player_time_check(id).is_ok()
            })
    }

    pub(crate) fn input_rate(&self, id: &str) -> u32 {
        if self.group(&self.master_of(id)).iter().all(|i| {
            self.players.get(i).is_some_and(|p| p.caps.max_rate >= 48000 && p.model != crate::webplayer::MODEL)
        }) {
            48000
        } else {
            crate::shared::RATE
        }
    }

    pub(crate) fn start_input(
        &mut self,
        id: &str,
        source: &'static str,
        rate: u32,
        tee: Arc<crate::shared::Tee>,
    ) -> Option<(String, u32)> {
        self.begin_input(id, source, rate, tee, false)
    }

    pub(crate) fn start_phone_input(&mut self, id: &str, rate: u32, tee: Arc<crate::shared::Tee>) -> Option<(String, u32)> {
        self.begin_input(id, "Phone audio", rate, tee, true)
    }

    fn begin_input(
        &mut self,
        id: &str,
        source: &'static str,
        rate: u32,
        tee: Arc<crate::shared::Tee>,
        signed_in: bool,
    ) -> Option<(String, u32)> {
        let m = self.master_of(id);
        if rate > self.input_rate(id) || !self.connected(id) || self.casting(&m) || !self.input_allowed(&m, signed_in) {
            return None;
        }
        self.cmd_power(id, true).ok()?;
        let p = &self.players[&m];
        let pos = p.index;
        let resume =
            p.cur.as_ref().and_then(|cur| (cur.duration_ms > 0).then(|| (cur.item.clone(), self.elapsed_ms(&m))));
        self.stop_group(&m);
        self.set_adult_in_charge(&m, None);
        let key = if signed_in { "phone" } else { source };
        let item = Item::Url { url: format!("trill-input:{key}"), title: source.into() };
        let mut cur = self.make_playing(&m, pos, item, 0);
        cur.input = Some(Arc::new(crate::casting::Input { tee, rate, token: crate::security::random_hex(16), signed_in }));
        let p = self.players.get_mut(&m)?;
        if resume.is_some() {
            p.interrupted = resume;
        }
        p.cur = Some(cur.clone());
        p.mode = Mode::Play;
        p.remote_title = None;
        p.radio = None;
        p.denied = None;
        self.mark(&m);
        self.launch(&m, &cur);
        Some((m, cur.seq))
    }

    pub(crate) fn input_active(&self, m: &str, seq: u32) -> bool {
        self.players.get(m).and_then(|p| p.cur.as_ref()).is_some_and(|c| c.seq == seq && c.input.is_some())
    }

    pub(crate) fn input_title(&mut self, m: &str, seq: u32, title: String) {
        if self.input_active(m, seq) && self.players[m].remote_title.as_ref() != Some(&title) {
            self.players.get_mut(m).unwrap().remote_title = Some(title.clone());
            for id in self.group(m) {
                self.notify(&id, &["playlist", "newsong", &title, "0"]);
            }
        }
    }
}

// A Cast Connect reply is only a hint. Both live transports must be admitted,
// on the same device, and still handling the exact request that woke the TV.
impl Core {
    pub(crate) fn stop_cast_attempt(&mut self, cast: &str, conn: u64, seq: u32) {
        if self.players.get(cast).is_some_and(|p| {
            p.conn.as_ref().is_some_and(|c| c.id == conn) && p.cur.as_ref().is_some_and(|cur| cur.seq == seq)
        }) {
            self.cmd_stop(cast);
        }
    }

    pub(crate) fn handoff_cast(&mut self, cast: &str, conn: u64, seq: u32, native: &str) -> Result<bool, String> {
        let Some(src) = self.players.get(cast) else { return Ok(false) };
        let Some(link) = src.conn.as_ref() else { return Ok(false) };
        if link.id != conn
            || !self.is_cast(cast)
            || src.mode != Mode::Play
            || !src.cur.as_ref().is_some_and(|cur| cur.seq == seq && cur.input.is_none())
        {
            return Ok(false);
        }
        let Some(dst) = self.players.get(native) else { return Ok(false) };
        if dst.model != "trill-player"
            || dst.native_session().is_none()
            || !dst.conn.as_ref().is_some_and(|c| c.ip.to_canonical() == link.ip.to_canonical())
        {
            return Ok(false);
        }
        if !cast.starts_with("02:ca:")
            || src.prefs.cast_device.is_some()
            || dst.prefs.cast_device.as_deref().is_some_and(|d| d != cast)
            || self.server.state.lock().players.values().any(|p| p.cast_device.as_deref() == Some(cast))
        {
            return Err("TV already linked to another player".into());
        }
        if self.master_of(native) != native
            || self.group(native).len() != 1
            || dst.mode != Mode::Stop
            || src.bedtime_end.is_some()
            || dst.bedtime_end.is_some()
            || src.sleep_at.is_some()
            || dst.sleep_at.is_some()
            || src.prefs.profile != dst.prefs.profile
            || src.prefs.baby_mode != dst.prefs.baby_mode
        {
            return Err("TV is busy, grouped, timed or has different listening rules".into());
        }
        self.check_power_on(native)?;
        self.player_time_check(native).map_err(|t| t.denied.message())?;
        self.cmd_transfer(cast, native)?;
        self.players.get_mut(native).unwrap().prefs.cast_device = Some(cast.to_string());
        self.mark(native);
        self.flush_dirty();
        // Release the synthetic connection. Its late reports carry the old
        // connection id and cannot affect the native player.
        self.on_disconnect(cast, conn, "Cast Connect switched to SlimProto");
        self.notify(native, &["client", "reconnect"]);
        tracing::info!("Cast Connect linked {cast} to {native}");
        Ok(true)
    }

    // The Cast bridge stands in for a known TV only while SlimProto is away.
    // Never evict a native connection, or join a sync group over Cast.
    pub(crate) fn cast_slot(&self, cast: &str) -> Option<String> {
        let st = self.server.state.lock();
        if st.security.blocked_players.iter().any(|id| id == cast) {
            return None;
        }
        let Some((id, prefs)) = st.players.iter().find(|(_, p)| p.cast_device.as_deref() == Some(cast)) else {
            return Some(cast.to_owned());
        };
        if self.connected(id)
            || self.native_restartable(id)
            || prefs.sync_master.is_some()
            || st.players.values().any(|p| p.sync_master.as_deref() == Some(id))
            || st.security.blocked_players.contains(id)
        {
            return None;
        }
        Some(id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cast_connect_handoff_and_reconnect() {
        const CAST: &str = "02:ca:11:bc:33:dd";
        const TV: &str = "02:dd:00:00:00:01";
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-handoff-{}", crate::security::random_hex(8)));
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(run(server.clone(), core));
        server.call(|c| {
            let connect = |c: &mut Core, id: &str, conn, model: &str| {
                let (tx, rx) = mpsc::channel(128);
                let mut caps_kv = vec![("Model".into(), model.into())];
                if model == "trill-player" {
                    caps_kv.push(("TrillSession".into(), "0123456789abcdef".into()));
                }
                c.on_connect(Helo { device_id: 12, mac: id.into(), caps: vec!["pcm".into(),"mp3".into()], caps_kv, ..Default::default() },
                    conn, tx, "127.0.0.1".parse().unwrap());
                rx
            };
            let _cast = connect(c, CAST, 1, "chromecast");
            let item = Item::Url { title: "Test".into(), url: "https://example.org/radio.mp3".into() };
            let cur = c.make_playing(CAST, 0, item.clone(), 0);
            let seq = cur.seq;
            let p = c.players.get_mut(CAST).unwrap();
            p.power = true;
            p.queue.append(vec![item]);
            p.mode = Mode::Play;
            p.cur = Some(cur);
            assert!(!c.handoff_cast(CAST, 1, seq, TV).unwrap());
            let _tv = connect(c, TV, 2, "trill-player");
            assert!(!c.handoff_cast(CAST, 3, seq, TV).unwrap());
            c.players.get_mut(TV).unwrap().bedtime_end = Some(Instant::now() + Duration::from_secs(60));
            assert!(c.handoff_cast(CAST, 1, seq, TV).is_err());
            c.players.get_mut(TV).unwrap().bedtime_end = None;
            assert!(c.handoff_cast(CAST, 1, seq, TV).unwrap());
            assert!(!c.connected(CAST));
            assert_eq!(c.resolve_player(CAST).as_deref(), Some(TV));
            assert!(c.players[TV].mode == Mode::Play);
            assert!(c.cast_slot(CAST).is_none());
            c.cmd_stop(TV);
            c.on_disconnect(TV, 2, "test");
            assert_eq!(c.cast_slot(CAST).as_deref(), Some(TV));
            let _proxy = connect(c, TV, 3, "chromecast");
            let _native = connect(c, TV, 4, "trill-player");
            c.on_disconnect(TV, 3, "late close");
            assert!(c.connected(TV));
            assert!(!c.is_cast(TV));
        }).await;
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}
