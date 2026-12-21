//! Play queue with LMS semantics: positions are in *play order*; when shuffle
//! is on, `order` is a permutation of the canonical `items`.

use crate::library::{AlbumId, TrackId};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Item {
    Track(TrackId),
    Url { url: String, title: String },
}

/// Only tracks loaded by Play album carry this marker. A queued resume
/// may have to wait behind an existing protected queue.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct AlbumPlay {
    pub album: AlbumId,
    pub seek_ms: u32,
}

/// Per occurrence, never per track ID. In particular two copies of the same
/// recording may be a source song and a listener's request respectively.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Manual,
    #[default]
    Source,
    After,
    Auto,
}

impl Role {
    pub fn requested(self) -> bool {
        matches!(self, Self::Manual | Self::After)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Context {
    // Canonical order, just like album_plays. Empty on legacy queues.
    roles: Vec<Role>,
    pub source: String,
    pub key: String,
    pub pending: bool,
    pub finished: bool,
    pub steer: Steer,
}

/// Corrections the listener made to how DJ mode steers this queue. They go
/// with the queue, so a new queue starts unsteered.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Steer {
    /// Suggestions the listener wants the DJ to steer from, like requests.
    pub pinned: Vec<TrackId>,
    /// Requests that no longer steer.
    pub dropped: Vec<TrackId>,
    pub prefer: Vec<crate::library::GenreId>,
    pub avoid: Vec<crate::library::GenreId>,
    /// Calmer (negative) or livelier (positive), -2 to 2.
    pub energy: i8,
}

#[derive(Default, Clone, Debug)]
pub struct Queue {
    items: Vec<Item>,
    order: Vec<u32>,
    // Parallel to canonical items when present, so even duplicate tracks
    // added separately never move the album bookmark.
    pub(crate) album_plays: Vec<Option<AlbumPlay>>,
    shuffled: bool,
    pub context: Context,
    pub(crate) rejected: Vec<TrackId>,
}

impl Queue {
    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
    pub fn get(&self, pos: usize) -> Option<&Item> {
        self.order.get(pos).map(|i| &self.items[*i as usize])
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Item> + ExactSizeIterator {
        self.order.iter().map(|i| &self.items[*i as usize])
    }
    #[allow(dead_code)]
    pub fn shuffled(&self) -> bool {
        self.shuffled
    }
    pub fn mark_album(&mut self, first: usize, count: usize, album: AlbumId, seek_ms: u32) {
        self.album_plays.resize(self.items.len(), None);
        for (i, &canonical) in self.order.iter().skip(first).take(count).enumerate() {
            self.album_plays[canonical as usize] = Some(AlbumPlay { album, seek_ms: if i == 0 { seek_ms } else { 0 } });
        }
    }

    pub fn album_play(&self, pos: usize) -> Option<AlbumPlay> {
        *self.album_plays.get(*self.order.get(pos)? as usize)?
    }

    pub fn clear_album_seek(&mut self, pos: usize) {
        if let Some(&index) = self.order.get(pos)
            && let Some(Some(entry)) = self.album_plays.get_mut(index as usize) {
            entry.seek_ms = 0;
        }
    }

    pub fn clear(&mut self) {
        self.album_plays.clear();
        self.context = Context::default();
        self.rejected.clear();
        self.items.clear();
        self.order.clear();
    }

    pub fn role(&self, pos: usize) -> Role {
        self.order.get(pos).and_then(|&i| self.context.roles.get(i as usize)).copied().unwrap_or_default()
    }

    pub fn upcoming(&self, current: usize) -> usize {
        if self.context.finished { self.len() }
        else if self.context.pending { current.min(self.len()) }
        else { (current + 1).min(self.len()) }
    }

    /// The usual unedited album does not need a scan on each status poll.
    pub fn sections(&self, current: usize) -> Vec<(usize, Role)> {
        let start = self.upcoming(current);
        if self.context.roles.is_empty() {
            return if start < self.len() { vec![(start, Role::Source)] } else { Vec::new() };
        }
        let mut sections = Vec::new();
        for i in start..self.len() {
            let role = self.role(i);
            if sections.last().is_none_or(|&(_, prev)| prev != role) {
                sections.push((i, role));
            }
        }
        sections
    }

    pub fn insertion(&self, current: usize, role: Role) -> usize {
        let start = self.upcoming(current);
        (start..self.len()).find(|&i| self.role(i) > role).unwrap_or(self.len())
    }

    pub fn manual_end(&self, current: usize) -> usize {
        let end = self.insertion(current, Role::Manual);
        // When the source is exhausted all remaining requests are peers.
        if end < self.len() && self.role(end) == Role::After {
            self.insertion(current, Role::After)
        } else {
            end
        }
    }

    /// Compare the full ordered source, including duplicate occurrences.
    pub fn source_position(&self, items: &[Item], index: usize) -> Option<usize> {
        if self.shuffled || self.context.finished || self.context.pending { return None; }
        let source = (0..self.len()).filter(|&i| self.role(i) == Role::Source);
        if !source.clone().map(|i| self.get(i).unwrap()).eq(items) { return None; }
        source.into_iter().nth(index)
    }

    pub fn insert_as(&mut self, pos: usize, items: Vec<Item>, role: Role) -> usize {
        let pos = pos.min(self.len());
        let n = items.len();
        let canon = if self.shuffled { self.items.len() } else { pos };
        if !self.context.roles.is_empty() || role != Role::Source {
            self.context.roles.resize(self.len(), Role::Source);
            self.context.roles.splice(canon..canon, std::iter::repeat_n(role, n));
        }
        self.items.splice(canon..canon, items);
        if !self.album_plays.is_empty() {
            self.album_plays.splice(canon..canon, std::iter::repeat_n(None, n));
        }
        for o in &mut self.order {
            if *o as usize >= canon {
                *o += n as u32;
            }
        }
        self.order.splice(pos..pos, (canon as u32)..((canon + n) as u32));
        n
    }

    #[cfg(test)]
    pub fn insert(&mut self, pos: usize, items: impl IntoIterator<Item = Item>) -> usize {
        self.insert_as(pos, items.into_iter().collect(), Role::Source)
    }

    #[cfg(test)]
    pub fn append(&mut self, items: impl IntoIterator<Item = Item>) -> usize {
        let l = self.len();
        self.insert(l, items)
    }

    pub fn remove(&mut self, pos: usize) -> Option<Item> {
        if pos >= self.order.len() {
            return None;
        }
        if self.role(pos) == Role::Source { self.context.key.clear(); }
        let canon = self.order.remove(pos) as usize;
        let it = self.items.remove(canon);
        if !self.context.roles.is_empty() {
            self.context.roles.remove(canon);
        }
        if !self.album_plays.is_empty() {
            self.album_plays.remove(canon);
        }
        for o in self.order.iter_mut() {
            if *o as usize > canon {
                *o -= 1;
            }
        }
        Some(it)
    }

    pub fn set_role(&mut self, pos: usize, role: Role) {
        self.context.roles.resize(self.len(), Role::Source);
        self.context.roles[self.order[pos] as usize] = role;
    }

    pub fn move_block(&mut self, first: usize, end: usize, before: usize) {
        let by = end - first;
        if self.shuffled {
            self.order[first..before].rotate_left(by);
        } else {
            self.items[first..before].rotate_left(by);
            self.context.roles[first..before].rotate_left(by);
            if !self.album_plays.is_empty() { self.album_plays[first..before].rotate_left(by); }
        }
    }

    pub fn move_item(&mut self, from: usize, to: usize) {
        if from >= self.len() || to >= self.len() || from == to {
            return;
        }
        if self.shuffled {
            let c = self.order.remove(from);
            self.order.insert(to, c);
        } else {
            let it = self.items.remove(from);
            self.items.insert(to, it);
            if !self.context.roles.is_empty() {
                let entry = self.context.roles.remove(from);
                self.context.roles.insert(to, entry);
            }
            if !self.album_plays.is_empty() {
                let entry = self.album_plays.remove(from);
                self.album_plays.insert(to, entry);
            }
        }
    }

    /// Keep requests ahead of source songs, even when jumping backwards.
    /// Stable sorting retains the listener's order within each section.
    pub fn regroup(&mut self, start: usize) {
        let roles = &self.context.roles;
        if roles.is_empty() { return; }
        if start < self.order.len() {
            self.order[start..].sort_by_key(|&i| roles[i as usize]);
        }
        if !self.shuffled && !self.order.is_sorted() {
            self.items = self.iter().cloned().collect();
            if !self.album_plays.is_empty() {
                self.album_plays = self.order.iter().map(|&i| self.album_plays[i as usize]).collect();
            }
            self.context.roles = self.order.iter().map(|&i| roles[i as usize]).collect();
            self.order = (0..self.len() as u32).collect();
        }
    }

    /// Turn shuffle on/off. `keep` is the play position that should become
    /// position 0 (when enabling) or whose item position is returned (when
    /// disabling). Returns the new position of the kept item.
    pub fn set_shuffle(&mut self, on: bool, keep: Option<usize>) -> Option<usize> {
        if !self.context.roles.is_empty() {
            let start = keep.map_or(0, |i| self.upcoming(i));
            // Mixed queues keep history in play order when unshuffled.
            self.context.key.clear();
            self.shuffled = on;
            if on {
                let mut songs: Vec<_> = self.order[start..].iter().copied()
                    .filter(|&i| self.context.roles[i as usize] == Role::Source).collect();
                fastrand::shuffle(&mut songs);
                for slot in &mut self.order[start..] {
                    if self.context.roles[*slot as usize] == Role::Source { *slot = songs.pop().unwrap(); }
                }
            } else {
                self.order[start..].sort_by_key(|&i| if self.context.roles[i as usize] == Role::Source { i } else { u32::MAX });
                self.regroup(start);
            }
            return keep;
        }
        let kept = keep.and_then(|k| self.order.get(k).copied());
        if on {
            self.shuffled = true;
            fastrand::shuffle(&mut self.order);
            if let Some(c) = kept {
                let i = self.order.iter().position(|o| *o == c).unwrap();
                self.order.swap(0, i);
                return Some(0);
            }
            None
        } else {
            self.shuffled = false;
            for (i, o) in self.order.iter_mut().enumerate() {
                *o = i as u32;
            }
            kept.map(|c| c as usize)
        }
    }

    /// Reshuffle everything after `pos` (used when repeat-all wraps with shuffle).
    pub fn reshuffle(&mut self) {
        if self.shuffled {
            self.set_shuffle(true, None);
            self.regroup(0);
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Item) -> bool) -> Vec<usize> {
        self.retain_indices(|_, item| keep(item))
    }

    pub fn remove_requests(&mut self, range: std::ops::Range<usize>) -> Vec<usize> {
        let mut drop = vec![false; self.len()];
        for pos in range {
            if self.role(pos).requested() { drop[self.order[pos] as usize] = true; }
        }
        self.retain_indices(|i, _| !drop[i])
    }

    fn retain_indices(&mut self, mut keep: impl FnMut(usize, &Item) -> bool) -> Vec<usize> {
        let mut remap = Vec::with_capacity(self.items.len());
        let mut kept = 0;
        self.items.retain(|item| {
            let keep = keep(remap.len(), item);
            remap.push(keep.then_some(kept));
            kept += u32::from(keep);
            keep
        });
        if remap.iter().enumerate().any(|(i, new)| new.is_none() && self.context.roles.get(i).copied().unwrap_or_default() == Role::Source) {
            self.context.key.clear();
        }
        let mut indices = remap.iter();
        self.album_plays.retain(|_| indices.next().unwrap().is_some());
        let mut indices = remap.iter();
        self.context.roles.retain(|_| indices.next().unwrap().is_some());
        let mut removed = Vec::new();
        let mut p = 0;
        self.order.retain_mut(|index| {
            let pos = p;
            p += 1;
            if let Some(new_index) = remap[*index as usize] {
                *index = new_index;
                true
            } else {
                removed.push(pos);
                false
            }
        });
        removed
    }

    pub fn from_items(items: Vec<Item>) -> Self {
        let order = (0..items.len() as u32).collect();
        Queue { items, order, ..Default::default() }
    }

    pub fn canonical(&self) -> &[Item] {
        &self.items
    }
    pub fn order(&self) -> &[u32] {
        &self.order
    }
    pub fn restore(items: Vec<Item>, order: Vec<u32>, shuffled: bool, mut album_plays: Vec<Option<AlbumPlay>>, mut context: Context) -> Self {
        let valid = order.len() == items.len() && {
            let mut s = order.clone();
            s.sort_unstable();
            s.iter().enumerate().all(|(i, v)| i as u32 == *v)
        };
        if valid {
            if album_plays.len() != items.len() {
                album_plays.clear();
            }
            if context.roles.len() != items.len() { context.roles.clear(); }
            Queue { items, order, shuffled, album_plays, context, ..Default::default() }
        } else {
            Self::from_items(items)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(i: u32) -> Item {
        Item::Track(i)
    }
    fn ids(q: &Queue) -> Vec<u32> {
        q.iter()
            .map(|i| match i {
                Item::Track(t) => *t,
                _ => 999,
            })
            .collect()
    }
    #[test]
    fn album_marks_follow_queue_edits() {
        let mut q = Queue::from_items(vec![t(1), t(2), t(3)]);
        q.mark_album(1, 2, 42, 12_000);
        q.insert(1, [t(2)]);
        q.move_item(2, 0);
        q.remove(1);
        q.retain(|item| item != &t(3));
        assert_eq!(ids(&q), vec![2, 2]);
        q.set_shuffle(true, Some(1));
        let mut q = Queue::restore(q.items, q.order, true, q.album_plays, q.context);
        assert!(q.album_play(0).is_none());
        assert_eq!(q.album_play(1).unwrap().seek_ms, 12_000);
        q.clear_album_seek(1);
        q.set_shuffle(false, None);
        assert_eq!(q.album_play(0).unwrap().seek_ms, 0);
        assert_eq!(q.album_play(0).unwrap().album, 42);
        q.clear();
        q.append([t(2)]);
        assert!(q.album_play(0).is_none());
    }

    #[test]
    fn requests_follow_occurrences_across_shuffle_and_restart() {
        let songs = vec![t(1), t(2), t(1), t(3)];
        let mut q = Queue::from_items(songs.clone());
        q.context.key = "playlist:2".into();
        q.insert_as(1, vec![t(1), t(2)], Role::Manual);
        q.insert_as(6, vec![t(1)], Role::After);
        q.insert_as(7, vec![t(1)], Role::Auto);
        assert_eq!(q.source_position(&songs, 2), Some(4));
        let persisted = serde_json::to_string(&q.context).unwrap();
        let mut q = Queue::restore(q.items, q.order, false, q.album_plays, serde_json::from_str(&persisted).unwrap());
        assert_eq!(q.context.key, "playlist:2");
        q.set_shuffle(true, Some(0));
        let mut q = Queue::restore(q.items, q.order, true, q.album_plays, q.context);
        assert_eq!(q.sections(0), [(1, Role::Manual), (3, Role::Source), (6, Role::After), (7, Role::Auto)]);
        assert_eq!(ids(&q)[..3], [1, 1, 2]);
        q.set_shuffle(false, Some(0));
        assert_eq!(q.source_position(&songs, 2), Some(4));
        assert_eq!(q.remove_requests(1..8), [1, 2, 6]);
        assert_eq!(ids(&q), [1, 2, 1, 3, 1]);
        assert_eq!(q.role(4), Role::Auto);
        assert_eq!(q.source_position(&songs, 2), Some(2));
        q.context.key = "playlist:2".into();
        q.remove(2);
        assert!(q.context.key.is_empty());
    }

    #[test]
    fn ops() {
        let mut q = Queue::default();
        q.append([t(1), t(2), t(3)]);
        q.insert(1, [t(9)]);
        assert_eq!(ids(&q), vec![1, 9, 2, 3]);
        q.remove(0);
        assert_eq!(ids(&q), vec![9, 2, 3]);
        q.move_item(0, 2);
        assert_eq!(ids(&q), vec![2, 3, 9]);
        let p = q.set_shuffle(true, Some(1));
        assert_eq!(p, Some(0));
        assert_eq!(ids(&q)[0], 3);
        q.insert(1, [t(7)]);
        assert_eq!(ids(&q)[1], 7);
        assert_eq!(q.len(), 4);
        q.remove(1);
        let p = q.set_shuffle(false, Some(0));
        assert_eq!(ids(&q), vec![2, 3, 9]);
        assert_eq!(p, Some(1));
        let removed = q.retain(|i| *i != t(3));
        assert_eq!(removed, vec![1]);
        assert_eq!(ids(&q), vec![2, 9]);
    }
}
