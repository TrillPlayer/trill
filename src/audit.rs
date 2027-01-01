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
        let mut statement = conn.prepare_cached(&format!("SELECT id, at_ms, kind, user_id, user_name, player, detail, source, link
          FROM audit_event WHERE {WHERE}
            AND (?7 IS NULL OR id < ?7) AND (?8 IS NULL OR id > ?8)
          ORDER BY id {} LIMIT ?9", if filter.asc == Some(true) { "ASC" } else { "DESC" }))?;
        statement.query_map(params![text(&filter.user), text(&filter.player), text(&filter.kind), like(filter),
            filter.since, until, filter.before, filter.after, limit],
            |row| Ok(json!({"id":row.get::<_,i64>(0)?,"at":row.get::<_,i64>(1)?,"kind":row.get::<_,String>(2)?,
                "user_id":row.get::<_,Option<i64>>(3)?,"user":row.get::<_,Option<String>>(4)?,
                "player":row.get::<_,Option<String>>(5)?,"detail":row.get::<_,String>(6)?,
                "source":row.get::<_,Option<String>>(7)?,"link":row.get::<_,Option<String>>(8)?})))?.collect()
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

/// What each player was called when it last connected, disconnected or was
/// forgotten: the only record of a name for browsers and forgotten players.
pub fn player_names(db: &Db) -> rusqlite::Result<std::collections::BTreeMap<String, String>> {
    db.read(|conn| {
        // With a lone max(), SQLite takes the other columns from that row.
        // A nameless player is forgotten under its id, which is no name.
        conn.prepare_cached("SELECT player, kind, detail, max(id) FROM audit_event
            WHERE player IS NOT NULL AND kind IN ('player.connected', 'player.disconnected', 'player.forgotten')
              AND detail NOT LIKE player || ': %' GROUP BY player")?
            .query_map([], |r| {
                let (player, kind, detail): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
                let name = if kind == "player.connected" { detail.rsplit_once(" (") } else { detail.split_once(": ") }
                    .map_or(detail.as_str(), |(name, _)| name);
                Ok((player, name.to_owned()))
            })?.collect()
    })
}

/// The players that have done something, such as play or be controlled.
/// Connecting and going away again doesn't count.
pub fn active_players(db: &Db) -> rusqlite::Result<Vec<String>> {
    db.read(|conn| {
        conn.prepare_cached("SELECT DISTINCT player FROM audit_event WHERE player IS NOT NULL
            AND kind NOT IN ('player.connected', 'player.disconnected', 'player.forgotten')")?
            .query_map([], |r| r.get(0))?.collect()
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
        self.record(kind, user, player, detail.into(), None, None, None);
    }

    /// A player command that worked, with where it came from (a device or
    /// address) and, when it played something, a link to that and its address
    /// (what a favourite saves).
    pub fn audit_command(&self, kind: &'static str, user: Option<&User>, player: &str, detail: String, link: Option<String>, item: Option<String>, source: Option<String>) {
        self.record(kind, user, Some(player), detail, link, item, source);
    }

    fn record(&self, kind: &'static str, user: Option<&User>, player: Option<&str>, detail: String, link: Option<String>, item: Option<String>, source: Option<String>) {
        let user = user.map(|u| (u.id, u.name.clone()));
        let player = player.map(str::to_owned);
        let lib = Arc::clone(&self.lib);
        let at = chrono::Utc::now().timestamp_millis();
        tokio::task::spawn_blocking(move || {
            let result = lib.db.write(|conn| {
                let tx = conn.transaction()?;
                let user_id = user.as_ref().map(|u| u.0);
                let (at, detail) = match volume_move(&detail) {
                    Some(moved) => merge_volume(&tx, at, user_id, player.as_deref(), source.as_deref(), moved)?,
                    None => (at, detail),
                };
                tx.execute(
                    "INSERT INTO audit_event(at_ms, kind, user_id, user_name, player, detail, source, link, item) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![at, kind, user_id, user.as_ref().map(|u| &u.1), player, detail, source, link, item])?;
                tx.commit()
            });
            if let Err(error) = result {
                tracing::warn!(%error, kind, "could not record activity");
            }
        });
    }
}

/// Volume changes this close together are one movement.
const VOLUME_GAP_MS: i64 = 60_000;

pub fn volume_moved(from: u8, to: u8) -> String {
    format!("Volume from {from} to {to}")
}

fn volume_move(detail: &str) -> Option<(u8, u8)> {
    let (from, to) = detail.strip_prefix("Volume from ")?.split_once(" to ")?;
    Some((from.parse().ok()?, to.parse().ok()?))
}

/// Take in the same device's last volume change if it was under a minute
/// ago: that event goes, and the new one covers both.
fn merge_volume(conn: &rusqlite::Connection, at: i64, user: Option<i64>, player: Option<&str>, source: Option<&str>, (from, to): (u8, u8)) -> rusqlite::Result<(i64, String)> {
    use rusqlite::OptionalExtension;
    let last: Option<(i64, i64, String)> = conn.prepare_cached(
        "SELECT id, at_ms, detail FROM audit_event WHERE player IS ?1 AND user_id IS ?2 AND source IS ?3
           AND kind = 'player.command' AND detail LIKE 'Volume from %' AND at_ms >= ?4 ORDER BY id DESC LIMIT 1")?
        .query_row(params![player, user, source, at - VOLUME_GAP_MS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((id, last_at, (first, latest))) = last.and_then(|(id, at, detail)| Some((id, at, volume_move(&detail)?))) else {
        return Ok((at, volume_moved(from, to)));
    };
    conn.execute("DELETE FROM audit_event WHERE id = ?1", [id])?;
    // Two changes at almost the same moment can be written out of order.
    Ok((at.max(last_at), volume_moved(first, if last_at > at { latest } else { to })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_last_connection() {
        let dir = std::env::temp_dir().join(format!("trill-audit-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("t.db")).unwrap();
        db.write(|c| {
            for (kind, player, detail) in [
                ("player.connected", "a", "Radio 3ddd (10.0.0.2)"),
                ("player.disconnected", "a", "Katie: Player closed the connection"),
                ("player.command", "a", "Paused"),
                ("player.connected", "b", "Firefox (Linux) (10.0.0.3)"),
                ("player.forgotten", "b", "b: not seen for 30 days"),
            ] {
                c.execute("INSERT INTO audit_event(at_ms, kind, player, detail) VALUES (0, ?1, ?2, ?3)", params![kind, player, detail])?;
            }
            Ok(())
        }).unwrap();
        assert_eq!(active_players(&db).unwrap(), ["a"]); // "b" only came and went
        let names = player_names(&db).unwrap();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), [("a".into(), "Katie".into()), ("b".into(), "Firefox (Linux)".to_string())]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn volume_changes_close_together_are_one() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE audit_event(id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, kind TEXT NOT NULL,
            user_id INTEGER, user_name TEXT, player TEXT, detail TEXT NOT NULL, source TEXT, link TEXT)").unwrap();
        let turn = |at: i64, source: &str, from: u8, to: u8| {
            let (at, detail) = merge_volume(&conn, at, None, Some("p"), Some(source), (from, to)).unwrap();
            conn.execute("INSERT INTO audit_event(at_ms, kind, player, detail, source) VALUES (?1, 'player.command', 'p', ?2, ?3)",
                params![at, detail, source]).unwrap();
        };
        turn(0, "Phone", 20, 25);
        turn(50_000, "Phone", 25, 30);
        turn(55_000, "Radio", 30, 28);
        turn(100_000, "Phone", 28, 40);
        turn(99_990, "Phone", 30, 35); // written late
        turn(170_000, "Phone", 40, 10);
        let all: Vec<(i64, String, String)> = conn.prepare("SELECT at_ms, source, detail FROM audit_event ORDER BY at_ms").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(all, [
            (55_000, "Radio".into(), "Volume from 30 to 28".into()),
            (100_000, "Phone".into(), "Volume from 20 to 40".into()),
            (170_000, "Phone".into(), "Volume from 40 to 10".to_string()),
        ]);
    }
}
