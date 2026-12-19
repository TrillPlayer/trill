//! Audiobook playback: per-player position memory, listening sessions
//! ("nights") and the bedtime story.
//!
//! Bedtime: replay the last `recap` minutes of what this player listened to
//! last time, carry on for `new` more minutes, then fade out and switch off.
//! The minutes are the listener's own preferences (src/prefs.rs).

use super::*;
use crate::library::books::hms;
use chrono::{TimeZone, Timelike};

/// Start a new listening session if the last update was this long ago.
const SESSION_GAP: Duration = Duration::from_secs(30 * 60);

pub fn bedtime_hours(start: u32) -> bool {
    let hour = chrono::Local::now().hour();
    hour >= start || hour < 6
}

impl Core {
    /// Book time (ms into the book) the group master is at, if playing a book.
    pub(super) fn book_position(&self, m: &str) -> Option<(u32, u64)> {
        let mp = self.players.get(m)?;
        let cur = mp.cur.as_ref()?;
        let (album, before) = cur.book?;
        Some((album, before + self.elapsed_ms(m) as u64))
    }

    /// Save the place of each group member listening to a recorded programme.
    pub(super) fn recorded_save(&mut self, m: &str, ended: bool) {
        let pos = self.elapsed_ms(m);
        if pos < 5_000 && !ended {
            return;
        }
        let Some(mp) = self.players.get_mut(m) else { return };
        let Some(cur) = mp.cur.as_mut().filter(|c| c.started) else { return };
        let Some(listener) = cur.recorded_listener.as_deref() else { return };
        let Item::Url { url, .. } = &cur.item else { return };
        let listened = pos.saturating_sub(cur.recorded_saved_position_ms);
        cur.recorded_saved_position_ms = cur.recorded_saved_position_ms.max(pos);
        let duration = cur.duration_ms;
        let (url, listener) = (url.clone(), listener.to_owned());
        let lib = self.lib();
        let episode = crate::podcasts::episode_id(&url);
        let mut saved = std::collections::HashSet::new();
        for id in self.group(m) {
            let owner = if id == m { listener.clone() } else { self.server.listener_key(&id) };
            if !saved.insert(owner.clone()) {
                continue;
            }
            if let Some(episode) = episode {
                let saved = if ended { pos.max(duration) } else { pos };
                crate::podcasts::save_progress(&lib, &owner, episode, u64::from(saved), listened);
            } else {
                crate::plugins::radio::save_progress(&lib.db, &owner, &url, pos, duration, listened, ended);
            }
        }
    }

    pub(super) fn book_save(&mut self, m: &str) {
        self.album_save(m, false);
        self.recorded_save(m, false);
        self.save_book_position(m, false);
    }

    // A short story can finish between periodic saves. At a natural end the
    // last player report can still be several seconds shy of the chapter end.
    pub(super) fn save_book_position(&mut self, m: &str, ended: bool) {
        let Some(cur) = self.players.get(m).and_then(|p| p.cur.as_ref()) else { return };
        let Some((album, before)) = cur.book else { return };
        let Item::Track(track) = cur.item else { return };
        if ended && !cur.started { return; }
        let offset = if ended && cur.duration_ms > 0 { cur.duration_ms } else { self.elapsed_ms(m) };
        let book_ms = before + u64::from(offset);
        let lib = self.lib();
        for id in self.group(m) {
            lib.save_book_progress(&self.server.listener_key(&id), album, track, offset, book_ms);
        }
        // Listening session ("night") for the master.
        let p = self.players.get_mut(m).unwrap();
        let now = Instant::now();
        let fresh = match p.book_session {
            Some((sid, a, last)) if a == album && now.duration_since(last) < SESSION_GAP => {
                lib.update_book_session(sid, book_ms);
                Some((sid, a, now))
            }
            _ => {
                let from = p.book_listen_from.take().unwrap_or(book_ms).min(book_ms);
                lib.start_book_session(&self.server.listener_key(m), album, from).and_then(|sid| {
                    lib.update_book_session(sid, book_ms);
                    Some((sid, album, now))
                })
            }
        };
        p.book_session = fresh;
    }

    /// Called every second: save positions while playing.
    pub(super) fn book_tick(&mut self, n: u64) {
        if !n.is_multiple_of(40) {
            return; // every ~10 s
        }
        let masters: Vec<String> = self
            .players
            .iter()
            .filter(|(id, p)| {
                self.master_of(id) == **id
                    && p.mode == Mode::Play
                    && p.cur.as_ref().is_some_and(|c| c.started && (c.book.is_some() || c.recorded_listener.is_some() || c.album_listener.is_some()))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for m in masters {
            self.book_save(&m);
        }
    }

    /// Play a book from `book_ms` (ms into the book).
    fn book_play(&mut self, id: &str, album: u32, book_ms: u64, timers: &[(String, Instant)]) -> Result<String, String> {
        let lib = self.lib();
        let parts = lib.book_parts(album);
        if parts.is_empty() {
            return Err("That book has no playable parts".into());
        }
        let (idx, offset) = Library::book_locate(&parts, book_ms);
        let items: Vec<Item> = parts.iter().map(|p| Item::Track(p.track_id)).collect();
        let m = self.master_of(id);
        if let Some(p) = self.players.get_mut(&m) {
            // A book is listened to in order.
            if p.shuffle > 0 {
                p.queue.set_shuffle(false, None);
                p.shuffle = 0;
            }
            p.repeat = 0;
        }
        self.replace_queue(id, items, idx, false)?;
        let context = &mut self.players.get_mut(&m).unwrap().queue.context;
        context.key = format!("book:{album}");
        context.source = lib.album(album).map(|album| album.title).unwrap_or_default();
        for (member, end) in timers {
            let p = self.players.get_mut(member).unwrap();
            p.bedtime_end = Some(*end);
            p.bedtime_volume_active = true;
            self.mark(member);
            self.send_bedtime_volume(member);
        }
        if let Err(e) = self.start_item(id, idx, offset) {
            for (member, _) in timers {
                self.end_bedtime(member);
            }
            return Err(e);
        }
        if let Some(p) = self.players.get_mut(&m) {
            // A new sitting: the session starts here.
            p.book_session = None;
            p.book_listen_from = Some(book_ms);
        }
        Ok(hms(book_ms))
    }

    /// Where this player should resume a book: its saved position, if any.
    pub fn book_resume_ms(&self, id: &str, album: u32) -> u64 {
        self.lib().book_progress(&self.server.listener_key(&self.master_of(id)), album).map(|p| p.book_ms).unwrap_or(0)
    }

    /// Seek on the book's timeline so skips continue across chapter boundaries.
    pub fn cmd_book_seek(&mut self, id: &str, ms: i64, relative: bool) -> Result<(), String> {
        let lib = self.lib();
        let master = self.master_of(id);
        let player = self.players.get(&master).ok_or("Unknown player")?;
        let index = player.cur.as_ref().map_or(player.index, |cur| cur.pos);
        let Some(Item::Track(track)) = player.queue.get(index) else { return Err("No audiobook selected".into()) };
        let (album, chapter_start) = lib.book_of_track(*track).ok_or("No audiobook selected")?;
        let parts = lib.book_parts(album);
        let last = parts.last().ok_or("No chapters found")?;
        let end = last.start_ms + u64::from(last.duration_ms);
        let current = if player.cur.is_some() { chapter_start + u64::from(self.elapsed_ms(&master)) } else {
            lib.book_progress(&self.server.listener_key(&master), album).map_or(chapter_start, |progress| progress.book_ms)
        };
        let base = if relative { current as i64 } else { 0 };
        let target = (base.saturating_add(ms).max(0) as u64).min(end.saturating_sub(1));
        let (chapter, offset) = Library::book_locate(&parts, target);
        let item = Item::Track(parts[chapter].track_id);
        self.item_allowed(&item, &self.active_members(&master)).map_err(|denial| denial.message().to_string())?;
        if let Some((pos, _)) = player.queue.iter().enumerate().filter(|(_, queued)| **queued == item)
            .min_by_key(|(pos, _)| pos.abs_diff(index))
        {
            return self.start_item(id, pos, offset);
        }

        // A chapter may have been played on its own, without the rest of the book in the queue.
        let timers: Vec<_> = self.group(&master).into_iter().filter_map(|id| self.players[&id].bedtime_end.map(|end| (id, end))).collect();
        self.book_save(&master);
        self.book_play(id, album, target, &timers)?;
        Ok(())
    }

    /// Start explicit audiobook playback, switching to bedtime during the evening.
    pub fn cmd_book_play(&mut self, id: &str, album: u32, position: Option<u64>) -> Result<serde_json::Value, String> {
        let last = position.unwrap_or_else(|| self.book_resume_ms(id, album));
        if self.server.bedtime_now(&self.master_of(id)) {
            let message = self.start_bedtime(id, album, last, position.is_none())?;
            Ok(json!({"message": message}))
        } else {
            self.book_play(id, album, last, &[]).map(|at| json!({"resumed_at": at}))
        }
    }

    pub fn cmd_bedtime(&mut self, id: &str, album: u32, from_ms: Option<u64>) -> Result<String, String> {
        let last = from_ms.unwrap_or_else(|| self.book_resume_ms(id, album));
        self.start_bedtime(id, album, last, true)
    }

    fn start_bedtime(&mut self, id: &str, album: u32, last: u64, recap: bool) -> Result<String, String> {
        let lib = self.lib();
        let book = lib.album(album).filter(|a| a.kind == crate::library::Kind::Audiobook).ok_or("Unknown book")?;
        let (recap_min, new_min) = self.server.bedtime_minutes(&self.master_of(id));
        // A second go tonight carries on where the last one stopped.
        let extend = lib.bedtime_tonight(&self.server.listener_key(&self.master_of(id)), album);
        let recap = recap && !extend;
        let start = if recap { last.saturating_sub(u64::from(recap_min) * 60_000) } else { last };
        let story = Duration::from_millis(last - start + u64::from(new_min) * 60_000);
        // Parental rules always win: the story ends when listening time does
        // if that comes first.
        let now = chrono::Utc::now().timestamp();
        let cut = self.parental_deadline(id).filter(|until| *until - now < story.as_secs() as i64);
        let total = cut.map_or(story, |until| Duration::from_secs(until.saturating_sub(now).max(0) as u64));
        let label = self.book_play(id, album, start, &[(id.to_string(), Instant::now() + total)])?;
        let listener = self.server.listener_key(&self.master_of(id));
        if let Err(e) = lib.set_bedtime_book(&listener, album, false) {
            tracing::error!("saving current bedtime book: {e}");
        }
        let mut msg = format!("{}: {} from {label}, for {} minutes", if extend { "Bedtime extended" } else { "Bedtime story" },
            book.title, total.as_secs().div_ceil(60));
        if let Some(until) = cut.and_then(|t| chrono::Local.timestamp_opt(t, 0).single()) {
            msg.push_str(&format!(", until listening time ends at {}", until.format("%H:%M")));
        }
        tracing::info!("{id}: {msg}");
        self.notify(id, &["bedtime", "start", &book.title]);
        Ok(msg)
    }

    /// When parental rules next stop this player (unix seconds): a parent's
    /// stop timer, the end of its listening window or its daily limit.
    fn parental_deadline(&self, id: &str) -> Option<i64> {
        let now = chrono::Utc::now().timestamp();
        let timer = self.server.state.lock().players.get(id).and_then(|p| {
            if p.bedtime_off_until.is_some_and(|until| now < until) {
                Some(now)
            } else {
                p.stop_at.filter(|_| p.resume_at.is_none_or(|r| r > now)).map(|s| s.max(now))
            }
        });
        let rules = self.server.profile_for_player(id)
            .and_then(|(_, profile)| profile.allowed_until(chrono::Local::now(), self.listened_today(id)));
        timer.into_iter().chain(rules).min()
    }

    /// Called every second: end bedtime stories when their time is up.
    pub(super) fn bedtime_tick(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self.players.iter().filter(|(id, p)| {
            p.bedtime_end.is_some_and(|t| now >= t)
                && !self.fades.get(&self.master_of(id)).is_some_and(|f| f.targets.iter().any(|(target, _)| target == *id))
        }).map(|(id, _)| id.clone()).collect();
        for id in due {
            let profile = self.server.profile_for_player(&id).map(|(_, profile)| profile);
            if profile.is_some() {
                let until = crate::parental::next_morning(chrono::Utc::now().timestamp());
                self.server.state.lock().players.entry(id.clone()).or_default().bedtime_off_until = Some(until);
                self.server.mark_dirty();
            }
            let m = self.master_of(&id);
            let playing = self.players.get(&m).map(|p| p.mode == Mode::Play).unwrap_or(false);
            let fade = profile.map(|p| p.fade_secs).filter(|f| *f > 0).unwrap_or(30);
            if playing && !self.fades.contains_key(&m) {
                let members = self.active_members(&m);
                self.begin_time_up(&m, members, vec![(id.clone(), TimeUp { denied: Denied::Bedtime, power_off: true, fade_secs: fade })]);
            } else {
                self.force_off(&id, Denied::Bedtime.message());
            }
        }
    }

    pub(super) fn end_bedtime(&mut self, id: &str) {
        if let Some(p) = self.players.get_mut(id) {
            p.bedtime_end = None;
        }
        self.mark(id);
        self.restore_bedtime_volume(id);
    }

    pub(super) fn restore_bedtime_volume(&mut self, id: &str) {
        if self.players.get_mut(id).is_some_and(|p| std::mem::take(&mut p.bedtime_volume_active)) {
            self.mark(id);
            self.send_bedtime_volume(id);
        }
    }

    fn send_bedtime_volume(&mut self, id: &str) {
        if !self.players[id].local_volume() {
            self.send_volume(id, self.output_volume(id));
            self.notify(id, &["mixer", "volume"]);
        }
    }
}
