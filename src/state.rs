//! Persistent server state (player prefs, parental profiles, favourites,
//! security), kept in memory and saved to the database (debounced).

use crate::library::Db;
use crate::parental::Profile;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum SavedItem {
    Path(String),
    Url { url: String, title: String },
}

impl SavedItem {
    pub fn from_item(lib: &crate::library::Library, item: &crate::queue::Item) -> Option<Self> {
        use crate::queue::Item;
        match item {
            Item::Track(id) => lib.track_path(*id).map(|path| Self::Path(path.to_string_lossy().into_owned())),
            Item::Url { url, title } => Some(Self::Url { url: url.clone(), title: title.clone() }),
        }
    }

    pub fn to_item(&self, lib: &crate::library::Library) -> Option<crate::queue::Item> {
        use crate::queue::Item;
        match self {
            Self::Path(path) => lib.find_track_by_path(std::path::Path::new(path)).map(Item::Track),
            Self::Url { url, title } => Some(Item::Url { url: url.clone(), title: title.clone() }),
        }
    }
}

/// A queue as it was just before something replaced or cleared it.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct QueueSnapshot {
    pub queue_context: crate::queue::Context,
    /// When it was saved (unix milliseconds); also its id.
    pub saved_ms: i64,
    /// What took its place: "replaced", "cleared", "restored" (an earlier one brought back) or "moved" (a queue
    /// moved here from another player).
    pub reason: String,
    pub items: Vec<SavedItem>,
    pub order: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub album_plays: Vec<Option<crate::queue::AlbumPlay>>,
    pub index: usize,
    pub position_ms: u32,
    pub repeat: u8,
    pub shuffle: u8,
    pub playing: bool,
}

/// A place to carry on playing from after a restart.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Resume {
    pub index: usize,
    pub ms: u32,
    /// When it was saved (unix ms): an old place isn't resumed.
    pub at: i64,
    /// It was paused there, so it comes back paused.
    #[serde(default)]
    pub paused: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PlayerPrefs {
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    /// Protocol model key, separate from the manufacturer's display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_model_key: Option<String>,
    /// Cast discovery ID confirmed by this TV's Cast Connect session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cast_device: Option<String>,
    pub volume: u8,
    pub muted: bool,
    pub power: bool,
    pub queue: Vec<SavedItem>,
    pub queue_order: Vec<u32>,
    pub queue_context: crate::queue::Context,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub album_plays: Vec<Option<crate::queue::AlbumPlay>>,
    pub index: usize,
    pub repeat: u8,
    pub shuffle: u8,
    /// Parental-control profile name.
    pub profile: Option<String>,
    /// Extra output latency to compensate for in sync groups (ms).
    pub sync_delay_ms: i32,
    /// 0 off, 1 track, 2 album, 3 smart.
    pub replay_gain: u8,
    /// "Don't stop the music": keep playing similar tracks at end of queue.
    pub dstm: bool,
    /// Override the player default for the current queue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_dj: Option<bool>,
    /// Persistent sync: id of the player this one follows.
    pub sync_master: Option<String>,
    /// Daily listening accounting for quotas: (yyyy-mm-dd, seconds).
    pub listened: (String, u32),
    pub crossfade_secs: u8,
    /// Bedtime story minutes, once a player setting: now each person's
    /// preference. Read only to carry old values over (prefs::migrate_player_bedtime).
    #[serde(skip_serializing)]
    pub bedtime_recap_min: u32,
    #[serde(skip_serializing)]
    pub bedtime_new_min: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bedtime_volume: Option<u8>,
    /// The person this player is usually listened to by (e.g. a child's own
    /// Radio): their progress and podcasts are used when nobody signed-in
    /// started what's playing.
    #[serde(default)]
    pub assumed_user: Option<i64>,
    /// Speech softening: 0 off, 1 light, 2 medium, 3 strong.
    #[serde(default)]
    pub soften: u8,
    /// Even out loud and quiet passages (compression), e.g. at night:
    /// 0 off, 1 gentle, 2 strong. (Was a yes/no.)
    #[serde(default, deserialize_with = "bool_or_level")]
    pub even_out: u8,
    /// Left/right balance for the sound settings: -100 (left only) to 100.
    #[serde(default)]
    pub balance: i8,
    /// Apply the sound settings to everything, not just audiobooks.
    #[serde(default)]
    pub sound_all: bool,
    /// Keep the queue: playing something adds it to the end instead of
    /// replacing what's queued (e.g. at a party).
    #[serde(default)]
    pub keep_queue: bool,
    /// Announcements play at this volume if it's louder than the player's own.
    /// `None`: somewhat louder than the player, whatever it's at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub announce_volume: Option<u8>,
    /// Exclude explicit music when Trill chooses tracks for the queue.
    pub baby_mode: bool,
    /// None until explicitly set or imported from the original [cast] list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub casting: Option<bool>,
    /// 0 off, 1 automatic, 2 low bandwidth (legacy players).
    pub network_mode: u8,
    /// Upper bound for adaptive solo playback in the native player.
    pub network_buffer_secs: u16,
    /// Who is listening now: set when playback starts (the signed-in person,
    /// else the assumed user). Persisted so it survives restarts.
    #[serde(default)]
    pub listener: Option<i64>,
    /// A signed-in adult started what's playing (their user id), so a rule
    /// set with `adults_allow_explicit` lets explicit music through. Ends
    /// when someone else starts playback, or the player stops or switches off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adult_in_charge: Option<i64>,
    /// What it was playing when the server stopped, so it carries on when
    /// it reconnects to the restarted server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Resume>,
    /// One-off parental timer (unix seconds): stop and switch off at
    /// `stop_at`, stay off until `resume_at`.
    pub stop_at: Option<i64>,
    pub resume_at: Option<i64>,
    /// End of the overnight hold after a child's bedtime story (unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bedtime_off_until: Option<i64>,
    /// Running timers (unix milliseconds), so a server restart keeps them:
    /// the sleep timer, the bedtime story's end, and whether the bedtime
    /// volume is in force.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sleep_until_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bedtime_until_ms: Option<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bedtime_volume_on: bool,
    /// Earlier queues, newest last (see core/history.rs).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub queue_history: Vec<QueueSnapshot>,
    /// The queue here was moved in from another player; when it moves on,
    /// this player's own queue comes back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub borrowed_queue: bool,
    /// What the Radio's numbered buttons (1 to 6) play.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub presets: BTreeMap<u8, Preset>,
    /// When the player was last connected (unix seconds), so players that
    /// have gone away can be forgotten. `None` until first worked out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
}

impl Default for PlayerPrefs {
    fn default() -> Self {
        PlayerPrefs {
            sleep_until_ms: None,
            bedtime_until_ms: None,
            bedtime_volume_on: false,
            queue_history: Vec::new(),
            borrowed_queue: false,
            presets: BTreeMap::new(),
            last_seen: None,
            name: None,
            last_name: None,
            last_model: None,
            last_model_key: None,
            cast_device: None,
            volume: 40,
            muted: false,
            power: true,
            queue: vec![],
            queue_order: vec![],
            queue_context: Default::default(),
            album_plays: vec![],
            index: 0,
            repeat: 0,
            shuffle: 0,
            profile: None,
            sync_delay_ms: 0,
            replay_gain: 3,
            dstm: false,
            queue_dj: None,
            sync_master: None,
            listened: (String::new(), 0),
            crossfade_secs: 0,
            bedtime_recap_min: 20,
            bedtime_new_min: 100,
            bedtime_volume: None,
            assumed_user: None,
            announce_volume: None,
            soften: 0,
            even_out: 0,
            balance: 0,
            sound_all: false,
            keep_queue: false,
            baby_mode: false,
            casting: None,
            network_mode: 1,
            network_buffer_secs: 300,
            listener: None,
            adult_in_charge: None,
            resume: None,
            stop_at: None,
            resume_at: None,
            bedtime_off_until: None,
        }
    }
}

/// Something saved on one of a player's preset buttons.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Preset {
    pub title: String,
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Favorite {
    pub title: String,
    pub url: String,
    /// The player this favourite belongs to; `None` = everyone's.
    #[serde(default)]
    pub player: Option<String>,
}

/// Settings and player state, kept in memory and saved to the database.
#[derive(Default, Clone, Debug)]
pub struct Persisted {
    pub uuid: String,
    pub players: BTreeMap<String, PlayerPrefs>,
    pub profiles: BTreeMap<String, Profile>,
    pub favorites: Vec<Favorite>,
    pub security: crate::security::Security,
}

const PIN_ROUNDS: std::num::NonZeroU32 = std::num::NonZeroU32::new(600_000).unwrap();

pub fn hash_pin(pin: &str) -> String {
    use ring::pbkdf2;
    let salt = crate::security::random_hex(16);
    let mut key = [0; 32];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, PIN_ROUNDS, salt.as_bytes(), pin.as_bytes(), &mut key);
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    format!("pbkdf2-sha256-600000:{salt}:{hex}")
}

pub fn verify_pin(hash: &str, pin: &str) -> bool {
    use ring::pbkdf2;
    if let Some((salt, hex)) = hash.strip_prefix("pbkdf2-sha256-600000:").and_then(|h| h.split_once(':')) {
        if hex.len() != 64 || !hex.is_ascii() { return false; }
        let Ok(key) = (0..64).step_by(2).map(|i| u8::from_str_radix(&hex[i..i+2], 16)).collect::<Result<Vec<_>, _>>() else { return false };
        return pbkdf2::verify(pbkdf2::PBKDF2_HMAC_SHA256, PIN_ROUNDS, salt.as_bytes(), pin.as_bytes(), &key).is_ok();
    }
    // Legacy PINs are upgraded after a successful login.
    hash.strip_prefix("sha256:").and_then(|h| h.split_once(':')).is_some_and(|(salt, hex)| digest(salt, pin) == hex)
}

fn digest(salt: &str, pin: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b":");
    h.update(pin.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Persisted {
    /// Whether someone chose settings for this player in Trill, so it's one
    /// of the household's own and not a passing visitor.
    pub fn customised(&self, id: &str) -> bool {
        self.players.get(id).is_some_and(|p| {
            p.profile.is_some() || p.casting == Some(true) || p.name.is_some() || p.assumed_user.is_some() || p.sync_master.is_some()
        }) || self.players.values().any(|o| o.sync_master.as_deref() == Some(id))
            || self.favorites.iter().any(|f| f.player.as_deref() == Some(id))
    }

    pub fn load(db: &Db) -> Persisted {
        let mut p = Persisted::default();
        let r = db.read(|c| {
            p.uuid = c.query_row("SELECT value FROM settings WHERE key = 'uuid'", [], |r| r.get(0)).unwrap_or_default();
            let json = |key: &str| -> Option<String> { c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).ok() };
            if let Some(s) = json("security").and_then(|j| serde_json::from_str(&j).ok()) {
                p.security = s;
            }

            let mut st = c.prepare("SELECT id, prefs FROM players")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (id, json) = row?;
                match serde_json::from_str(&json) {
                    Ok(pr) => {
                        p.players.insert(id, pr);
                    }
                    Err(e) => tracing::warn!("player {id} settings unreadable: {e}"),
                }
            }
            let mut st = c.prepare("SELECT name, rules FROM profiles")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (name, json) = row?;
                if let Ok(pr) = serde_json::from_str(&json) {
                    p.profiles.insert(name, pr);
                }
            }
            let mut st = c.prepare("SELECT title, url, player FROM favorites ORDER BY pos")?;
            p.favorites = st.query_map([], |r| Ok(Favorite { title: r.get(0)?, url: r.get(1)?, player: r.get(2)? }))?.collect::<rusqlite::Result<_>>()?;
            Ok(())
        });
        if let Err(e) = r {
            tracing::error!("loading settings: {e}");
        }
        if p.uuid.is_empty() {
            p.uuid = (0..16).map(|_| format!("{:02x}", fastrand::u8(..))).collect();
        }
        p
    }

    pub fn save(&self, db: &Db) -> rusqlite::Result<()> {
        self.save_with_profile_rename(db, None)
    }

    pub fn save_with_profile_rename(&self, db: &Db, rename: Option<(&str, &str)>) -> rusqlite::Result<()> {
        db.write(|c| {
            let tx = c.transaction()?;
            tx.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('uuid', ?1)", [&self.uuid])?;
            tx.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('security', ?1)", [serde_json::to_string(&self.security).unwrap_or_default()])?;
            tx.execute("DELETE FROM players", [])?;
            for (id, p) in &self.players {
                tx.execute("INSERT INTO players(id, prefs) VALUES(?1, ?2)", rusqlite::params![id, serde_json::to_string(p).unwrap_or_default()])?;
            }
            tx.execute("DELETE FROM profiles", [])?;
            for (name, p) in &self.profiles {
                tx.execute("INSERT INTO profiles(name, rules) VALUES(?1, ?2)", rusqlite::params![name, serde_json::to_string(p).unwrap_or_default()])?;
            }
            if let Some((old, new)) = rename {
                tx.execute("UPDATE users SET profile = ?1 WHERE profile = ?2", [new, old])?;
            }
            tx.execute("DELETE FROM favorites", [])?;
            for (i, f) in self.favorites.iter().enumerate() {
                tx.execute("INSERT INTO favorites(pos, title, url, player) VALUES(?1, ?2, ?3, ?4)", rusqlite::params![i as i64, f.title, f.url, f.player])?;
            }
            tx.commit()
        })
    }
}

fn bool_or_level<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum V {
        B(bool),
        N(u8),
    }
    Ok(match <V as serde::Deserialize>::deserialize(d)? {
        V::B(b) => b as u8,
        V::N(n) => n,
    })
}
