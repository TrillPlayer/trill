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

#[derive(Default, Clone, Debug)]
pub struct Queue {
    items: Vec<Item>,
    order: Vec<u32>,
    // Parallel to canonical items when present, so even duplicate tracks
    // added separately never move the album bookmark.
    pub(crate) album_plays: Vec<Option<AlbumPlay>>,
    shuffled: bool,
    pub(crate) suggested: std::collections::HashSet<TrackId>,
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
    pub fn mark_album(&mut self, first: usize, album: AlbumId, seek_ms: u32) {
        self.album_plays.resize(self.items.len(), None);
        self.album_plays[first..].fill(Some(AlbumPlay { album, seek_ms: 0 }));
        if let Some(Some(entry)) = self.album_plays.get_mut(first) {
            entry.seek_ms = seek_ms;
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
        self.suggested.clear();
        self.rejected.clear();
        self.items.clear();
        self.order.clear();
    }

    fn insert_one(&mut self, pos: usize, item: Item) {
        let pos = pos.min(self.order.len());
        let canon = if self.shuffled { self.items.len() } else { pos };
        self.items.insert(canon, item);
        if !self.album_plays.is_empty() {
            self.album_plays.insert(canon, None);
        }
        for o in self.order.iter_mut() {
            if *o as usize >= canon {
                *o += 1;
            }
        }
        self.order.insert(pos, canon as u32);
    }

    pub fn insert(&mut self, pos: usize, items: impl IntoIterator<Item = Item>) -> usize {
        let mut p = pos.min(self.len());
        let start = p;
        for it in items {
            self.insert_one(p, it);
            p += 1;
        }
        p - start
    }

    pub fn append(&mut self, items: impl IntoIterator<Item = Item>) -> usize {
        let l = self.len();
        self.insert(l, items)
    }

    pub fn remove(&mut self, pos: usize) -> Option<Item> {
        if pos >= self.order.len() {
            return None;
        }
        let canon = self.order.remove(pos) as usize;
        let it = self.items.remove(canon);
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
            if !self.album_plays.is_empty() {
                let entry = self.album_plays.remove(from);
                self.album_plays.insert(to, entry);
            }
        }
    }

    /// Turn shuffle on/off. `keep` is the play position that should become
    /// position 0 (when enabling) or whose item position is returned (when
    /// disabling). Returns the new position of the kept item.
    pub fn set_shuffle(&mut self, on: bool, keep: Option<usize>) -> Option<usize> {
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
            fastrand::shuffle(&mut self.order);
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Item) -> bool) -> Vec<usize> {
        let mut remap = Vec::with_capacity(self.items.len());
        let mut kept = 0;
        self.items.retain(|item| {
            let keep = keep(item);
            remap.push(keep.then_some(kept));
            kept += u32::from(keep);
            keep
        });
        let mut indices = remap.iter();
        self.album_plays.retain(|_| indices.next().unwrap().is_some());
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
    pub fn restore(items: Vec<Item>, order: Vec<u32>, shuffled: bool, mut album_plays: Vec<Option<AlbumPlay>>) -> Self {
        let valid = order.len() == items.len() && {
            let mut s = order.clone();
            s.sort_unstable();
            s.iter().enumerate().all(|(i, v)| i as u32 == *v)
        };
        if valid {
            if album_plays.len() != items.len() {
                album_plays.clear();
            }
            Queue { items, order, shuffled, album_plays, ..Default::default() }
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
        q.mark_album(1, 42, 12_000);
        q.insert(1, [t(2)]);
        q.move_item(2, 0);
        q.remove(1);
        q.retain(|item| item != &t(3));
        assert_eq!(ids(&q), vec![2, 2]);
        q.set_shuffle(true, Some(1));
        let mut q = Queue::restore(q.items, q.order, true, q.album_plays);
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
