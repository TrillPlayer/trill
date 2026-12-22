//! People in the household.
//!
//! Each user has a role:
//! * **admin** — everything, including settings, parental rules and people;
//! * **adult** — plays anywhere and controls any player, no settings;
//! * **child** — follows a parental rule set, controls only their own
//!   players (those that assume them).
//!
//! What a user listens to (audiobook places, podcast subscriptions and
//! progress, favourites) belongs to them, not to a player. Data is keyed by
//! a "listener key": `u:<user id>` for a person, or a player's own id when
//! nobody is known (how it worked before users existed).
//!
//! Who is listening on a player: whoever started playback there from a
//! signed-in device; otherwise the player's assumed user (e.g. a child's
//! Radio); otherwise whoever last started playback on it.
//!
//! Web browsers sign in with a long-lived session cookie, chosen from a
//! "Who's listening?" list with an optional personal PIN (Google sign-in
//! can be added on top of the same sessions).

use crate::library::Db;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS users(id INTEGER PRIMARY KEY, name TEXT NOT NULL, role TEXT NOT NULL, profile TEXT, pin_hash TEXT,
  google TEXT, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS sessions(token TEXT PRIMARY KEY, user_id INTEGER NOT NULL, created INTEGER NOT NULL, seen INTEGER NOT NULL, device TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS user_control_ips(ip TEXT PRIMARY KEY, user_id INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS user_control_ips_user ON user_control_ips(user_id);
CREATE TABLE IF NOT EXISTS saved_playlists(
  id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER NOT NULL,
  name TEXT NOT NULL COLLATE NOCASE, items TEXT NOT NULL, UNIQUE(user_id, name)
);
CREATE TABLE IF NOT EXISTS subsonic_devices(
  id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER NOT NULL, label TEXT NOT NULL, nonce TEXT NOT NULL UNIQUE,
  api_hash TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS subsonic_activity(
  device INTEGER PRIMARY KEY, client TEXT NOT NULL, address TEXT NOT NULL, last_seen INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS subsonic_device_deleted AFTER DELETE ON subsonic_devices BEGIN
  DELETE FROM subsonic_activity WHERE device=OLD.id;
END;
CREATE TABLE IF NOT EXISTS subsonic_queues(user_id INTEGER PRIMARY KEY, queue TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS subsonic_marks(
  user_id INTEGER NOT NULL, media TEXT NOT NULL, starred INTEGER, rating INTEGER, PRIMARY KEY(user_id,media)
);
CREATE TABLE IF NOT EXISTS playlist_dates(id INTEGER PRIMARY KEY, created INTEGER NOT NULL, changed INTEGER NOT NULL);
INSERT OR IGNORE INTO playlist_dates SELECT id,unixepoch(),unixepoch() FROM saved_playlists;
CREATE TRIGGER IF NOT EXISTS playlist_insert AFTER INSERT ON saved_playlists BEGIN
  INSERT OR REPLACE INTO playlist_dates VALUES(NEW.id,unixepoch(),unixepoch());
END;
CREATE TRIGGER IF NOT EXISTS playlist_update AFTER UPDATE ON saved_playlists BEGIN
  UPDATE playlist_dates SET changed=unixepoch() WHERE id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS playlist_delete AFTER DELETE ON saved_playlists BEGIN
  DELETE FROM playlist_dates WHERE id=OLD.id;
END;
"#;

pub const SESSION_COOKIE: &str = "sqrs_session";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Adult,
    Child,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "admin" => Some(Role::Admin),
            "adult" => Some(Role::Adult),
            "child" => Some(Role::Child),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Adult => "adult",
            Role::Child => "child",
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub role: Role,
    /// Parental rule set (children).
    pub profile: Option<String>,
    pub book_age: Option<u8>,
    #[serde(skip)]
    pub pin_hash: Option<String>,
    /// Google account email, once Google sign-in is set up.
    pub google: Option<String>,
    /// Set by an admin; `None`: the default for their role.
    pub announce: Option<bool>,
}

impl User {
    pub fn key(&self) -> String {
        user_key(self.id)
    }
    /// May this person make announcements on players?
    pub fn may_announce(&self) -> bool {
        self.announce.unwrap_or(self.role != Role::Child)
    }
    pub fn has_pin(&self) -> bool {
        self.pin_hash.is_some()
    }
    pub fn pin_ok(&self, pin: &str) -> bool {
        match &self.pin_hash {
            None => true,
            Some(h) => crate::state::verify_pin(h, pin),
        }
    }
}

pub fn user_key(id: i64) -> String {
    format!("u:{id}")
}

fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        name: r.get(1)?,
        role: Role::parse(&r.get::<_, String>(2)?).unwrap_or(Role::Adult),
        profile: r.get(3)?,
        pin_hash: r.get(4)?,
        google: r.get(5)?,
        book_age: r.get(6)?,
        announce: r.get(7)?,
    })
}

/// Bootstrap access requires positive confirmation that there are no accounts.
pub fn unconfigured(db: &Db) -> bool {
    db.read(|c| c.query_row("SELECT NOT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))).unwrap_or(false)
}

pub fn list(db: &Db) -> Vec<User> {
    db.read(|c| {
        let mut st = c.prepare("SELECT id, name, role, profile, pin_hash, google, book_age, announce FROM users ORDER BY role = 'child', name")?;
        st.query_map([], from_row)?.collect()
    })
    .unwrap_or_default()
}

pub fn get(db: &Db, id: i64) -> Option<User> {
    db.read(|c| {
        c.prepare_cached("SELECT id, name, role, profile, pin_hash, google, book_age, announce FROM users WHERE id = ?1")?
            .query_row([id], from_row)
            .optional()
    }).ok().flatten()
}

pub fn by_control_ip(db: &Db, ip: IpAddr) -> Option<User> {
    db.read(|c| {
        c.prepare_cached("SELECT u.id, u.name, u.role, u.profile, u.pin_hash, u.google, u.book_age, u.announce
                          FROM user_control_ips AS ip JOIN users AS u ON u.id = ip.user_id WHERE ip.ip = ?1")?
            .query_row([ip.to_canonical().to_string()], from_row)
            .optional()
    })
    .ok()
    .flatten()
}

pub fn control_ips(db: &Db) -> rusqlite::Result<HashMap<i64, Vec<String>>> {
    db.read(|c| {
        let mut st = c.prepare("SELECT user_id, ip FROM user_control_ips ORDER BY ip")?;
        let mut addresses = HashMap::<i64, Vec<String>>::new();
        for row in st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (id, ip) = row?;
            addresses.entry(id).or_default().push(ip);
        }
        Ok(addresses)
    })
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UserEdit {
    pub name: Option<String>,
    pub role: Option<String>,
    /// Rule set for children; "" clears.
    pub profile: Option<String>,
    pub books: Option<BookAccess>,
    /// New PIN; "" removes it.
    pub pin: Option<String>,
    /// Replace the linked addresses. An empty list clears them.
    pub control_ips: Option<Vec<String>>,
    /// Can make announcements.
    pub announce: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookAccess {
    pub maximum_age: Option<u8>,
}

/// Create (id None) or update a user. Returns the id.
pub fn save(db: &Db, id: Option<i64>, e: &UserEdit) -> Result<i64, String> {
    let existing = id.and_then(|i| get(db, i));
    if id.is_some() && existing.is_none() {
        return Err("unknown person".into());
    }
    let name = e.name.clone().or(existing.as_ref().map(|u| u.name.clone())).unwrap_or_default();
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("give them a name".into());
    }
    let role = match &e.role {
        Some(r) => Role::parse(r).ok_or("unknown role")?,
        None => existing.as_ref().map(|u| u.role).unwrap_or(Role::Adult),
    };
    let profile = match &e.profile {
        Some(p) if p.trim().is_empty() => None,
        Some(p) => Some(p.trim().to_string()),
        None => existing.as_ref().and_then(|u| u.profile.clone()),
    };
    if role == Role::Child && profile.is_none() {
        return Err("children need a parental rule set".into());
    }
    let book_age = if role != Role::Child {
        None
    } else {
        match &e.books {
            Some(books) => books.maximum_age,
            None => existing.as_ref().and_then(|u| u.book_age),
        }
    };
    if book_age.is_some_and(|age| age > 18) {
        return Err("Choose an audiobook age from 0 to 18".into());
    }
    let pin_hash = match &e.pin {
        Some(p) if p.is_empty() => None,
        Some(p) => Some(crate::state::hash_pin(p)),
        None => existing.as_ref().and_then(|u| u.pin_hash.clone()),
    };
    // The household must always keep an admin.
    let admins = list(db).iter().filter(|u| u.role == Role::Admin && Some(u.id) != id).count();
    if role != Role::Admin && admins == 0 && (existing.is_some() || !list(db).is_empty()) {
        return Err("there must always be at least one admin".into());
    }
    if role != Role::Admin && list(db).is_empty() {
        return Err("the first person must be an admin".into());
    }
    if role == Role::Admin && pin_hash.is_none() {
        return Err("admins need a PIN, so children can't sign in as them".into());
    }
    let control_ips = e.control_ips.as_ref().map(|addresses| {
        addresses.iter().map(|address| {
            address.trim().parse::<IpAddr>().map(|ip| ip.to_canonical().to_string())
                .map_err(|_| format!("Enter a valid IPv4 or IPv6 address for \"{address}\""))
        }).collect::<Result<BTreeSet<_>, _>>()
    }).transpose()?;
    // Kept only where it differs from the role's default, so it follows a
    // change of role.
    let announce = e.announce.or(existing.as_ref().and_then(|u| u.announce)).filter(|yes| *yes != (role != Role::Child));
    let now = chrono::Utc::now().timestamp();
    db.write(|c| {
        let tx = c.transaction()?;
        let id = if let Some(id) = id {
            let changed = tx.execute(
                "UPDATE users SET name = ?2, role = ?3, profile = ?4, pin_hash = ?5, book_age = ?6, announce = ?7 WHERE id = ?1",
                rusqlite::params![id, name, role.as_str(), profile, pin_hash, book_age, announce],
            )?;
            if changed == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            if e.pin.is_some() || existing.as_ref().is_some_and(|u| u.role != role) {
                tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
                tx.execute("DELETE FROM subsonic_devices WHERE user_id = ?1", [id])?;
            }
            id
        } else {
            tx.execute(
                "INSERT INTO users(name, role, profile, pin_hash, created, book_age, announce) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![name, role.as_str(), profile, pin_hash, now, book_age, announce],
            )?;
            tx.last_insert_rowid()
        };
        if let Some(addresses) = control_ips {
            tx.execute("DELETE FROM user_control_ips WHERE user_id = ?1", [id])?;
            for ip in addresses {
                tx.execute("INSERT INTO user_control_ips(ip, user_id) VALUES(?1, ?2)", rusqlite::params![ip, id])?;
            }
        }
        tx.commit()?;
        Ok(id)
    })
    .map_err(|e: rusqlite::Error| match &e {
        rusqlite::Error::SqliteFailure(code, _) if code.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
            "That IP address is already linked to another person".into()
        }
        rusqlite::Error::QueryReturnedNoRows => "unknown person".into(),
        _ => e.to_string(),
    })
}

pub fn delete(db: &Db, id: i64) -> Result<(), String> {
    let users = list(db);
    let u = users.iter().find(|u| u.id == id).ok_or("unknown person")?;
    if u.role == Role::Admin && users.iter().filter(|x| x.role == Role::Admin).count() == 1 {
        return Err("there must always be at least one admin".into());
    }
    db.write(|c| {
        let tx = c.transaction()?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM user_control_ips WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM collapsed_book_shelves WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM saved_playlists WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM subsonic_devices WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM subsonic_queues WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM subsonic_marks WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM user_prefs WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
        tx.commit()
    })
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct PlaylistSummary {
    pub(crate) id: i64,
    pub(crate) name: String,
    count: i64,
}

pub fn playlists(db: &Db, user: i64) -> rusqlite::Result<Vec<PlaylistSummary>> {
    db.read(|c| {
        let mut stmt = c.prepare_cached("SELECT id, name, json_array_length(items) FROM saved_playlists WHERE user_id = ?1 ORDER BY name, id")?;
        stmt.query_map([user], |r| Ok(PlaylistSummary { id: r.get(0)?, name: r.get(1)?, count: r.get(2)? }))?.collect()
    })
}

pub fn save_playlist(db: &Db, user: i64, name: &str, items: &[crate::state::SavedItem]) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err("Choose a playlist name of 1 to 100 characters".into());
    }
    let encoded = serde_json::to_string(items).map_err(|e| e.to_string())?;
    let added = db.write(|c| c.execute(
        "INSERT INTO saved_playlists(user_id, name, items) SELECT id, ?2, ?3 FROM users WHERE id = ?1
         ON CONFLICT(user_id, name) DO NOTHING",
        rusqlite::params![user, name, encoded],
    )).map_err(|e| e.to_string())?;
    if added == 0 {
        return Err("A playlist with that name already exists or your account has changed".into());
    }
    Ok(())
}

pub fn playlist_items(db: &Db, user: i64, id: i64) -> Result<Vec<crate::state::SavedItem>, String> {
    let items: String = db.read(|c| c.query_row(
        "SELECT items FROM saved_playlists WHERE user_id = ?1 AND id = ?2", [user, id], |r| r.get(0),
    ).optional()).map_err(|e| e.to_string())?.ok_or("Playlist not found")?;
    serde_json::from_str(&items).map_err(|e| e.to_string())
}

pub fn delete_playlist(db: &Db, user: i64, id: i64) -> Result<(), String> {
    let removed = db.write(|c| c.execute("DELETE FROM saved_playlists WHERE user_id = ?1 AND id = ?2", [user, id]))
        .map_err(|e| e.to_string())?;
    if removed == 0 {
        return Err("Playlist not found".into());
    }
    Ok(())
}

fn session_key(token: &str) -> String {
    use sha2::Digest;
    let hex: String = sha2::Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Preserve existing browser and native sessions without storing bearer credentials.
pub fn migrate_sessions(c: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    let old = tx.prepare("SELECT token FROM sessions WHERE length(token) = 64")?
        .query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    for token in old {
        tx.execute("UPDATE sessions SET token = ?1 WHERE token = ?2", [session_key(&token), token])?;
    }
    tx.commit()
}

/// Do not grant a session if a PIN or role changed during verification.
pub fn new_session(db: &Db, user: &User, device: &str, upgrade: Option<String>) -> Result<String, String> {
    let token = crate::security::random_hex(32);
    let now = chrono::Utc::now().timestamp();
    db.write(|c| {
        let tx = c.transaction()?;
        let added = tx.execute(
            "INSERT INTO sessions(token, user_id, created, seen, device)
             SELECT ?1, id, ?3, ?3, ?4 FROM users WHERE id = ?2 AND pin_hash IS ?5 AND role = ?6",
            rusqlite::params![session_key(&token), user.id, now, device.chars().take(200).collect::<String>(), user.pin_hash, user.role.as_str()],
        )?;
        if added != 1 { return Err(rusqlite::Error::QueryReturnedNoRows); }
        if let Some(hash) = upgrade {
            tx.execute("UPDATE users SET pin_hash = ?1 WHERE id = ?2", rusqlite::params![hash, user.id])?;
        }
        tx.execute("DELETE FROM sessions WHERE created < ?1", [now - 31536000])?;
        tx.commit()
    }).map_err(|e| e.to_string())?;
    Ok(token)
}

pub fn end_session(db: &Db, token: &str) {
    let _ = db.write(|c| c.execute("DELETE FROM sessions WHERE token = ?1", [session_key(token)]));
}

pub fn session_user(db: &Db, token: &str) -> Option<User> {
    if token.len() != 64 { return None; }
    let key = session_key(token);
    let now = chrono::Utc::now().timestamp();
    let user = db.read(|c| c.query_row(
        "SELECT u.id, u.name, u.role, u.profile, u.pin_hash, u.google, u.book_age, u.announce
         FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token = ?1 AND s.created >= ?2",
        rusqlite::params![key, now - 31536000], from_row).optional()).ok().flatten()?;
    let _ = db.write(|c| c.execute("UPDATE sessions SET seen = ?2 WHERE token = ?1 AND seen < ?2 - 3600", rusqlite::params![key, now]));
    Some(user)
}

/// The session token in a request's cookies.
pub fn token_from_cookies(cookie_header: Option<&str>) -> Option<String> {
    cookie_header?
        .split(';')
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == SESSION_COOKIE)
        .map(|(_, v)| v.to_string())
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn migrated_sessions_stay_usable_but_cannot_be_replayed_from_storage() {
        let dir = std::env::temp_dir().join(crate::security::random_hex(16));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("test.db");
        let db = Db::open(&path).unwrap();
        assert!(unconfigured(&db));
        let id = save(&db, None, &UserEdit {
            name: Some("Test".into()), role: Some("admin".into()), pin: Some("1234".into()), ..Default::default()
        }).unwrap();
        let user = get(&db, id).unwrap();
        assert!(user.pin_ok("1234") && !user.pin_ok("4321"));
        let old = crate::security::random_hex(32);
        db.write(|c| c.execute("INSERT INTO sessions(token,user_id,created,seen) VALUES(?1,?2,unixepoch(),0)", rusqlite::params![old, id])).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert!(session_user(&db, &old).is_some());
        assert!(session_user(&db, &session_key(&old)).is_none());
        assert!(session_user(&db, &session_key(&old)[7..]).is_none());
        let new = new_session(&db, &user, "test", None).unwrap();
        assert!(session_user(&db, &new).is_some());
        end_session(&db, &old);
        assert!(session_user(&db, &old).is_none());
        save(&db, Some(id), &UserEdit { pin: Some("4321".into()), ..Default::default() }).unwrap();
        assert!(session_user(&db, &new).is_none());
        assert!(new_session(&db, &user, "test", None).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
