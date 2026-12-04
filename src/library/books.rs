//! Audiobooks: per-player listening position and listening sessions
//! ("nights"), so a book can be resumed, or replayed from an earlier night.
//!
//! A book is an album in the audiobook library; its tracks are its parts.
//! Positions are kept as "book time" (ms from the start of the book) plus
//! the track and offset that time falls in.

use super::*;

#[derive(serde::Serialize)]
pub struct BookAgeRating {
    pub minimum_age: Option<u8>,
    pub source: String,
    pub source_url: Option<String>,
}

#[derive(serde::Serialize)]
pub struct BookAgeBand {
    pub min: u8,
    max: u8,
    pub label: &'static str,
}

impl BookAgeBand {
    pub fn includes(&self, minimum_age: u8) -> bool {
        (self.min..=self.max).contains(&minimum_age)
    }
}

pub const BOOK_AGE_BANDS: &[BookAgeBand] = &[
    BookAgeBand { min: 0, max: 2, label: "0–2" },
    BookAgeBand { min: 3, max: 5, label: "3–5" },
    BookAgeBand { min: 6, max: 8, label: "6–8" },
    BookAgeBand { min: 9, max: 12, label: "9–12" },
    BookAgeBand { min: 13, max: 17, label: "13–17" },
    BookAgeBand { min: 18, max: 18, label: "18+" },
];

pub fn book_age_band(minimum_age: Option<u8>) -> Option<&'static str> {
    let age = minimum_age?;
    BOOK_AGE_BANDS.iter().find(|band| band.includes(age)).map(|band| band.label)
}

#[derive(serde::Serialize)]
pub struct ShelfBook {
    pub album_id: AlbumId,
    pub title: String,
    pub author: String,
    pub author_id: Option<ArtistId>,
    pub artwork_track_id: Option<TrackId>,
    pub duration_ms: u64,
    pub year: u32,
    pub minimum_age: Option<u8>,
    pub age_band: Option<&'static str>,
    pub series: Option<String>,
    pub part: Option<u32>,
    pub position_ms: Option<u64>,
    pub updated: Option<i64>,
    #[serde(skip)]
    pub sort_title: String,
    #[serde(skip)]
    pub sort_author: String,
    #[serde(skip)]
    pub added: u32,
}

impl ShelfBook {
    pub fn in_progress(&self) -> bool {
        self.position_ms.is_some_and(|ms| ms > 0 && (self.duration_ms == 0 || ms.saturating_add(60_000.min(self.duration_ms / 20)) < self.duration_ms))
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Part {
    pub track_id: TrackId,
    pub title: String,
    pub start_ms: u64,
    pub duration_ms: u32,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Progress {
    pub album_id: AlbumId,
    pub book_ms: u64,
    pub total_ms: u64,
    pub updated: i64,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Session {
    pub id: i64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub started: i64,
    pub ended: i64,
}

impl Library {
    /// Book cards and listener progress in one query. Use the same allowed
    /// album view as music browsing and playback.
    pub fn book_shelf(&self, view: Option<&query::View>, listener: Option<&str>) -> DbResult<Vec<ShelfBook>> {
        self.db.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT al.id, al.title, COALESCE(a.name, ''), al.artist_id, al.art_track, al.duration_ms, al.year,
                        rating.minimum_age, part.series, part.series_part, progress.book_ms, progress.updated,
                        al.sort, COALESCE(a.sort, ''), al.added
                 FROM albums al LEFT JOIN artists a ON a.id = al.artist_id
                 LEFT JOIN book_age_ratings rating ON rating.album_key = al.key
                 LEFT JOIN book_progress progress ON progress.album_id = al.id AND progress.player = ?1
                 LEFT JOIN tracks part ON part.id = (
                     SELECT id FROM tracks WHERE album_id = al.id AND series <> '' ORDER BY disc, track_no, id LIMIT 1
                 )
                 WHERE al.kind = 1 AND al.tracks > 0
                   AND (?2 IS NULL OR al.id IN (SELECT id FROM allowed WHERE profile = ?2 AND kind = 'a'))
                 ORDER BY al.sort, al.id",
            )?;
            st.query_map(params![listener, view.map(|v| &v.profile)], |row| {
                let position: Option<String> = row.get(9)?;
                let minimum_age = row.get(7)?;
                Ok(ShelfBook {
                    album_id: row.get(0)?,
                    title: row.get(1)?,
                    author: row.get(2)?,
                    author_id: row.get(3)?,
                    artwork_track_id: row.get(4)?,
                    duration_ms: row.get::<_, i64>(5)?.max(0) as u64,
                    year: row.get(6)?,
                    minimum_age,
                    age_band: book_age_band(minimum_age),
                    series: row.get(8)?,
                    part: position.and_then(|part| part.trim().parse().ok()),
                    position_ms: row.get::<_, Option<i64>>(10)?.and_then(|ms| u64::try_from(ms).ok()),
                    updated: row.get(11)?,
                    sort_title: row.get(12)?,
                    sort_author: row.get(13)?,
                    added: row.get(14)?,
                })
            })?.collect()
        })
    }

    pub fn bedtime_book(&self, listener: &str) -> Option<AlbumId> {
        self.db.read(|c| c.query_row(
            "SELECT al.id FROM bedtime_books b JOIN albums al ON al.key = b.album_key WHERE b.listener = ?1 AND al.kind = 1 AND al.tracks > 0",
            [listener],
            |r| r.get(0),
        ).optional()).ok().flatten()
    }

    pub fn set_bedtime_book(&self, listener: &str, album: AlbumId, replace: bool) -> DbResult<()> {
        self.db.write(|c| {
            c.execute(
                "INSERT INTO bedtime_books (listener, album_key)
                 SELECT ?1, key FROM albums WHERE id = ?2 AND kind = 1 AND tracks > 0
                 ON CONFLICT(listener) DO UPDATE SET album_key = excluded.album_key WHERE ?3
                    OR NOT EXISTS (SELECT 1 FROM albums WHERE key = bedtime_books.album_key AND kind = 1 AND tracks > 0)",
                params![listener, album, replace],
            )?;
            Ok(())
        })
    }

    /// The parts of a book in order, with their start times in the book.
    pub fn book_parts(&self, album: AlbumId) -> Vec<Part> {
        let rows: Vec<(TrackId, String, u32)> = self
            .db
            .read(|c| {
                let mut st = c.prepare_cached("SELECT id, title, duration_ms FROM tracks WHERE album_id = ?1 ORDER BY disc, track_no, file")?;
                st.query_map([album], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
            })
            .unwrap_or_default();
        let mut at = 0u64;
        rows.into_iter()
            .map(|(track_id, title, duration_ms)| {
                let p = Part { track_id, title, start_ms: at, duration_ms };
                at += duration_ms as u64;
                p
            })
            .collect()
    }

    /// Where `book_ms` falls: (part index, offset within it).
    pub fn book_locate(parts: &[Part], book_ms: u64) -> (usize, u32) {
        for (i, p) in parts.iter().enumerate() {
            if book_ms < p.start_ms + p.duration_ms as u64 {
                return (i, (book_ms.saturating_sub(p.start_ms)) as u32);
            }
        }
        (parts.len().saturating_sub(1), 0)
    }

    /// Is this track part of an audiobook? Returns (book, ms before this part).
    pub fn book_of_track(&self, track: TrackId) -> Option<(AlbumId, u64)> {
        self.db
            .read(|c| {
                c.query_row(
                    "SELECT t.album_id, (SELECT COALESCE(SUM(p.duration_ms), 0) FROM tracks p WHERE p.album_id = t.album_id \
                       AND (p.disc, p.track_no, p.file) < (t.disc, t.track_no, t.file)) \
                     FROM tracks t WHERE t.id = ?1 AND t.kind = 1 AND t.album_id IS NOT NULL",
                    [track],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
                )
                .optional()
            })
            .ok()
            .flatten()
    }

    pub fn save_book_progress(&self, player: &str, album: AlbumId, track: TrackId, offset_ms: u32, book_ms: u64) {
        let now = chrono::Utc::now().timestamp();
        let r = self.db.write(|c| {
            c.execute(
                "INSERT OR REPLACE INTO book_progress(player, album_id, track_id, offset_ms, book_ms, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![player, album, track, offset_ms, book_ms as i64, now],
            )
        });
        if let Err(e) = r {
            tracing::error!("saving book position: {e}");
        }
    }

    pub fn book_progress(&self, player: &str, album: AlbumId) -> Option<Progress> {
        let total: u64 = self.book_parts(album).iter().map(|p| p.duration_ms as u64).sum();
        self.db
            .read(|c| {
                c.query_row(
                    "SELECT book_ms, updated FROM book_progress WHERE player = ?1 AND album_id = ?2",
                    params![player, album],
                    |r| Ok(Progress { album_id: album, book_ms: r.get::<_, i64>(0)? as u64, total_ms: total, updated: r.get(1)? }),
                )
                .optional()
            })
            .ok()
            .flatten()
    }

    /// Books this player has started, most recent first.
    /// What the files say about a book: who reads it (the composer tags, as
    /// Audible rips have it, or an .nfo's "Read By") and a synopsis (the
    /// description/comment tags, or an .nfo's "Book Description").
    pub fn book_details(&self, album: AlbumId) -> (Vec<String>, Option<(String, &'static str)>) {
        use lofty::file::TaggedFileExt;
        use lofty::tag::ItemKey;
        let ids = self.album_track_ids(album);
        let Some(first) = ids.first().and_then(|t| self.tracks_info(&[*t]).into_iter().next()) else { return (vec![], None) };
        let mut narrators: Vec<String> = first.composers.iter().map(|c| c.1.clone()).collect();
        let mut synopsis = None;
        if let Ok(tf) = lofty::read_from_path(&first.path)
            && let Some(tag) = tf.primary_tag().or(tf.first_tag())
        {
            let text = tag.get_string(&ItemKey::Description).or(tag.get_string(&ItemKey::Comment)).map(|s| s.trim().trim_matches('\'').trim().to_string());
            if let Some(t) = text.filter(|t| t.len() > 40) {
                synopsis = Some((t, "the files"));
            }
        }
        // An .nfo beside the book (inAudible and similar rippers).
        let dir = self.album(album).and_then(|a| a.dir_id).and_then(|d| self.dir(d)).map(|d| d.path).or_else(|| first.path.parent().map(|p| p.to_path_buf()));
        if let Some(dir) = dir
            && let Ok(rd) = std::fs::read_dir(&dir)
        {
            for e in rd.flatten() {
                if !e.path().extension().map(|x| x.eq_ignore_ascii_case("nfo")).unwrap_or(false) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(e.path()) else { continue };
                let imported = e.file_name() == crate::intake::INFO;
                // Often Windows-1252, not UTF-8.
                let text = String::from_utf8(bytes.clone()).unwrap_or_else(|_| bytes.iter().map(|b| *b as char).collect());
                if (imported || narrators.is_empty())
                    && let Some(line) = text.lines().find(|l| l.trim_start().to_lowercase().starts_with("read by:"))
                {
                    narrators = line.split_once(':').map(|x| x.1).unwrap_or("").split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                }
                if (imported || synopsis.is_none())
                    && let Some(i) = text.find("Book Description")
                {
                    let body: String = text[i..].lines().skip(1).skip_while(|l| l.trim().chars().all(|c| c == '=') ).collect::<Vec<_>>().join("\n");
                    let body = body.trim().to_string();
                    if body.len() > 40 {
                        synopsis = Some((body, "the files"));
                    }
                }
            }
        }
        (narrators, synopsis)
    }

    /// Forget a player's place in a book (and its listening history).
    /// After a rescan, re-link listening progress to the book its chapter
    /// now belongs to: retitling or re-filing a book gives it a new id, but
    /// its tracks keep theirs. Returns how many were moved.
    pub fn relink_book_progress(&self) -> usize {
        self.db
            .write(|c| {
                c.execute(
                    "UPDATE OR REPLACE book_progress SET album_id = (SELECT t.album_id FROM tracks t WHERE t.id = book_progress.track_id)
                     WHERE EXISTS(SELECT 1 FROM tracks t WHERE t.id = book_progress.track_id AND t.album_id IS NOT NULL AND t.album_id <> book_progress.album_id)",
                    [],
                )
            })
            .unwrap_or(0)
    }

    /// Ratings and approvals follow tag edits when the book can still be
    /// identified uniquely by its folder.
    pub fn relink_book_ratings(&self) -> usize {
        self.db
            .write(|c| {
                let tx = c.transaction()?;
                let mut moved = 0;
                for table in ["child_safe_books", "book_age_ratings"] {
                    let mut lost = tx.prepare(&format!("SELECT album_key FROM {table} WHERE album_key NOT IN (SELECT key FROM albums)"))?;
                    let keys = lost.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut albums = tx.prepare("SELECT key FROM albums WHERE kind = 1 AND tracks > 0
                        AND substr(CAST(key AS BLOB), -length(?1)) = ?1 LIMIT 2")?;
                    for old in keys {
                        let Some((_, dir)) = old.rsplit_once('\0') else { continue };
                        let suffix = format!("\0{dir}");
                        let mut matches = albums.query([suffix.as_bytes()])?;
                        let new = matches.next()?.map(|r| r.get::<_, String>(0)).transpose()?;
                        if let Some(new) = new && matches.next()?.is_none() {
                            moved += tx.execute(&format!("UPDATE OR IGNORE {table} SET album_key = ?2 WHERE album_key = ?1"), rusqlite::params![old, new])?;
                        }
                    }
                }
                tx.commit()?;
                Ok(moved)
            })
            .unwrap_or(0)
    }

    /// A book's series and position in it (from its files' tags).
    pub fn book_series(&self, album: AlbumId) -> Option<(String, Option<u32>)> {
        self.db
            .read(|c| {
                c.query_row(
                    "SELECT series, series_part FROM tracks WHERE album_id = ?1 AND coalesce(series, '') <> '' ORDER BY disc, track_no LIMIT 1",
                    [album],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()
            })
            .ok()
            .flatten()
            .map(|(s, p)| (s, p.and_then(|p| p.trim().parse().ok())))
    }

    /// Every series: its name and books (album, position), in reading order:
    /// by position where known, then by year.
    pub fn all_series(&self) -> Vec<(String, Vec<(AlbumId, Option<u32>)>)> {
        let rows: Vec<(String, AlbumId, Option<String>, u32)> = self
            .db
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT t.series, t.album_id, min(t.series_part), al.year FROM tracks t JOIN albums al ON al.id = t.album_id
                     WHERE al.kind = 1 AND al.tracks > 0 AND coalesce(t.series, '') <> '' GROUP BY t.album_id",
                )?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
            })
            .unwrap_or_default();
        let mut by: Vec<(String, Vec<(AlbumId, Option<u32>, u32)>)> = vec![];
        for (name, album, part, year) in rows {
            let part = part.and_then(|p| p.trim().parse().ok());
            match by.iter_mut().find(|(n, _)| fold(n) == fold(&name)) {
                Some((_, v)) => v.push((album, part, year)),
                None => by.push((name, vec![(album, part, year)])),
            }
        }
        by.into_iter()
            .map(|(n, mut v)| {
                v.sort_by_key(|(_, p, y)| (p.is_none(), p.unwrap_or(0), *y));
                (n, v.into_iter().map(|(a, p, _)| (a, p)).collect())
            })
            .collect()
    }

    pub fn forget_book(&self, player: &str, album: AlbumId) {
        let _ = self.db.write(|c| {
            c.execute("DELETE FROM book_progress WHERE player = ?1 AND album_id = ?2", rusqlite::params![player, album])?;
            c.execute("DELETE FROM book_sessions WHERE player = ?1 AND album_id = ?2", rusqlite::params![player, album])
        });
    }

    pub fn book_child_safe(&self, album: AlbumId) -> bool {
        self.db
            .read(|c| c.query_row("SELECT 1 FROM child_safe_books cs JOIN albums al ON al.key = cs.album_key WHERE al.id = ?1", [album], |_| Ok(())).optional())
            .ok()
            .flatten()
            .is_some()
    }

    pub fn book_age_rating(&self, album: AlbumId) -> Option<BookAgeRating> {
        self.db.read(|c| c.prepare_cached(
            "SELECT r.minimum_age, r.source, r.source_url FROM book_age_ratings r JOIN albums al ON al.key = r.album_key WHERE al.id = ?1",
        )?.query_row([album], |r| Ok(BookAgeRating { minimum_age: r.get(0)?, source: r.get(1)?, source_url: r.get(2)? })).optional())
            .ok().flatten()
    }

    pub fn book_age_minimums(&self, ids: &[AlbumId]) -> std::collections::HashMap<AlbumId, u8> {
        if ids.is_empty() { return Default::default(); }
        self.db.read(|c| {
            let mut st = c.prepare_cached("SELECT al.id, rating.minimum_age FROM albums al
                JOIN book_age_ratings rating ON rating.album_key = al.key
                WHERE al.id IN rarray(?1) AND rating.minimum_age IS NOT NULL")?;
            st.query_map([id_array(ids)], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        }).unwrap_or_default()
    }

    pub fn set_book_age_rating(&self, album: AlbumId, age: Option<u8>) -> DbResult<bool> {
        self.db.write(|c| c.execute(
            "INSERT INTO book_age_ratings(album_key, minimum_age, source, source_url)
             SELECT key, ?2, 'Household edit', NULL FROM albums WHERE id = ?1 AND kind = 1
             ON CONFLICT(album_key) DO UPDATE SET minimum_age = excluded.minimum_age, source = excluded.source, source_url = NULL",
            rusqlite::params![album, age],
        ).map(|rows| rows == 1))
    }

    /// Every audiobook marked safe for children.
    pub fn child_safe_books(&self) -> Vec<AlbumId> {
        self.db
            .read(|c| {
                let mut st = c.prepare("SELECT al.id FROM child_safe_books cs JOIN albums al ON al.key = cs.album_key")?;
                st.query_map([], |r| r.get(0))?.collect()
            })
            .unwrap_or_default()
    }

    pub fn set_book_child_safe(&self, album: AlbumId, safe: bool) -> bool {
        self.db
            .write(|c| {
                if safe {
                    c.execute("INSERT OR IGNORE INTO child_safe_books(album_key) SELECT key FROM albums WHERE id = ?1 AND kind = 1", [album])
                } else {
                    c.execute("DELETE FROM child_safe_books WHERE album_key = (SELECT key FROM albums WHERE id = ?1)", [album])
                }
            })
            .is_ok()
    }

    pub fn books_in_progress(&self, player: &str) -> Vec<Progress> {
        let rows: Vec<(AlbumId, u64, i64)> = self
            .db
            .read(|c| {
                let mut st = c.prepare_cached(
                    "SELECT bp.album_id, bp.book_ms, bp.updated FROM book_progress bp JOIN albums al ON al.id = bp.album_id \
                     WHERE bp.player = ?1 AND al.tracks > 0 ORDER BY bp.updated DESC",
                )?;
                st.query_map([player], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)))?.collect()
            })
            .unwrap_or_default();
        rows.into_iter()
            .map(|(album_id, book_ms, updated)| {
                let total_ms = self.album(album_id).map(|a| a.duration_ms as u64).unwrap_or(0);
                Progress { album_id, book_ms, total_ms, updated }
            })
            // finished = within the last minute (or 5% for short books)
            .filter(|p| p.total_ms == 0 || p.book_ms + 60_000.min(p.total_ms / 20) < p.total_ms)
            .collect()
    }

    pub fn start_book_session(&self, player: &str, album: AlbumId, start_ms: u64) -> Option<i64> {
        let now = chrono::Utc::now().timestamp();
        self.db
            .write(|c| {
                c.execute(
                    "INSERT INTO book_sessions(player, album_id, start_ms, end_ms, started, ended) VALUES(?1, ?2, ?3, ?3, ?4, ?4)",
                    params![player, album, start_ms as i64, now],
                )?;
                Ok(c.last_insert_rowid())
            })
            .ok()
    }

    pub fn update_book_session(&self, id: i64, end_ms: u64) {
        let now = chrono::Utc::now().timestamp();
        let _ = self.db.write(|c| c.execute("UPDATE book_sessions SET end_ms = ?2, ended = ?3 WHERE id = ?1", params![id, end_ms as i64, now]));
    }

    /// Listening sessions of a book on a player, most recent first.
    pub fn book_sessions(&self, player: &str, album: AlbumId, n: usize) -> Vec<Session> {
        self.db
            .read(|c| {
                let mut st = c.prepare_cached(
                    "SELECT id, start_ms, end_ms, started, ended FROM book_sessions WHERE player = ?1 AND album_id = ?2 \
                     AND end_ms > start_ms + 5000 ORDER BY ended DESC LIMIT ?3",
                )?;
                st.query_map(params![player, album, n as i64], |r| {
                    Ok(Session { id: r.get(0)?, start_ms: r.get::<_, i64>(1)? as u64, end_ms: r.get::<_, i64>(2)? as u64, started: r.get(3)?, ended: r.get(4)? })
                })?
                .collect()
            })
            .unwrap_or_default()
    }
}

/// "1:10:12" / "12:05"
pub fn hms(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locate() {
        let parts: Vec<Part> = [1000u32, 2000, 3000]
            .iter()
            .scan(0u64, |at, d| {
                let p = Part { track_id: 0, title: String::new(), start_ms: *at, duration_ms: *d };
                *at += *d as u64;
                Some(p)
            })
            .collect();
        assert_eq!(Library::book_locate(&parts, 0), (0, 0));
        assert_eq!(Library::book_locate(&parts, 1500), (1, 500));
        assert_eq!(Library::book_locate(&parts, 5999), (2, 2999));
        assert_eq!(Library::book_locate(&parts, 9999), (2, 0));
        assert_eq!(hms(4_212_000), "1:10:12");
    }
}
