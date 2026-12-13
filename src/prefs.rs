//! Personal preferences: each signed-in person's own settings, kept in the
//! database (`user_prefs`, one JSON document per person). Server settings
//! stay in the config file and player settings with the player; these are
//! the knobs that follow a person from player to player.
//!
//! Where a preference is "unset" (`None`) the player's own setting applies,
//! so nothing changes for anyone until they choose otherwise.

use crate::library::Db;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS user_prefs(user_id INTEGER PRIMARY KEY, prefs TEXT NOT NULL);";

/// The default hour audiobooks turn into bedtime stories.
pub const BEDTIME_FROM_HOUR: u8 = 19;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Prefs {
    // ---- Queue
    /// What clicking a song in a list does: "play" (play from this song
    /// on), "play_one" (just this song), "next", "add" or "menu".
    pub track_click: String,
    /// DJ mode for queues this person starts; `None` = the player's setting.
    pub new_queue_dj: Option<bool>,
    /// Protect queues this person starts; `None` = leave the player as it is.
    pub new_queue_protected: Option<bool>,
    /// Ask before something replaces a queue that has things in it.
    pub confirm_replace: bool,

    // ---- Bedtime
    /// When the bedtime reminder appears ("HH:MM"); `None` = 19:00 for
    /// children, 21:00 for everyone else.
    pub bedtime_reminder: Option<String>,
    /// From this hour (until 6am) playing an audiobook starts a bedtime
    /// story; `None` = never by itself, only from "Bedtime story".
    pub bedtime_from_hour: Option<u8>,
    /// Bedtime story minutes: how far back to start, and how long to play
    /// on. `None` = the player's setting.
    pub bedtime_recap_min: Option<u32>,
    pub bedtime_new_min: Option<u32>,

    // ---- This app
    /// "auto", "light" or "dark".
    pub theme: String,
    /// Where the app opens: "music", "books", "radio" or "now".
    pub start_page: String,
    /// The player to control when the app opens; `None` = the last one used
    /// on that device.
    pub home_player: Option<String>,

    // ---- Coming soon: stored, not used yet.
    pub max_volume: Option<u8>,
    pub sleep_timer_min: u32,
    pub fade_in: bool,
    pub hide_explicit: bool,
    pub sort_ignore_articles: bool,
    pub clock: String,
    pub scrobble: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            track_click: "play".into(),
            new_queue_dj: None,
            new_queue_protected: None,
            confirm_replace: false,
            bedtime_reminder: None,
            bedtime_from_hour: Some(BEDTIME_FROM_HOUR),
            bedtime_recap_min: None,
            bedtime_new_min: None,
            theme: "auto".into(),
            start_page: "music".into(),
            home_player: None,
            max_volume: None,
            sleep_timer_min: 30,
            fade_in: false,
            hide_explicit: false,
            sort_ignore_articles: true,
            clock: "auto".into(),
            scrobble: false,
        }
    }
}

impl Prefs {
    fn validate(&self) -> Result<(), String> {
        let one_of = |name: &str, value: &str, allowed: &[&str]| {
            if allowed.contains(&value) { Ok(()) } else { Err(format!("{name} must be one of: {}", allowed.join(", "))) }
        };
        one_of("track_click", &self.track_click, &["play", "play_one", "next", "add", "menu"])?;
        one_of("theme", &self.theme, &["auto", "light", "dark"])?;
        one_of("start_page", &self.start_page, &["music", "books", "radio", "now"])?;
        one_of("clock", &self.clock, &["auto", "12", "24"])?;
        if let Some(t) = &self.bedtime_reminder
            && chrono::NaiveTime::parse_from_str(t, "%H:%M").is_err()
        {
            return Err("bedtime_reminder must be a time like 19:30".into());
        }
        if self.bedtime_from_hour.is_some_and(|h| !(12..=23).contains(&h)) {
            return Err("bedtime_from_hour must be between 12 and 23".into());
        }
        if self.bedtime_recap_min.is_some_and(|m| m > 60) {
            return Err("bedtime_recap_min must be 60 or less".into());
        }
        if self.bedtime_new_min.is_some_and(|m| !(5..=240).contains(&m)) {
            return Err("bedtime_new_min must be between 5 and 240".into());
        }
        if self.max_volume.is_some_and(|v| !(10..=100).contains(&v)) {
            return Err("max_volume must be between 10 and 100".into());
        }
        if self.sleep_timer_min > 240 {
            return Err("sleep_timer_min must be 240 or less".into());
        }
        if self.home_player.as_ref().is_some_and(|p| p.is_empty() || p.len() > 64) {
            return Err("home_player must be a player id".into());
        }
        Ok(())
    }
}

/// One person's preferences (defaults for anything they haven't set).
pub fn get(db: &Db, user: i64) -> Prefs {
    let stored: Option<String> = db
        .read(|c| c.query_row("SELECT prefs FROM user_prefs WHERE user_id = ?1", [user], |r| r.get(0)).optional())
        .ok()
        .flatten();
    let mut prefs = stored.and_then(|s| serde_json::from_str::<Prefs>(&s).ok()).unwrap_or_default();
    // The bedtime reminder time used to be kept as a setting of its own.
    if prefs.bedtime_reminder.is_none() {
        prefs.bedtime_reminder = db.get_setting(&format!("bedtime:start:{}", crate::users::user_key(user)));
    }
    prefs
}

/// The preferences of the person a `listener_key` names (`u:<id>`), if it
/// names one.
pub fn for_key(db: &Db, key: &str) -> Option<Prefs> {
    key.strip_prefix("u:").and_then(|id| id.parse().ok()).map(|id| get(db, id))
}

/// Apply a partial change (any of the fields, `null` to unset) and save.
pub fn update(db: &Db, user: i64, patch: &Value) -> Result<Prefs, String> {
    let Value::Object(changes) = patch else { return Err("Send an object of preferences".into()) };
    let mut merged = serde_json::to_value(get(db, user)).map_err(|e| e.to_string())?;
    let known = merged.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    for (key, value) in changes {
        if !known.contains(key) {
            return Err(format!("Unknown preference: {key}"));
        }
        merged[key] = value.clone();
    }
    let prefs: Prefs = serde_json::from_value(merged).map_err(|e| format!("Invalid preference: {e}"))?;
    prefs.validate()?;
    save(db, user, &prefs)?;
    Ok(prefs)
}

pub fn save(db: &Db, user: i64, prefs: &Prefs) -> Result<(), String> {
    let text = serde_json::to_string(prefs).map_err(|e| e.to_string())?;
    db.write(|c| {
        let tx = c.transaction()?;
        tx.execute("INSERT OR REPLACE INTO user_prefs(user_id, prefs) VALUES(?1, ?2)", rusqlite::params![user, text])?;
        // Now kept with the rest; the old key would only shadow it.
        tx.execute("DELETE FROM settings WHERE key = ?1", [format!("bedtime:start:{}", crate::users::user_key(user))])?;
        tx.commit()
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn db() -> (Temp, Db) {
        let dir = std::env::temp_dir().join(format!("trill-prefs-{}", crate::security::random_hex(12)));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("t.db")).unwrap();
        (Temp(dir), db)
    }

    #[test]
    fn defaults_then_partial_updates() {
        let (_d, db) = db();
        assert_eq!(get(&db, 1), Prefs::default());
        let p = update(&db, 1, &serde_json::json!({"track_click": "next", "bedtime_new_min": 45})).unwrap();
        assert_eq!(p.track_click, "next");
        assert_eq!(get(&db, 1).bedtime_new_min, Some(45));
        let p = update(&db, 1, &serde_json::json!({"bedtime_new_min": null})).unwrap();
        assert_eq!(p.bedtime_new_min, None);
        assert_eq!(p.track_click, "next");
        assert_eq!(get(&db, 2), Prefs::default());
    }

    #[test]
    fn rejects_bad_values() {
        let (_d, db) = db();
        assert!(update(&db, 1, &serde_json::json!({"track_click": "explode"})).is_err());
        assert!(update(&db, 1, &serde_json::json!({"bedtime_reminder": "25:00"})).is_err());
        assert!(update(&db, 1, &serde_json::json!({"nope": true})).is_err());
        assert!(update(&db, 1, &serde_json::json!({"bedtime_recap_min": "ten"})).is_err());
        assert_eq!(get(&db, 1), Prefs::default());
    }

    #[test]
    fn carries_over_the_old_reminder_time() {
        let (_d, db) = db();
        db.set_setting("bedtime:start:u:3", Some("19:30"));
        assert_eq!(get(&db, 3).bedtime_reminder.as_deref(), Some("19:30"));
        update(&db, 3, &serde_json::json!({"theme": "dark"})).unwrap();
        assert_eq!(db.get_setting("bedtime:start:u:3"), None);
        assert_eq!(get(&db, 3).bedtime_reminder.as_deref(), Some("19:30"));
    }
}
