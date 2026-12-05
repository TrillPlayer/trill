//! Durable events for administrator review.

use crate::{library::Db, server::Server, users::User};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Deserialize, Default)]
pub struct Filter {
    pub user: Option<String>,
    pub player: Option<String>,
    pub kind: Option<String>,
    pub before: Option<i64>,
}

pub fn list(db: &Db, filter: &Filter) -> rusqlite::Result<Vec<Value>> {
    db.read(|conn| {
        let mut statement = conn.prepare_cached("SELECT id, at_ms, kind, user_id, user_name, player, detail
          FROM audit_event
          WHERE (?1 IS NULL OR user_name = ?1 COLLATE NOCASE OR CAST(user_id AS TEXT) = ?1)
            AND (?2 IS NULL OR player = ?2 COLLATE NOCASE)
            AND (?3 IS NULL OR kind = ?3)
            AND (?4 IS NULL OR id < ?4)
          ORDER BY id DESC LIMIT 100")?;
        statement.query_map(params![filter.user.as_deref().filter(|s| !s.is_empty()),
            filter.player.as_deref().filter(|s| !s.is_empty()), filter.kind.as_deref().filter(|s| !s.is_empty()), filter.before],
            |row| Ok(json!({"id":row.get::<_,i64>(0)?,"at":row.get::<_,i64>(1)?,"kind":row.get::<_,String>(2)?,
                "user_id":row.get::<_,Option<i64>>(3)?,"user":row.get::<_,Option<String>>(4)?,
                "player":row.get::<_,Option<String>>(5)?,"detail":row.get::<_,String>(6)?})))?.collect()
    })
}

impl Server {
    pub fn audit(
        &self,
        kind: &'static str,
        user: Option<&User>,
        player: Option<&str>,
        detail: impl Into<String>,
    ) {
        let user = user.map(|u| (u.id, u.name.clone()));
        let player = player.map(str::to_owned);
        let detail = detail.into();
        let lib = Arc::clone(&self.lib);
        let at = chrono::Utc::now().timestamp_millis();
        tokio::task::spawn_blocking(move || {
            let result = lib.db.write(|conn| conn.execute(
                "INSERT INTO audit_event(at_ms, kind, user_id, user_name, player, detail) VALUES (?1,?2,?3,?4,?5,?6)",
                params![at, kind, user.as_ref().map(|u| u.0), user.as_ref().map(|u| &u.1), player, detail]));
            if let Err(error) = result {
                tracing::warn!(%error, kind, "could not record activity");
            }
        });
    }
}
