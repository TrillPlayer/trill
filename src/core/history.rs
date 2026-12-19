//! Earlier queues. Before anything replaces or clears a player's queue, the
//! queue is saved (the last few per player, kept across restarts) so it can
//! be put back: the web app offers "Undo" straight away and lists recent
//! queues for later.
//!
//! Moving a queue to another player saves that player's own queue first.
//! When the moved queue goes on to a third player, the player it passed
//! through gets its own queue back, stopped where it was.

use super::*;
use crate::state::{QueueSnapshot, SavedItem};

/// Earlier queues kept per player.
const KEEP: usize = 5;

impl Core {
    /// Save the queue of `m` (a group master) before it's replaced.
    pub(super) fn snapshot_queue(&mut self, m: &str, reason: &str) {
        let lib = self.lib();
        let Some(p) = self.players.get(m) else { return };
        if p.queue.is_empty() {
            return;
        }
        let items: Vec<SavedItem> = p.queue.canonical().iter().filter_map(|item| SavedItem::from_item(&lib, item)).collect();
        if items.is_empty() {
            return;
        }
        let snapshot = QueueSnapshot {
            saved_ms: chrono::Utc::now().timestamp_millis().max(p.prefs.queue_history.last().map_or(0, |s| s.saved_ms + 1)),
            reason: reason.to_owned(),
            order: if items.len() == p.queue.len() { p.queue.order().to_vec() } else { Vec::new() },
            album_plays: p.queue.album_plays.clone(),
            queue_context: p.queue.context.clone(),
            items,
            index: p.cur.as_ref().map_or(p.index, |cur| cur.pos),
            position_ms: if p.cur.is_some() { self.elapsed_ms(m) } else { 0 },
            repeat: p.repeat,
            shuffle: p.shuffle,
            playing: p.mode == Mode::Play,
        };
        let p = self.players.get_mut(m).unwrap();
        let history = &mut p.prefs.queue_history;
        // The same queue saved again (say, replaced twice running) keeps one entry.
        history.retain(|old| old.items != snapshot.items);
        history.push(snapshot);
        let excess = history.len().saturating_sub(KEEP);
        history.drain(..excess);
        self.mark(m);
    }

    /// Earlier queues for the player, newest first.
    pub fn queue_history(&self, id: &str) -> Vec<Value> {
        let m = self.master_of(id);
        let lib = self.lib();
        let Some(p) = self.players.get(&m) else { return vec![] };
        p.prefs.queue_history.iter().rev().map(|s| {
            let current = s.items.get(s.order.get(s.index).map_or(s.index, |&i| i as usize)).or(s.items.first());
            let label = current.and_then(|item| item.to_item(&lib)).map(|item| match item {
                Item::Track(t) => lib.track(t).map(|t| (t.title, t.artists.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(", "), t.album)).unwrap_or_default(),
                Item::Url { .. } => (self.item_title(&item), String::new(), String::new()),
            }).unwrap_or_default();
            json!({"id": s.saved_ms.to_string(), "saved": s.saved_ms / 1000, "reason": s.reason, "count": s.items.len(),
                "title": label.0, "artist": label.1, "album": label.2, "playing": s.playing})
        }).collect()
    }

    /// Put back an earlier queue (saving the current one first, so this can
    /// be undone too). Plays from where it was when `play` is set.
    pub fn restore_queue(&mut self, id: &str, saved_ms: i64, play: bool) -> Result<(), String> {
        let m = self.master_of(id);
        let snapshot = self.players.get(&m).and_then(|p| p.prefs.queue_history.iter().find(|s| s.saved_ms == saved_ms)).cloned()
            .ok_or("That earlier queue is no longer kept")?;
        let lib = self.lib();
        let items: Vec<Item> = snapshot.items.iter().filter_map(|item| item.to_item(&lib)).collect();
        if items.is_empty() {
            return Err("None of that queue is in the library any more".into());
        }
        let members = self.group(&m);
        for item in &items {
            self.item_allowed(item, &members).map_err(|denial| denial.message())?;
        }
        if play {
            self.check_power_on(id)?;
        }
        // Saved as "restored": apps don't offer to undo an undo.
        self.snapshot_queue(&m, "restored");
        self.album_save(&m, false);
        self.put_queue(&m, items, &snapshot);
        if let Some(p) = self.players.get_mut(&m) {
            p.prefs.queue_history.retain(|s| s.saved_ms != saved_ms);
            p.prefs.borrowed_queue = false;
        }
        if play {
            let index = self.players[&m].index;
            self.start_item(&m, index, snapshot.position_ms)?;
        }
        Ok(())
    }

    /// After the queue on `m` moves on to another player: if it had only
    /// been passing through, bring back the queue it displaced, stopped.
    pub(super) fn return_own_queue(&mut self, m: &str) {
        let Some(p) = self.players.get_mut(m) else { return };
        if !std::mem::take(&mut p.prefs.borrowed_queue) {
            return;
        }
        let Some(at) = p.prefs.queue_history.iter().rposition(|s| s.reason == "moved") else { return };
        let snapshot = p.prefs.queue_history.remove(at);
        let lib = self.lib();
        let items: Vec<Item> = snapshot.items.iter().filter_map(|item| item.to_item(&lib)).collect();
        if !items.is_empty() {
            self.put_queue(m, items, &snapshot);
            tracing::info!("{m}: the moved queue went on; its own queue is back");
        }
    }

    fn put_queue(&mut self, m: &str, items: Vec<Item>, snapshot: &QueueSnapshot) {
        let Some(p) = self.players.get_mut(m) else { return };
        let complete = items.len() == snapshot.items.len();
        let order = if complete { snapshot.order.clone() } else { Vec::new() };
        p.queue = crate::queue::Queue::restore(items, order, snapshot.shuffle > 0 && complete, snapshot.album_plays.clone(), snapshot.queue_context.clone());
        p.index = if complete { snapshot.index.min(p.queue.len() - 1) } else { 0 };
        p.repeat = snapshot.repeat;
        p.shuffle = if complete { snapshot.shuffle } else { 0 };
        p.prefs.queue_dj = None;
        p.cur = None;
        p.next = None;
        self.touch_playlist(m);
        self.notify(m, &["playlist", "load"]);
    }
}
