//! Continue listening by library. Only explicit album plays save music
//! bookmarks. Audiobooks use the same places as the book shelf.
use super::*;
use std::collections::HashMap;

#[derive(Serialize)]
pub struct ListeningItem {
    album_id: AlbumId,
    kind: &'static str,
    title: String,
    artist: String,
    artwork_track_id: Option<TrackId>,
    position_ms: u64,
    duration_ms: u64,
    updated: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_in_series: Option<String>,
}

impl Library {
    pub fn save_album_progress(&self, listener: &str, album: AlbumId, place: Option<(TrackId, u32)>) {
        let result = self.db.write(|c| match place {
            Some((track, offset)) => c.execute(
                "INSERT OR REPLACE INTO album_progress(listener, album_key, track_id, offset_ms, updated)
                 SELECT ?1, al.key, t.id, ?4, unixepoch() FROM albums al JOIN tracks t ON t.album_id = al.id
                 WHERE al.id = ?2 AND al.kind = 0 AND t.id = ?3",
                params![listener, album, track, offset],
            ),
            None => c.execute(
                "DELETE FROM album_progress WHERE listener = ?1 AND album_key = (SELECT key FROM albums WHERE id = ?2)",
                params![listener, album],
            ),
        });
        if let Err(e) = result {
            tracing::error!("saving album position: {e}");
        }
    }

    pub fn album_resume(&self, listener: &str, album: AlbumId) -> Option<(TrackId, u32)> {
        self.db.read(|c| c.query_row(
            "SELECT t.id, p.offset_ms FROM album_progress p JOIN albums al ON al.key = p.album_key
             JOIN tracks t ON t.album_id = al.id AND t.id = p.track_id
             WHERE p.listener = ?1 AND al.id = ?2",
            params![listener, album], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()).ok().flatten()
    }

    /// Filter and add suggestions before paging so the two rows have
    /// independent counts, positions and ordering.
    pub fn listening(&self, listener: &str, view: Option<&query::View>, kind: Kind) -> DbResult<Vec<ListeningItem>> {
        let songs;
        let sql = match kind {
            // Recalculate the album position if earlier song lengths changed.
            Kind::Music | Kind::Classical => {
                songs = format!("SELECT al.id, al.title, coalesce(a.name, ''), al.art_track,
                    p.offset_ms + (SELECT coalesce(sum(prev.duration_ms), 0) FROM tracks prev
                        WHERE prev.album_id = al.id AND (prev.disc, prev.track_no, prev.file, prev.id)
                            < (t.disc, t.track_no, t.file, t.id)),
                    al.duration_ms, p.updated
                 FROM album_progress p JOIN albums al ON al.key = p.album_key
                 JOIN tracks t ON t.id = p.track_id AND t.album_id = al.id
                 LEFT JOIN artists a ON a.id = al.artist_id
                 WHERE p.listener = ?1 AND al.kind = {} AND al.dir_id IS NOT NULL AND al.tracks > 0
                   AND (?2 IS NULL OR EXISTS(SELECT 1 FROM allowed WHERE profile = ?2 AND kind = 't' AND id = t.id))", kind as i64);
                songs.as_str()
            }
            Kind::Audiobook =>
                "SELECT al.id, al.title, coalesce(a.name, ''), al.art_track, b.book_ms, al.duration_ms, b.updated
                 FROM book_progress b JOIN albums al ON al.id = b.album_id
                 LEFT JOIN artists a ON a.id = al.artist_id
                 WHERE b.player = ?1 AND b.book_ms > 0 AND al.kind = 1 AND al.tracks > 0
                   AND (?2 IS NULL OR EXISTS(SELECT 1 FROM allowed WHERE profile = ?2 AND kind = 'a' AND id = al.id))",
        };
        let mut items = self.db.read(|c| {
            let mut st = c.prepare_cached(sql)?;
            st.query_map(params![listener, view.map(|v| &v.profile)], |r| Ok(ListeningItem {
                album_id: r.get(0)?,
                kind: if kind.is_music() { "album" } else { "book" },
                title: r.get(1)?,
                artist: r.get(2)?,
                artwork_track_id: r.get(3)?,
                position_ms: r.get::<_, i64>(4)?.max(0) as u64,
                duration_ms: r.get::<_, i64>(5)?.max(0) as u64,
                updated: r.get(6)?,
                next_in_series: None,
            }))?.collect::<DbResult<Vec<_>>>()
        })?;
        match kind {
            Kind::Music | Kind::Classical => items.retain(|item| item.position_ms > 0 && item.position_ms < item.duration_ms),
            Kind::Audiobook => self.suggest_next_books(&mut items, view),
        }
        items.sort_by_key(|item| (std::cmp::Reverse(item.updated), item.album_id));
        Ok(items)
    }

    fn suggest_next_books(&self, items: &mut Vec<ListeningItem>, view: Option<&query::View>) {
        let mut finished = HashMap::new();
        items.retain(|item| {
            if books::unfinished(item.position_ms, item.duration_ms) { return true; }
            finished.insert(item.album_id, item.updated);
            false
        });
        if finished.is_empty() { return; }
        let started: std::collections::HashSet<_> = items.iter().map(|item| item.album_id).collect();
        for series in self.series_list() {
            // Use the same order as the series page, including inferred books.
            // Don't jump over a blocked volume or suggest a book already under way.
            let Some(i) = series.books.iter().rposition(|(id, _)| finished.contains_key(id) || started.contains(id)) else { continue };
            let Some(&updated) = finished.get(&series.books[i].0) else { continue };
            let Some(&(id, _)) = series.books.get(i + 1) else { continue };
            if view.is_some_and(|v| !self.album_track_ids(id).iter().any(|track| v.tracks.get(*track))) { continue; }
            let Some(book) = self.album(id) else { continue };
            items.push(ListeningItem {
                album_id: id, kind: "book", title: book.title, artist: book.artist, artwork_track_id: book.art_track,
                position_ms: 0, duration_ms: book.duration_ms.into(), updated, next_in_series: Some(series.name),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::scan::{self, RawTrack};

    #[test]
    fn next_in_series() {
        let dir = std::env::temp_dir().join(format!("trill-series-listening-{}", crate::security::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open(&dir.join("lib.db")).unwrap();
        let tracks = [3, 1, 2, 4].map(|part| RawTrack {
            path: format!("/books/{part}/01.mp3").into(),
            title: "Chapter".into(), album: format!("Volume {part}"),
            artists: vec!["Writer".into()], kind: Some(Kind::Audiobook), duration_ms: 120_000,
            series: if part == 4 { String::new() } else { "Trilogy".into() },
            series_part: part.to_string(), ..Default::default()
        });
        lib.db.write(|c| scan::apply(c, &[("/books".into(), Kind::Audiobook)], tracks.into(), &[])).unwrap();
        let save = |part, position| {
            let track = lib.find_track_by_path(Path::new(&format!("/books/{part}/01.mp3"))).unwrap();
            lib.save_book_progress("reader", lib.track(track).unwrap().album_id.unwrap(), track, position, position.into());
        };
        let row = || lib.listening("reader", None, Kind::Audiobook).unwrap();
        save(1, 119_000);
        let first = row();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].title, "Volume 2");
        assert_eq!(first[0].next_in_series.as_deref(), Some("Trilogy"));
        assert_eq!(first[0].position_ms, 0);
        assert!(lib.listening("other reader", None, Kind::Audiobook).unwrap().is_empty());
        let view = lib.build_view("restricted", &crate::parental::Profile {
            allowed_folders: vec!["/books/1".into(), "/books/3".into()], all_audiobooks: true, ..Default::default()
        }, None);
        assert!(lib.listening("reader", Some(&view), Kind::Audiobook).unwrap().is_empty());
        save(2, 35_000);
        let current = row();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].position_ms, 35_000);
        assert!(current[0].next_in_series.is_none());
        save(2, 120_000);
        save(4, 40_000);
        lib.db.write(|c| c.execute("UPDATE book_progress SET updated = 1 WHERE book_ms = 40000", [])).unwrap();
        let next = row();
        assert_eq!(next.len(), 2);
        assert_eq!(next[0].title, "Volume 3");
        assert_eq!(next[1].title, "Volume 4");
        save(3, 120_000);
        save(4, 120_000);
        assert!(row().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
