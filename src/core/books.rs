//! Audiobook playback: per-player position memory, listening sessions
//! ("nights") and the bedtime story.
//!
//! Bedtime: replay the last `recap` minutes of what this player listened to
//! last time, carry on for `new` more minutes, then fade out and switch off.
//! Someone who knows how soon they fall asleep starts that long after they
//! last touched the player instead. The minutes are the listener's own
//! preferences (src/prefs.rs).

use super::*;
use crate::library::books::hms;
use chrono::{TimeZone, Timelike};

/// Leaving the story playing this long settles where it starts.
const PICK_SETTLES: Duration = Duration::from_secs(5 * 60);
/// Looking for the place ends after this long, whatever happens.
const PICK_LASTS: Duration = Duration::from_secs(30 * 60);

/// A bedtime story has started, and the listener can look through what
/// played last time for the place they remember.
#[derive(serde::Serialize)]
pub struct BedtimePick {
    #[serde(skip)]
    pub album: u32,
    /// The stretch to look through, in book time.
    pub from_ms: u64,
    pub to_ms: u64,
    /// Where the listener last did something, and so was still awake.
    pub touched_ms: u64,
    /// When it stopped (unix seconds).
    pub ended: i64,
    /// How long the story lasts, to start again from the chosen place.
    #[serde(skip)]
    story: Duration,
    /// How long it has played since the listener last did something.
    #[serde(skip)]
    played: Duration,
    #[serde(skip)]
    since: Instant,
}

/// Start a new listening session if the last update was this long ago.
const SESSION_GAP: Duration = Duration::from_secs(30 * 60);

/// Where a bedtime story starts. `last`: where the book got to; `touched`:
/// where the listener last did something; `asleep`: their minutes from there
/// to falling asleep; `recap`: the minutes to go back otherwise, if any.
/// A book that ran out is the same: `last` is then its end.
fn story_start(last: u64, touched: Option<u64>, asleep: Option<u32>, recap: Option<u32>) -> u64 {
    match touched.zip(asleep).map(|(at, min)| at + u64::from(min) * 60_000) {
        Some(at) if at < last => at,
        // Still awake when it stopped, as far as anyone can tell.
        Some(_) if recap.is_none() => last,
        _ => last.saturating_sub(u64::from(recap.unwrap_or(0)) * 60_000),
    }
}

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
        let listener = self.server.listener_key(m);
        let p = self.players.get_mut(m).unwrap();
        let now = Instant::now();
        let touched = std::mem::take(&mut p.book_touched);
        let fresh = match p.book_session {
            Some((sid, a, last)) if a == album && now.duration_since(last) < SESSION_GAP => {
                lib.update_book_session(sid, book_ms);
                Some((sid, a, now))
            }
            _ => {
                let from = p.book_listen_from.take();
                // Nobody started this one: it carried on through a restart.
                let open = from.is_none().then(|| lib.open_book_session(&listener, album, book_ms, SESSION_GAP.as_secs() as i64)).flatten();
                open.or_else(|| lib.start_book_session(&listener, album, from.unwrap_or(book_ms).min(book_ms))).and_then(|sid| {
                    lib.update_book_session(sid, book_ms);
                    Some((sid, album, now))
                })
            }
        };
        p.book_session = fresh;
        if let Some((sid, ..)) = fresh.filter(|_| touched) {
            lib.touch_book_session(sid, book_ms);
        }
    }

    /// The listener did something to a book that's playing: resumed it,
    /// skipped or moved. Pausing or stopping doesn't count, as someone who
    /// wakes in the night to switch it off had been asleep.
    pub fn book_touched(&mut self, id: &str) {
        let m = self.master_of(id);
        let Some(p) = self.players.get_mut(&m) else { return };
        if p.mode == Mode::Play && p.cur.as_ref().is_some_and(|c| c.book.is_some()) {
            p.book_touched = true;
            if let Some(pick) = &mut p.bedtime_pick { pick.played = Duration::ZERO; }
        }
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
            let message = self.start_bedtime(id, album, last, position.is_none(), position.is_none())?;
            Ok(json!({"message": message}))
        } else {
            self.book_play(id, album, last, &[]).map(|at| json!({"resumed_at": at}))
        }
    }

    pub fn cmd_bedtime(&mut self, id: &str, album: u32, from_ms: Option<u64>) -> Result<String, String> {
        let last = from_ms.unwrap_or_else(|| self.book_resume_ms(id, album));
        self.start_bedtime(id, album, last, true, from_ms.is_none())
    }

    fn start_bedtime(&mut self, id: &str, album: u32, last: u64, recap: bool, pick: bool) -> Result<String, String> {
        let lib = self.lib();
        let book = lib.album(album).filter(|a| a.kind == crate::library::Kind::Audiobook).ok_or("Unknown book")?;
        let (recap_min, new_min) = self.server.bedtime_minutes(&self.master_of(id));
        // A second go tonight carries on where the last one stopped.
        let listener = self.server.listener_key(&self.master_of(id));
        // (unless it finished: then there's nothing to carry on with).
        let extend = lib.bedtime_tonight(&listener, album) && crate::library::books::unfinished(last, u64::from(book.duration_ms));
        // What played last time, to find the place in, if it led to here.
        let heard = lib.last_listen(&listener, album).filter(|(_, to, _)| pick && to.abs_diff(last) < 5 * 60_000);
        let asleep = self.server.bedtime_asleep(&self.master_of(id)).filter(|_| heard.is_some());
        let start = story_start(last, heard.map(|(touched, ..)| touched), asleep, (recap && !extend).then_some(recap_min));
        // Going back to where they fell asleep can be hours: those aren't added.
        let again = if asleep.is_some() { 0 } else { last - start };
        let story = Duration::from_millis(again + u64::from(new_min) * 60_000);
        // Nothing to look through when it simply carries on.
        let heard = heard.filter(|_| !extend || start < last);
        // Parental rules always win: the story ends when listening time does
        // if that comes first.
        let now = chrono::Utc::now().timestamp();
        let cut = self.parental_deadline(id).filter(|until| *until - now < story.as_secs() as i64);
        let total = cut.map_or(story, |until| Duration::from_secs(until.saturating_sub(now).max(0) as u64));
        let label = self.book_play(id, album, start, &[(id.to_string(), Instant::now() + total)])?;
        let m = self.master_of(id);
        self.players.get_mut(&m).unwrap().bedtime_pick = heard.map(|(touched_ms, to, ended)| BedtimePick {
            album, from_ms: touched_ms.min(start), to_ms: to.max(last), touched_ms, ended, story,
            played: Duration::ZERO, since: Instant::now(),
        });
        let listener = self.server.listener_key(&m);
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

    /// The listener has found their place: the story starts from here, so it
    /// lasts as long as it would have from the start.
    pub fn confirm_bedtime(&mut self, id: &str) -> Result<(), String> {
        let m = self.master_of(id);
        let Some(pick) = self.players.get_mut(&m).and_then(|p| p.bedtime_pick.take()) else { return Ok(()) };
        for member in self.group(&m) {
            if self.players[&member].bedtime_end.is_none() { continue; }
            let left = self.parental_deadline(&member)
                .map(|until| Duration::from_secs(until.saturating_sub(chrono::Utc::now().timestamp()).max(0) as u64));
            self.players.get_mut(&member).unwrap().bedtime_end = Some(Instant::now() + left.map_or(pick.story, |left| left.min(pick.story)));
        }
        self.book_touched(&m);
        self.pick_done(&m);
        Ok(())
    }

    fn pick_done(&mut self, m: &str) {
        for member in self.group(m) {
            self.mark(&member);
            self.notify(&member, &["bedtime", "confirm"]);
        }
    }

    /// Called every second: a story left playing has found its place.
    fn pick_tick(&mut self) {
        let mut settled = vec![];
        for (id, p) in &mut self.players {
            let Some(pick) = &mut p.bedtime_pick else { continue };
            if p.mode == Mode::Play { pick.played += Duration::from_secs(1); }
            let elsewhere = p.cur.as_ref().is_some_and(|c| c.book.is_none_or(|(album, _)| album != pick.album));
            if elsewhere || pick.played >= PICK_SETTLES || pick.since.elapsed() >= PICK_LASTS {
                p.bedtime_pick = None;
                settled.push(id.clone());
            }
        }
        for id in settled { self.pick_done(&id); }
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
        self.pick_tick();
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
            p.bedtime_pick = None;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Format, Kind, scan::{self, RawTrack}};
    use std::path::PathBuf;

    const PLAYER: &str = "02:aa:00:00:00:02";

    #[test]
    fn where_a_story_starts() {
        const MIN: u64 = 60_000;
        // Going back from where it stopped, or carrying on.
        assert_eq!(story_start(120 * MIN, Some(30 * MIN), None, Some(20)), 100 * MIN);
        assert_eq!(story_start(120 * MIN, Some(30 * MIN), None, None), 120 * MIN);
        // Asleep ten minutes after touching it, tonight or the night before.
        assert_eq!(story_start(120 * MIN, Some(30 * MIN), Some(10), Some(20)), 40 * MIN);
        assert_eq!(story_start(120 * MIN, Some(30 * MIN), Some(10), None), 40 * MIN);
        // Stopped before that: still awake.
        assert_eq!(story_start(35 * MIN, Some(30 * MIN), Some(10), None), 35 * MIN);
        assert_eq!(story_start(120 * MIN, None, Some(10), Some(20)), 100 * MIN);
    }

    #[tokio::test]
    async fn finding_the_place_at_bedtime() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-bedtime-{}", crate::security::random_hex(8)));
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(run(server.clone(), core));
        let lib = &server.lib;
        let chapter = RawTrack {
            path: PathBuf::from("/test/Novel/1.mp3"), title: "Part 1".into(), kind: Some(Kind::Audiobook), album: "Novel".into(),
            artists: vec!["Author".into()], album_artists: vec!["Author".into()], track_no: 1, duration_ms: 36_000_000,
            format: Some(Format::Mp3), ..Default::default()
        };
        lib.db.write(|c| scan::apply(c, &[(PathBuf::from("/test/Novel"), Kind::Audiobook)], vec![chapter], &[])).unwrap();
        let book: u32 = lib.db.read(|c| c.query_row("SELECT id FROM albums", [], |r| r.get(0))).unwrap();
        let track = lib.album_track_ids(book)[0];
        let _rx = server.call(|c| {
            let (tx, rx) = mpsc::channel(256);
            c.on_connect(Helo { device_id: 12, mac: PLAYER.into(), caps: vec!["mp3".into()], ..Default::default() },
                1, tx, "127.0.0.1".parse().unwrap());
            rx
        }).await;
        // Two nights ago they started at 0:10:00, resumed at 0:30:00, and it stopped at 2:00:00.
        const MIN: u64 = 60_000;
        let session = lib.start_book_session(PLAYER, book, 10 * MIN).unwrap();
        lib.touch_book_session(session, 30 * MIN);
        lib.update_book_session(session, 120 * MIN);
        lib.db.write(|c| c.execute("UPDATE book_sessions SET ended = ended - 172800, started = started - 180000", [])).unwrap();
        lib.save_book_progress(PLAYER, book, track, 120 * MIN as u32, 120 * MIN);

        let rpc = async |cmd: &[&str]| {
            let args: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
            crate::commands::execute(&server, &Default::default(), Some(PLAYER), &args).await.unwrap()
        };
        let last_night = async || rpc(&["status", "-", "1"]).await["audiobook"]["last_night"].clone();
        rpc(&["bedtime", &format!("album_id:{book}")]).await;
        let shown = last_night().await;
        assert_eq!((shown["from_ms"].as_u64(), shown["touched_ms"].as_u64(), shown["to_ms"].as_u64()),
            (Some(30 * MIN), Some(30 * MIN), Some(120 * MIN)));
        // It starts the usual 20 minutes back.
        let place = async || server.call(|c| c.book_position(PLAYER).unwrap().1 / MIN).await;
        assert_eq!(place().await, 100);

        // Moving keeps it open and starts the five minutes again.
        server.call(|c| c.players.get_mut(PLAYER).unwrap().bedtime_pick.as_mut().unwrap().played = PICK_SETTLES - Duration::from_secs(2)).await;
        rpc(&["bookseek", &(45 * MIN).to_string()]).await;
        assert_eq!(place().await, 45);
        assert!(server.call(|c| c.players[PLAYER].bedtime_pick.as_ref().unwrap().played < Duration::from_secs(5)).await);
        // Confirming gives a whole story from here and notes the place.
        server.call(|c| c.players.get_mut(PLAYER).unwrap().bedtime_end = Some(Instant::now() + Duration::from_secs(60))).await;
        rpc(&["bedtime", "confirm"]).await;
        assert!(last_night().await.is_null());
        let left = server.call(|c| c.players[PLAYER].bedtime_end.unwrap() - Instant::now()).await;
        assert!(left > Duration::from_secs(119 * 60), "{left:?}");
        let touched = server.call(|c| {
            c.players.get_mut(PLAYER).unwrap().cur.as_mut().unwrap().started = true;
            c.save_book_position(PLAYER, false);
            c.lib().db.read(|c| c.query_row("SELECT touched_ms FROM book_sessions ORDER BY id DESC LIMIT 1", [], |r| r.get::<_, Option<i64>>(0))).unwrap()
        }).await;
        assert_eq!(touched.map(|ms| ms as u64 / MIN), Some(45));

        // Left alone, it settles by itself.
        server.call(move |c| {
            c.players.get_mut(PLAYER).unwrap().bedtime_pick = Some(BedtimePick { album: book, from_ms: 0, to_ms: 1, touched_ms: 0, ended: 0,
                story: Duration::ZERO, played: PICK_SETTLES - Duration::from_secs(1), since: Instant::now() });
            c.pick_tick();
            assert!(c.players[PLAYER].bedtime_pick.is_none());
        }).await;
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}
