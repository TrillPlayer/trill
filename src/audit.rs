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
    /// The time window (unix ms, inclusive).
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// Start the list at this time (unix ms) instead of the newest event.
    pub at: Option<i64>,
    /// With `count`, also how many events match and how they spread over the
    /// window, in buckets this many ms long.
    pub bucket: Option<i64>,
    pub limit: Option<u32>,
    /// Oldest first (for paging forwards in time from `after`).
    pub asc: Option<bool>,
}

/// The filter's conditions as SQL, with its parameters in order ?1..?7.
const WHERE: &str = "(?1 IS NULL OR user_name = ?1 COLLATE NOCASE OR CAST(user_id AS TEXT) = ?1)
    AND (?2 IS NULL OR player = ?2 COLLATE NOCASE)
    AND (?3 IS NULL OR instr(',' || ?3 || ',', ',' || kind || ',') > 0)
    AND (?4 IS NULL OR detail LIKE ?4 ESCAPE '\\' OR user_name LIKE ?4 ESCAPE '\\' OR source LIKE ?4 ESCAPE '\\')
    AND (?5 IS NULL OR at_ms >= ?5)
    AND (?6 IS NULL OR at_ms <= ?6)";

fn text(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn like(filter: &Filter) -> Option<String> {
    text(&filter.q).map(|q| format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")))
}

pub fn list(db: &Db, filter: &Filter) -> rusqlite::Result<Vec<Value>> {
    let until = match (filter.until, filter.at) {
        (Some(u), Some(a)) => Some(u.min(a)),
        (u, a) => u.or(a),
    };
    let limit = filter.limit.unwrap_or(100).clamp(1, 500);
    db.read(|conn| {
        let mut statement = conn.prepare_cached(&format!("SELECT id, at_ms, kind, user_id, user_name, player, detail, source
          FROM audit_event WHERE {WHERE}
            AND (?7 IS NULL OR id < ?7) AND (?8 IS NULL OR id > ?8)
          ORDER BY id {} LIMIT ?9", if filter.asc == Some(true) { "ASC" } else { "DESC" }))?;
        statement.query_map(params![text(&filter.user), text(&filter.player), text(&filter.kind), like(filter),
            filter.since, until, filter.before, filter.after, limit],
            |row| Ok(json!({"id":row.get::<_,i64>(0)?,"at":row.get::<_,i64>(1)?,"kind":row.get::<_,String>(2)?,
                "user_id":row.get::<_,Option<i64>>(3)?,"user":row.get::<_,Option<String>>(4)?,
                "player":row.get::<_,Option<String>>(5)?,"detail":row.get::<_,String>(6)?,
                "source":row.get::<_,Option<String>>(7)?})))?.collect()
    })
}

/// How many events match the filter in its window, and their spread over
/// it: [bucket start (unix ms), count] for each bucket with any.
pub fn summary(db: &Db, filter: &Filter) -> rusqlite::Result<Value> {
    let bucket = filter.bucket.unwrap_or(3_600_000).max(60_000);
    db.read(|conn| {
        let args = params![text(&filter.user), text(&filter.player), text(&filter.kind), like(filter), filter.since, filter.until, bucket];
        let total: i64 = conn.prepare_cached(&format!("SELECT count(*) FROM audit_event WHERE {WHERE} AND ?7 IS NOT NULL"))?
            .query_row(args, |r| r.get(0))?;
        let buckets: Vec<Value> = conn.prepare_cached(&format!(
            "SELECT (at_ms / ?7) * ?7 AS start, count(*) FROM audit_event WHERE {WHERE} GROUP BY start ORDER BY start"))?
            .query_map(args, |r| Ok(json!([r.get::<_, i64>(0)?, r.get::<_, i64>(1)?])))?.collect::<Result<_, _>>()?;
        let first: Option<i64> = conn.query_row("SELECT min(at_ms) FROM audit_event", [], |r| r.get(0))?;
        Ok(json!({"total": total, "buckets": buckets, "bucket": bucket, "first": first}))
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
