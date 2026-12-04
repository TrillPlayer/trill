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
}

impl User {
    pub fn key(&self) -> String {
        user_key(self.id)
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
    })
}

pub fn list(db: &Db) -> Vec<User> {
    db.read(|c| {
        let mut st = c.prepare("SELECT id, name, role, profile, pin_hash, google, book_age FROM users ORDER BY role = 'child', name")?;
        st.query_map([], from_row)?.collect()
    })
    .unwrap_or_default()
}

pub fn get(db: &Db, id: i64) -> Option<User> {
    db.read(|c| {
        c.prepare_cached("SELECT id, name, role, profile, pin_hash, google, book_age FROM users WHERE id = ?1")?
            .query_row([id], from_row)
            .optional()
    }).ok().flatten()
}

pub fn by_control_ip(db: &Db, ip: IpAddr) -> Option<User> {
    db.read(|c| {
        c.prepare_cached("SELECT u.id, u.name, u.role, u.profile, u.pin_hash, u.google, u.book_age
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
    let now = chrono::Utc::now().timestamp();
    db.write(|c| {
        let tx = c.transaction()?;
        let id = if let Some(id) = id {
            let changed = tx.execute(
                "UPDATE users SET name = ?2, role = ?3, profile = ?4, pin_hash = ?5, book_age = ?6 WHERE id = ?1",
                rusqlite::params![id, name, role.as_str(), profile, pin_hash, book_age],
            )?;
            if changed == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            id
        } else {
            tx.execute(
                "INSERT INTO users(name, role, profile, pin_hash, created, book_age) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![name, role.as_str(), profile, pin_hash, now, book_age],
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
        rusqlite::Error::SqliteFailure(code, _) if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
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
        tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
        tx.commit()
    })
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct PlaylistSummary {
    id: i64,
    name: String,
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

/// Start a session for a user (after their PIN, if any, was checked).
pub fn new_session(db: &Db, user: i64, device: &str) -> Result<String, String> {
    let token: String = (0..32).map(|_| format!("{:02x}", fastrand::u8(..))).collect();
    let now = chrono::Utc::now().timestamp();
    db.write(|c| {
        c.execute(
            "INSERT INTO sessions(token, user_id, created, seen, device) VALUES(?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![token, user, now, device.chars().take(200).collect::<String>()],
        )
    })
    .map_err(|e| e.to_string())?;
    Ok(token)
}

pub fn end_session(db: &Db, token: &str) {
    let _ = db.write(|c| c.execute("DELETE FROM sessions WHERE token = ?1", [token]));
}

/// The user a session belongs to (sessions last until signed out).
pub fn session_user(db: &Db, token: &str) -> Option<User> {
    if token.len() != 64 {
        return None;
    }
    let id: i64 = db.read(|c| c.query_row("SELECT user_id FROM sessions WHERE token = ?1", [token], |r| r.get(0)).optional()).ok().flatten()?;
    let now = chrono::Utc::now().timestamp();
    let _ = db.write(|c| c.execute("UPDATE sessions SET seen = ?2 WHERE token = ?1 AND seen < ?2 - 3600", rusqlite::params![token, now]));
    get(db, id)
}

/// The session token in a request's cookies.
pub fn token_from_cookies(cookie_header: Option<&str>) -> Option<String> {
    cookie_header?
        .split(';')
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == SESSION_COOKIE)
        .map(|(_, v)| v.to_string())
}
