//! Forgetting players that have gone away (old browsers, test players, a
//! speaker that was given away), so the players list doesn't fill up.
//!
//! A player not connected for `[players] forget_after_days` is forgotten.
//! One with settings someone chose in Trill (a name, a usual listener, a
//! group or its own favourites) is kept for `forget_customised_after_days`.
//! One with parental controls is never forgotten automatically: it would
//! come back unrestricted. Book places and other history kept under the
//! player's id stay, so a player that does come back finds them again.

use super::*;
use std::collections::HashMap;

const DAY: i64 = 86_400;

impl Core {
    /// Forget a player that isn't connected: its settings, queue and place
    /// in the players list. Returns whether it was forgotten.
    pub fn forget_player(&mut self, id: &str) -> bool {
        if self.connected(id) {
            return false;
        }
        self.players.remove(id);
        self.dirty.remove(id);
        let known = self.server.state.lock().players.remove(id).is_some();
        self.server.mark_dirty();
        known
    }

    /// Record when connected players were last seen, work it out for
    /// players saved before this was kept, and forget those gone too long.
    pub(super) fn forget_gone_players(&mut self) {
        let cfg = self.server.cfg.players.clone();
        let now = chrono::Utc::now().timestamp();
        let connected: HashSet<String> = self.connected_ids().into_iter().collect();
        let unknown: Vec<String> = {
            let mut st = self.server.state.lock();
            for id in &connected {
                if let Some(p) = st.players.get_mut(id) {
                    p.last_seen = Some(now);
                }
            }
            st.players.iter().filter(|(_, p)| p.last_seen.is_none()).map(|(id, _)| id.clone()).collect()
        };
        if !unknown.is_empty() {
            // The newest event the audit log holds for the player, else the
            // start of the log (it hasn't connected since), else now.
            let seen = self.lib().db.read(|c| {
                let start: Option<i64> = c.query_row("SELECT min(at_ms) FROM audit_event", [], |r| r.get(0))?;
                let mut q = c.prepare("SELECT max(at_ms) FROM audit_event WHERE player = ?1")?;
                let mut seen = HashMap::new();
                for id in &unknown {
                    let at: Option<i64> = q.query_row([id], |r| r.get(0))?;
                    seen.insert(id.clone(), at.or(start).map_or(now, |ms| ms / 1000));
                }
                Ok(seen)
            }).unwrap_or_default();
            let mut st = self.server.state.lock();
            for id in &unknown {
                if let Some(p) = st.players.get_mut(id) {
                    p.last_seen = Some(seen.get(id).copied().unwrap_or(now));
                }
            }
        }
        self.server.mark_dirty();

        let gone: Vec<(String, String, i64)> = {
            let st = self.server.state.lock();
            st.players.iter().filter(|(id, _)| !connected.contains(*id)).filter_map(|(id, p)| {
                if p.profile.is_some() {
                    return None;
                }
                let customised = p.casting == Some(true) || p.name.is_some() || p.assumed_user.is_some() || p.sync_master.is_some()
                    || st.players.values().any(|o| o.sync_master.as_deref() == Some(id))
                    || st.favorites.iter().any(|f| f.player.as_deref() == Some(id));
                let days = if customised { cfg.forget_customised_after_days } else { cfg.forget_after_days };
                let away = now - p.last_seen.unwrap_or(now);
                (days > 0 && away > i64::from(days) * DAY).then(|| {
                    let name = p.name.clone().or_else(|| p.last_name.clone()).unwrap_or_else(|| id.clone());
                    (id.clone(), name, away / DAY)
                })
            }).collect()
        };
        for (id, name, days) in gone {
            if self.forget_player(&id) {
                tracing::info!("forgot player {id} ({name}), not seen for {days} days");
                self.server.audit("player.forgotten", None, Some(&id), format!("{name}: not seen for {days} days"));
            }
        }
    }
}
