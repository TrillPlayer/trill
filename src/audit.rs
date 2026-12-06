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
    /// One kind, or several separated by commas.
    pub kind: Option<String>,
    /// Words to find in the details, the person's name or the source.
    pub q: Option<String>,
    pub before: Option<i64>,
    /// Only events newer than this one, for following along.
    pub after: Option<i64>,
}

pub fn list(db: &Db, filter: &Filter) -> rusqlite::Result<Vec<Value>> {
    let text = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let q = text(&filter.q).map(|q| format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    db.read(|conn| {
        let mut statement = conn.prepare_cached("SELECT id, at_ms, kind, user_id, user_name, player, detail, source
          FROM audit_event
          WHERE (?1 IS NULL OR user_name = ?1 COLLATE NOCASE OR CAST(user_id AS TEXT) = ?1)
            AND (?2 IS NULL OR player = ?2 COLLATE NOCASE)
            AND (?3 IS NULL OR instr(',' || ?3 || ',', ',' || kind || ',') > 0)
            AND (?4 IS NULL OR id < ?4)
            AND (?5 IS NULL OR id > ?5)
            AND (?6 IS NULL OR detail LIKE ?6 ESCAPE '\\' OR user_name LIKE ?6 ESCAPE '\\' OR source LIKE ?6 ESCAPE '\\')
          ORDER BY id DESC LIMIT 100")?;
        statement.query_map(params![text(&filter.user), text(&filter.player), text(&filter.kind), filter.before, filter.after, q],
            |row| Ok(json!({"id":row.get::<_,i64>(0)?,"at":row.get::<_,i64>(1)?,"kind":row.get::<_,String>(2)?,
                "user_id":row.get::<_,Option<i64>>(3)?,"user":row.get::<_,Option<String>>(4)?,
                "player":row.get::<_,Option<String>>(5)?,"detail":row.get::<_,String>(6)?,
                "source":row.get::<_,Option<String>>(7)?})))?.collect()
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
        self.audit_from(kind, user, player, detail, None);
    }

    /// An event with where it came from (a device or address).
    pub fn audit_from(
        &self,
        kind: &'static str,
        user: Option<&User>,
        player: Option<&str>,
        detail: impl Into<String>,
        source: Option<String>,
    ) {
        let user = user.map(|u| (u.id, u.name.clone()));
        let player = player.map(str::to_owned);
        let detail = detail.into();
        let lib = Arc::clone(&self.lib);
        let at = chrono::Utc::now().timestamp_millis();
        tokio::task::spawn_blocking(move || {
            let result = lib.db.write(|conn| conn.execute(
                "INSERT INTO audit_event(at_ms, kind, user_id, user_name, player, detail, source) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![at, kind, user.as_ref().map(|u| u.0), user.as_ref().map(|u| &u.1), player, detail, source]));
            if let Err(error) = result {
                tracing::warn!(%error, kind, "could not record activity");
            }
        });
    }
}
