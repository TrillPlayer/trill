//! Per-player parental controls.
//!
//! A *profile* is assigned to one or more players. Enforcement is layered:
//! * **Hard** (server-side, cannot be bypassed by any app): every item is
//!   checked right before it is streamed to the player; blocked items are
//!   skipped. Volume is clamped. Listening schedules and daily limits stop
//!   playback and refuse to start it.
//! * **Soft**: library browsing/search requests that identify the player get a
//!   filtered view, so blocked content never shows up in the first place.

use chrono::{Datelike, Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Window {
    /// 0 = Monday .. 6 = Sunday. Empty = every day.
    #[serde(default)]
    pub days: Vec<u8>,
    /// "HH:MM"
    pub start: String,
    /// "HH:MM"; may be earlier than start to wrap past midnight.
    pub end: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Profile {
    pub block_explicit: bool,
    /// Explicit music is allowed while a signed-in adult is in charge of the
    /// player (they started what's playing from their own device).
    pub adults_allow_explicit: bool,
    /// "Only allow": if either list has entries, a song must be by one of
    /// these artists OR carry one of these tags (genres).
    pub allowed_genres: Vec<String>,
    pub allowed_artists: Vec<String>,
    /// "Never allow": songs by these artists or with these tags.
    pub blocked_genres: Vec<String>,
    pub blocked_artists: Vec<String>,
    /// Whitelist of folders (path prefixes).
    pub allowed_folders: Vec<String>,
    /// No longer used (kept so old rule sets still load).
    #[serde(skip_serializing)]
    pub blocked_folders: Vec<String>,
    pub max_volume: Option<u8>,
    /// Allowed listening windows; empty = any time.
    pub schedule: Vec<Window>,
    pub daily_limit_min: Option<u32>,
    /// Allow internet radio and remote streams.
    pub allow_remote: bool,
    /// Older rule sets use the live radio setting for recorded programmes too.
    pub allow_podcasts: Option<bool>,
    /// Older rule sets use the explicit music setting for recorded programmes too.
    pub block_explicit_podcasts: Option<bool>,
    /// Hide and block the audiobook library entirely.
    pub block_audiobooks: bool,
    /// Allow every audiobook when neither the listener nor the rule sets an age.
    #[serde(default)]
    pub all_audiobooks: bool,
    /// Optional age ceiling shared by everyone using this rule set.
    pub maximum_book_age: Option<u8>,
    /// Renaming, syncing and other settings changes on these players need the
    /// a signed-in admin.
    pub lock_settings: bool,
    /// When time is up (schedule, daily limit), switch the player off and
    /// refuse to switch back on until listening is allowed again.
    pub power_off: bool,
    /// Fade out over this many seconds instead of cutting off abruptly.
    pub fade_secs: u8,
    /// The child's own phones/tablets (IP or MAC addresses). Requests from
    /// them can only control players using this rule set, and only see
    /// this rule set's music.
    pub controllers: Vec<String>,
}

fn parse_hm(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

impl Window {
    pub fn contains(&self, weekday: u8, t: NaiveTime) -> bool {
        let (Some(s), Some(e)) = (parse_hm(&self.start), parse_hm(&self.end)) else { return false };
        let day_ok = |d: u8| self.days.is_empty() || self.days.contains(&d);
        if s <= e {
            day_ok(weekday) && t >= s && t < e
        } else {
            // wraps midnight: [s, 24:00) on day d, [00:00, e) on day d+1
            (day_ok(weekday) && t >= s) || (day_ok((weekday + 6) % 7) && t < e)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Denied {
    Schedule,
    DailyLimit,
    Content,
    Remote,
    Station,
    Plugin,
    Podcasts,
    Timer,
    Bedtime,
}

impl Denied {
    pub fn message(&self) -> &'static str {
        match self {
            Denied::Schedule => "Listening is not allowed at this time",
            Denied::DailyLimit => "Daily listening limit reached",
            Denied::Content => "Blocked by parental controls",
            Denied::Plugin => "This media plugin is unavailable",
            Denied::Remote => "Internet streams are blocked by parental controls",
            Denied::Station => "This internet radio station is unavailable",
            Denied::Podcasts => "Recorded programmes are blocked by parental controls",
            Denied::Timer => "Listening time is over for now",
            Denied::Bedtime => "Bedtime story finished, goodnight",
        }
    }
}

impl Profile {
    pub fn audiobook_age(&self, listener_age: Option<u8>) -> Option<u8> {
        listener_age.into_iter().chain(self.maximum_book_age).min()
            .or_else(|| (!self.all_audiobooks).then_some(0))
    }

    pub fn allows_podcasts(&self) -> bool {
        self.allow_podcasts.unwrap_or(self.allow_remote)
    }

    pub fn blocks_explicit_podcasts(&self) -> bool {
        self.block_explicit_podcasts.unwrap_or(self.block_explicit)
    }

    pub fn is_unrestricted(&self) -> bool {
        !self.block_explicit
            && self.allowed_genres.is_empty()
            && self.allowed_artists.is_empty()
            && self.blocked_genres.is_empty()
            && self.blocked_artists.is_empty()
            && self.allowed_folders.is_empty()
            && !self.block_audiobooks
            && self.all_audiobooks
    }

    pub fn time_allowed(&self, now: chrono::DateTime<Local>) -> bool {
        if self.schedule.is_empty() {
            return true;
        }
        let wd = now.weekday().num_days_from_monday() as u8;
        let t = NaiveTime::from_hms_opt(now.hour(), now.minute(), now.second()).unwrap();
        self.schedule.iter().any(|w| w.contains(wd, t))
    }

    /// When listening has to stop (unix seconds), looking up to two days
    /// ahead: the end of the current listening window or the moment the
    /// daily limit runs out, whichever comes first. `None` when neither
    /// applies in that time.
    pub fn allowed_until(&self, now: chrono::DateTime<Local>, listened_secs_today: u32) -> Option<i64> {
        let limit = self.daily_limit_min
            .map(|lim| now.timestamp() + i64::from((lim * 60).saturating_sub(listened_secs_today)));
        let window = if self.schedule.is_empty() {
            None
        } else if !self.time_allowed(now) {
            Some(now.timestamp())
        } else {
            // Windows start and end on whole minutes: try each one in turn.
            let first = now.timestamp() - i64::from(now.second()) + 60;
            (0..2 * 24 * 60).map(|m| first + m * 60).find(|&t| {
                use chrono::TimeZone;
                Local.timestamp_opt(t, 0).single().is_some_and(|at| !self.time_allowed(at))
            })
        };
        limit.into_iter().chain(window).min()
    }

    pub fn check_time(&self, listened_secs_today: u32) -> Result<(), Denied> {
        if !self.time_allowed(Local::now()) {
            return Err(Denied::Schedule);
        }
        if let Some(lim) = self.daily_limit_min
            && listened_secs_today >= lim * 60 {
                return Err(Denied::DailyLimit);
            }
        Ok(())
    }
}

/// A one-off "stop at" timer set by a parent on a player: playback stops
/// (and the player switches off) at `stop_at`, and stays blocked until
/// `resume_at` (unix seconds).
pub fn timer_blocks(stop_at: Option<i64>, resume_at: Option<i64>, now: i64) -> bool {
    match (stop_at, resume_at) {
        (Some(s), Some(r)) => now >= s && now < r,
        (Some(s), None) => now >= s,
        _ => false,
    }
}

/// Default "keep it off until": the next 06:00 after `stop_at`.
pub fn next_morning(stop_at: i64) -> i64 {
    use chrono::TimeZone;
    let t = Local.timestamp_opt(stop_at, 0).single().unwrap_or_else(Local::now);
    let mut d = t.date_naive();
    if t.time() >= NaiveTime::from_hms_opt(6, 0, 0).unwrap() {
        d = d.succ_opt().unwrap_or(d);
    }
    Local
        .from_local_datetime(&d.and_hms_opt(6, 0, 0).unwrap())
        .earliest()
        .map(|x| x.timestamp())
        .unwrap_or(stop_at + 8 * 3600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers() {
        assert!(!timer_blocks(Some(100), Some(200), 99));
        assert!(timer_blocks(Some(100), Some(200), 100));
        assert!(!timer_blocks(Some(100), Some(200), 200));
        assert!(timer_blocks(Some(100), None, 1_000_000));
        let stop = chrono::Local::now().timestamp();
        let m = next_morning(stop);
        assert!(m > stop && m - stop <= 25 * 3600);
    }

    #[test]
    fn allowed_until() {
        use chrono::TimeZone;
        let at = |h, m| Local.with_ymd_and_hms(2026, 12, 12, h, m, 30).single().unwrap();
        let kids = Profile { schedule: vec![Window { days: vec![], start: "07:00".into(), end: "21:00".into() }], ..Default::default() };
        // Bedtime at 20:24 must stop at 21:00, not two hours later.
        assert_eq!(kids.allowed_until(at(20, 24), 0), Some(at(21, 0).timestamp() - 30));
        assert_eq!(kids.allowed_until(at(21, 5), 0), Some(at(21, 5).timestamp()));
        let limited = Profile { daily_limit_min: Some(60), ..kids.clone() };
        assert_eq!(limited.allowed_until(at(20, 0), 50 * 60), Some(at(20, 10).timestamp()));
        assert_eq!(Profile::default().allowed_until(at(20, 0), 0), None);
        // Back-to-back windows count as one.
        let late = Profile { schedule: vec![
            Window { days: vec![], start: "07:00".into(), end: "21:00".into() },
            Window { days: vec![], start: "21:00".into(), end: "22:30".into() },
        ], ..Default::default() };
        assert_eq!(late.allowed_until(at(20, 24), 0), Some(at(22, 30).timestamp() - 30));
    }

    #[test]
    fn windows() {
        let w = Window { days: vec![], start: "07:00".into(), end: "19:00".into() };
        assert!(w.contains(0, NaiveTime::from_hms_opt(8, 0, 0).unwrap()));
        assert!(!w.contains(0, NaiveTime::from_hms_opt(20, 0, 0).unwrap()));
        let night = Window { days: vec![4], start: "22:00".into(), end: "01:00".into() }; // Fri night
        assert!(night.contains(4, NaiveTime::from_hms_opt(23, 0, 0).unwrap()));
        assert!(night.contains(5, NaiveTime::from_hms_opt(0, 30, 0).unwrap())); // early Sat
        assert!(!night.contains(5, NaiveTime::from_hms_opt(23, 0, 0).unwrap()));
    }
}
