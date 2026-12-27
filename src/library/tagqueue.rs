//! Edits from the album editor: saved in the library at once, written into
//! the files afterwards.
//!
//! An edit updates the library's rows and adds to `tag_edits` in one
//! transaction. Each file has one row there, holding every change it still
//! needs, so later edits join earlier ones and the last value of a field is
//! the one written. A worker writes the rows into the files and forgets each
//! once its file has it. Until then, whatever is read from a file has the
//! waiting edit laid over it (`overlay`, inside `scan::apply_in`), so a scan
//! can't bring the old tags back. A write that fails is tried again, less and
//! less often, and is listed in Medic and on the album's page meanwhile.
//! New covers (`coverqueue`) go through the same worker.

use super::scan::{self, RawTrack, ScanProgress};
use super::tagedit::{self, TagChanges};
use super::*;
use rusqlite::Transaction;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tag_edits(
 path TEXT PRIMARY KEY, changes TEXT NOT NULL, rev INTEGER NOT NULL,
 attempts INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0, error TEXT);
";

/// Files written before the library catches up with them.
const BATCH: usize = 25;
/// Seconds before each further try; the last is repeated.
const RETRY: &[i64] = &[30, 120, 600, 3600];

/// Held while a library file's tags are read, changed and put back (and
/// while the library then reads it), so two writers can't undo each other.
/// Taken after `ScanProgress::file_changes` where both are needed.
static WRITING: Mutex<()> = Mutex::new(());
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Something new is waiting to be written.
pub(super) fn wake() {
    WAKE.notify_one();
}

pub(crate) fn writing() -> parking_lot::MutexGuard<'static, ()> {
    WRITING.lock()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn parse(changes: &str) -> DbResult<TagChanges> {
    serde_json::from_str(changes).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

fn text(changes: &TagChanges) -> String {
    serde_json::to_string(changes).expect("tag changes are plain values")
}

/// Save edits in the library, to be written to the files by the worker.
/// All of them or none. Reads no files. Returns how many songs changed.
pub fn edit(lib: &Library, edits: &[(TrackId, TagChanges)]) -> Result<usize, String> {
    let edits: Vec<&(TrackId, TagChanges)> = edits.iter().filter(|(_, c)| !c.is_empty()).collect();
    for (_, c) in &edits {
        c.check()?;
    }
    if edits.is_empty() {
        return Ok(0);
    }
    lib.db
        .write(|c| {
            let tx = c.transaction()?;
            let mut raws = Vec::new();
            for (id, changes) in &edits {
                let raw = stored(&tx, *id)?;
                let path = raw.path.to_string_lossy().into_owned();
                let mut all = waiting_in(&tx, &path)?.unwrap_or_default();
                all.merge(changes);
                tx.execute(
                    "INSERT INTO tag_edits(path, changes, rev) VALUES(?1, ?2, 1)
                     ON CONFLICT(path) DO UPDATE SET changes = ?2, rev = rev + 1, attempts = 0, retry = 0, error = NULL",
                    params![path, text(&all)],
                )?;
                raws.push(raw);
            }
            let roots: Vec<(PathBuf, Kind)> = tx
                .prepare("SELECT path, kind FROM dirs WHERE parent IS NULL")?
                .query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), Kind::from_i64(r.get(1)?))))?
                .collect::<DbResult<_>>()?;
            scan::apply_in(&tx, &roots, raws, &[], false)?;
            tx.commit()
        })
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => "A song has just left the library. Open the album again.".to_string(),
            e => format!("The library couldn't save that ({e})"),
        })?;
    lib.bump_generation();
    WAKE.notify_one();
    Ok(edits.len())
}

/// A track as the library has it, in the form the scanner reads from files.
fn stored(tx: &Transaction, id: TrackId) -> DbResult<RawTrack> {
    let mut raw = tx
        .prepare_cached(
            "SELECT d.path, t.file, t.kind, t.title, CASE WHEN al.title_from_tag THEN al.title ELSE '' END, t.aa_tag, t.track_no, t.disc, t.year,
               t.duration_ms, t.sample_rate, t.bits, t.channels, t.bitrate, t.format, t.flags, t.rg_track, t.rg_album, t.size, t.mtime, t.added,
               t.lyrics, coalesce(t.series, ''), coalesce(t.series_part, '')
             FROM tracks t JOIN dirs d ON d.id = t.dir_id LEFT JOIN albums al ON al.id = t.album_id WHERE t.id = ?1",
        )?
        .query_row([id], |r| {
            let fl = r.get::<_, i64>(15)? as u8;
            let album_artist: String = r.get(5)?;
            Ok(RawTrack {
                id: Some(id),
                path: Path::new(&r.get::<_, String>(0)?).join(r.get::<_, String>(1)?),
                kind: Some(Kind::from_i64(r.get(2)?)),
                title: r.get(3)?,
                album: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                album_artists: if album_artist.is_empty() { vec![] } else { vec![album_artist] },
                track_no: r.get(6)?,
                disc: r.get(7)?,
                year: r.get(8)?,
                duration_ms: r.get(9)?,
                sample_rate: r.get(10)?,
                bits: r.get(11)?,
                channels: r.get(12)?,
                bitrate_kbps: r.get(13)?,
                format: Some(Format::from_u8(r.get::<_, i64>(14)? as u8)),
                explicit: if fl & flags::TAG_EXPLICIT != 0 { Some(true) } else if fl & flags::CLEAN != 0 { Some(false) } else { None },
                compilation: fl & flags::COMPILATION != 0,
                rg_track: r.get(16)?,
                rg_album: r.get(17)?,
                size: r.get::<_, i64>(18)? as u64,
                mtime: r.get(19)?,
                added: r.get(20)?,
                series: r.get(22)?,
                series_part: r.get(23)?,
                stored: Some((fl, r.get(21)?)),
                ..Default::default()
            })
        })?;
    let names = |sql: &str| -> DbResult<Vec<String>> { tx.prepare_cached(sql)?.query_map([id], |r| r.get(0))?.collect() };
    raw.artists = names("SELECT a.name FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id = ?1 AND ta.role = 0 ORDER BY ta.pos")?;
    raw.composers = names("SELECT a.name FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id = ?1 AND ta.role = 1 ORDER BY ta.pos")?;
    raw.genres = names("SELECT g.name FROM track_genres tg JOIN genres g ON g.id = tg.genre_id WHERE tg.track_id = ?1 ORDER BY g.id")?;
    raw.analysis = analysis::Analysis::load(tx, id)?;
    Ok(raw)
}

fn waiting_in(c: &Connection, path: &str) -> DbResult<Option<TagChanges>> {
    c.prepare_cached("SELECT changes FROM tag_edits WHERE path = ?1")?
        .query_row([path], |r| parse(&r.get::<_, String>(0)?))
        .optional()
}

/// The edit still to be written to the file at `path`.
pub(crate) fn waiting(lib: &Library, path: &Path) -> Option<TagChanges> {
    lib.db.read(|c| waiting_in(c, &path.to_string_lossy())).ok().flatten()
}

/// Lay waiting edits over tracks about to go into the library. An edit
/// follows its file when a scan finds it moved (`removed` tracks are the
/// ones no longer where they were).
pub(super) fn overlay(tx: &Transaction, raws: &mut [RawTrack], removed: &[TrackId]) -> DbResult<()> {
    let load = || -> DbResult<HashMap<String, TagChanges>> {
        tx.prepare("SELECT path, changes FROM tag_edits")?
            .query_map([], |r| Ok((r.get(0)?, parse(&r.get::<_, String>(1)?)?)))?
            .collect()
    };
    let mut edits = load()?;
    if !removed.is_empty() {
        let removed: HashSet<TrackId> = removed.iter().copied().collect();
        // Where a removed song is now, if that is plain.
        let moved = |old: &Path| -> DbResult<Option<PathBuf>> {
            let (Some(dir), Some(file)) = (old.parent(), old.file_name()) else { return Ok(None) };
            let gone: Option<(TrackId, i64, i64)> = tx
                .query_row(
                    "SELECT t.id, t.size, t.mtime FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE d.path = ?1 AND t.file = ?2",
                    params![dir.to_string_lossy(), file.to_string_lossy()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((id, size, mtime)) = gone.filter(|g| removed.contains(&g.0)) else { return Ok(None) };
            let mut found = raws.iter().filter(|r| {
                r.path != old && (r.id == Some(id) || (r.id.is_none() && r.size as i64 == size && r.mtime == mtime && r.path.file_name() == Some(file)))
            });
            Ok(match (found.next(), found.next()) {
                (Some(new), None) => Some(new.path.clone()),
                _ => None,
            })
        };
        coverqueue::follow(tx, &removed, moved)?;
        if edits.is_empty() {
            return Ok(());
        }
        for path in edits.keys() {
            if let Some(new) = moved(Path::new(path))? {
                tx.execute("UPDATE OR IGNORE tag_edits SET path = ?2 WHERE path = ?1", params![path, new.to_string_lossy()])?;
            }
        }
        edits = load()?;
    }
    for r in raws {
        if let Some(edit) = edits.get(r.path.to_string_lossy().as_ref()) {
            edit.apply(r);
        }
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq)]
pub struct Round {
    pub written: usize,
    pub failed: usize,
}

/// Write the edits and covers that are due into their files (up to a batch
/// of each), then read those files into the library. Nothing due: an empty round.
pub fn write_due(lib: &Library, roots: &[(PathBuf, Kind)], scan: &ScanProgress, at: i64) -> DbResult<Round> {
    let due = |c: &Connection| -> DbResult<Vec<(String, TagChanges, i64, u32)>> {
        c.prepare_cached("SELECT path, changes, rev, attempts FROM tag_edits WHERE retry <= ?1 ORDER BY retry, rowid LIMIT ?2")?
            .query_map(params![at, BATCH as i64], |r| Ok((r.get(0)?, parse(&r.get::<_, String>(1)?)?, r.get(2)?, r.get(3)?)))?
            .collect()
    };
    let covers_due = |c: &Connection| coverqueue::due(c, at, BATCH);
    if lib.db.read(due)?.is_empty() && lib.db.read(covers_due)?.is_empty() {
        return Ok(Round::default());
    }
    // A scan that has already read the old tags finishes first.
    let _files = scan.file_changes.lock();
    let _writing = writing();
    let mut round = Round::default();
    let mut paths = Vec::new();
    let mut results = Vec::new();
    for (path, changes, rev, attempts) in lib.db.read(due)? {
        let file = PathBuf::from(&path);
        let result = std::panic::catch_unwind(|| tagedit::write_tags(&file, &changes))
            .unwrap_or_else(|_| Err(format!("{}: its tags are in a form Trill can't change", file.file_name().unwrap_or_default().to_string_lossy())));
        match &result {
            Ok(_) => {
                round.written += 1;
                paths.push(file);
            }
            Err(e) => {
                round.failed += 1;
                tracing::warn!("couldn't write an edit to {path}: {e}");
            }
        }
        results.push((path, rev, attempts, result.err()));
    }
    let mut covers = Vec::new();
    for cover in lib.db.read(covers_due)? {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cover.write(lib))).unwrap_or_else(|_| Err("The song's tags are in a form Trill can't change".into()));
        let error = match result {
            Ok(song) => {
                round.written += 1;
                paths.extend(song.filter(|s| !paths.contains(s)));
                None
            }
            Err(e) => {
                round.failed += 1;
                tracing::warn!("couldn't save a cover at {}: {e}", cover.path);
                Some(e)
            }
        };
        covers.push((cover, error));
    }
    // An edit made meanwhile is still waiting, and is laid over this.
    scan::refresh(lib, roots, &paths);
    let again = |attempts: u32| at + RETRY[(attempts as usize).min(RETRY.len() - 1)];
    lib.db.write(|c| {
        let tx = c.transaction()?;
        for (path, rev, attempts, error) in &results {
            // Edited again while it was being written: it stays, and is due.
            match error {
                None => tx.execute("DELETE FROM tag_edits WHERE path = ?1 AND rev = ?2", params![path, rev])?,
                Some(e) => tx.execute(
                    "UPDATE tag_edits SET attempts = attempts + 1, retry = ?3, error = ?4 WHERE path = ?1 AND rev = ?2",
                    params![path, rev, again(*attempts), e],
                )?,
            };
        }
        for (cover, error) in &covers {
            coverqueue::finish(&tx, cover, again(cover.attempts), error.as_deref())?;
        }
        tx.commit()
    })?;
    Ok(round)
}

/// Write `changes` into a library file now, for the tools that report on
/// each file as they go. They replace what a waiting edit says about the
/// same fields.
pub fn write_now(lib: &Library, path: &Path, changes: &TagChanges) -> Result<bool, String> {
    let _writing = writing();
    let written = tagedit::write_tags(path, changes)?;
    let key = path.to_string_lossy();
    lib.db
        .write(|c| {
            let Some(mut edit) = waiting_in(c, &key)? else { return Ok(()) };
            edit.without(changes);
            if edit.is_empty() {
                c.execute("DELETE FROM tag_edits WHERE path = ?1", [&key])?;
            } else {
                c.execute("UPDATE tag_edits SET changes = ?2 WHERE path = ?1", params![key, text(&edit)])?;
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    Ok(written)
}

/// Finish what is waiting for files about to leave the library, as far as
/// they can be written.
pub fn settle(lib: &Library, paths: &[PathBuf]) {
    for path in paths {
        if let Some(edit) = waiting(lib, path)
            && let Err(e) = write_now(lib, path, &edit)
        {
            tracing::warn!("couldn't write an edit before the file was moved away: {e}");
        }
        coverqueue::settle(lib, path);
    }
}

/// An album (or a file outside any album) with edits that couldn't be written.
#[derive(Debug, Serialize)]
pub struct Failure {
    pub album_id: Option<AlbumId>,
    pub title: String,
    pub book: bool,
    pub error: String,
    /// When it is tried again (Unix seconds).
    pub retry: i64,
    /// Whether the details, the cover or both are waiting.
    pub details: bool,
    pub cover: bool,
    pub paths: Vec<String>,
}

/// Edits and covers that couldn't be written, by album.
pub fn failures(lib: &Library) -> Vec<Failure> {
    let rows: Vec<(String, String, i64)> = lib
        .db
        .read(|c| {
            c.prepare_cached("SELECT path, error, retry FROM tag_edits WHERE error IS NOT NULL ORDER BY path")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })
        .unwrap_or_default();
    let details = rows.into_iter().map(|(path, error, retry)| {
        let album = lib.find_track_by_path(Path::new(&path)).and_then(|t| lib.track(t)).and_then(|t| t.album_id);
        let name = Path::new(&path).file_name().unwrap_or_default().to_string_lossy().into_owned();
        (false, (path, error, retry, album, name))
    });
    let covers = lib.db.read(coverqueue::failures).unwrap_or_default();
    let mut out: Vec<Failure> = Vec::new();
    for (cover, (path, error, retry, album, name)) in details.chain(covers.into_iter().map(|c| (true, c))) {
        let album = album.and_then(|a| lib.album(a));
        let id = album.as_ref().map(|a| a.id);
        match out.iter_mut().find(|f| (id.is_some() && f.album_id == id) || f.paths.contains(&path)) {
            Some(f) => {
                f.retry = f.retry.min(retry);
                f.cover |= cover;
                f.details |= !cover;
                if !f.paths.contains(&path) {
                    f.paths.push(path);
                }
            }
            None => out.push(Failure {
                album_id: id,
                title: album.as_ref().map_or(name, |a| a.title.clone()),
                book: album.is_some_and(|a| a.kind == Kind::Audiobook),
                error,
                retry,
                details: !cover,
                cover,
                paths: vec![path],
            }),
        }
    }
    out
}

/// How many files still have edits or covers to come, failed ones included.
pub fn count(lib: &Library) -> usize {
    lib.db.read(|c| c.query_row("SELECT (SELECT COUNT(*) FROM tag_edits) + (SELECT COUNT(*) FROM cover_edits)", [], |r| r.get::<_, i64>(0))).unwrap_or(0) as usize
}

/// Try these files again now.
pub fn retry(lib: &Library, paths: &[String]) -> DbResult<()> {
    lib.db.write(|c| {
        for p in paths {
            c.execute("UPDATE tag_edits SET retry = 0 WHERE path = ?1", [p])?;
            c.execute("UPDATE cover_edits SET retry = 0 WHERE path = ?1", [p])?;
        }
        Ok(())
    })?;
    WAKE.notify_one();
    Ok(())
}

/// Give up on writing to these files. The caller re-reads them, so the
/// library goes back to what they say.
pub fn forget(lib: &Library, paths: &[String]) -> DbResult<()> {
    let _writing = writing();
    lib.db.write(|c| {
        for p in paths {
            c.execute("DELETE FROM tag_edits WHERE path = ?1", [p])?;
        }
        Ok(())
    })?;
    coverqueue::forget(lib, paths)
}

/// Write edits as they are made, starting with any left from last time.
pub fn start(server: Arc<crate::server::Server>) {
    let _ = server.lib.db.write(|c| c.execute_batch("UPDATE tag_edits SET retry = 0; UPDATE cover_edits SET retry = 0;"));
    // In case Trill stopped between saving a cover and dropping old copies.
    for id in coverqueue::albums(&server.lib, None) {
        artwork::forget(&server.cfg.artwork_cache(), id);
    }
    tokio::spawn(async move {
        loop {
            let s = server.clone();
            let round = tokio::task::spawn_blocking(move || {
                let round = write_due(&s.lib, &s.cfg.library.roots(), &s.scan, now());
                if round.as_ref().is_ok_and(|r| r.written > 0) {
                    s.library_updated();
                }
                round
            })
            .await;
            let wait = match round {
                Ok(Ok(r)) if r != Round::default() => continue,
                Ok(Ok(_)) => {
                    let next: Option<i64> = server.lib.db.read(|c| c.query_row("SELECT MIN(retry) FROM (SELECT retry FROM tag_edits UNION ALL SELECT retry FROM cover_edits)", [], |r| r.get(0))).ok().flatten();
                    next.map_or(3600, |t| (t - now()).clamp(1, 3600))
                }
                Ok(Err(e)) => {
                    tracing::error!("writing edits to files: {e}");
                    60
                }
                Err(e) => {
                    tracing::error!("writing edits to files stopped: {e}");
                    60
                }
            };
            tokio::select! { _ = WAKE.notified() => {}, _ = tokio::time::sleep(std::time::Duration::from_secs(wait as u64)) => {} }
        }
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::medic::tests::tagged;
    use crate::server::Server;

    pub struct Scratch {
        pub dir: PathBuf,
        pub roots: Vec<(PathBuf, Kind)>,
        pub scan: ScanProgress,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Scratch {
        /// A library of one album, "Before", with two songs.
        pub fn new() -> (Self, Library) {
            let dir = std::env::temp_dir().join(format!("trill-tagqueue-{}", crate::security::random_hex(8)));
            let music = dir.join("music");
            tagged(&music.join("Album/01.flac"), 200, "One", "Before", 1, Some(1), true, true);
            tagged(&music.join("Album/02.flac"), 210, "Two", "Before", 2, Some(1), true, true);
            let s = Scratch { roots: vec![(music, Kind::Music)], scan: Default::default(), dir };
            let lib = s.open();
            s.rescan(&lib);
            (s, lib)
        }
        pub fn open(&self) -> Library {
            Library::open(&self.dir.join("trill.db")).unwrap()
        }
        pub fn rescan(&self, lib: &Library) {
            scan::scan(lib, &self.roots, &[], true, false, &self.scan);
        }
        pub fn song(&self, n: u32) -> PathBuf {
            self.roots[0].0.join(format!("Album/0{n}.flac"))
        }
        pub fn write(&self, lib: &Library, at: i64) -> Round {
            write_due(lib, &self.roots, &self.scan, at).unwrap()
        }
    }

    pub fn read(path: &Path) -> RawTrack {
        scan::read_file(path, path.metadata().unwrap().len(), 0)
    }
    fn album_title(lib: &Library, song: &Path) -> String {
        lib.track(lib.find_track_by_path(song).unwrap()).unwrap().album
    }
    pub fn rename(lib: &Library, title: &str) -> usize {
        let id = lib.albums_of_test();
        let edits: Vec<_> = lib.album_track_ids(id).into_iter().map(|t| (t, TagChanges { album: Some(title.into()), ..Default::default() })).collect();
        edit(lib, &edits).unwrap()
    }
    impl Library {
        pub fn albums_of_test(&self) -> AlbumId {
            self.db.read(|c| c.query_row("SELECT id FROM albums WHERE tracks > 0", [], |r| r.get(0))).unwrap()
        }
    }

    #[test]
    fn saves_at_once_without_the_files() {
        let (s, lib) = Scratch::new();
        // Neither a scan in progress nor missing files hold up a save.
        let _scanning = s.scan.file_changes.lock();
        let _writer = writing();
        std::fs::rename(&s.roots[0].0, s.dir.join("unplugged")).unwrap();
        let id = lib.find_track_by_path(&s.song(1)).unwrap();
        let before = lib.track(id).unwrap();
        let change = TagChanges {
            title: Some("Uno".into()), artist: Some("Someone & Another".into()), album: Some("After".into()), year: Some("2001".into()),
            genre: Some("Jazz; Blues".into()), track: Some(7), disc: Some(2), ..Default::default()
        };
        assert_eq!(edit(&lib, &[(id, change)]), Ok(1));
        let t = lib.track(id).unwrap();
        assert_eq!((t.title.as_str(), t.album.as_str(), t.year, t.track_no, t.disc), ("Uno", "After", 2001, 7, 2));
        assert_eq!(t.artist_names(), "Someone, Another");
        assert_eq!(t.genres.iter().map(|g| g.1.as_str()).collect::<HashSet<_>>(), HashSet::from(["Jazz", "Blues"]));
        // It has left "Before", and everything not edited is as it was.
        assert_ne!(t.album_id, before.album_id);
        assert_eq!((t.duration_ms, t.mtime, t.added, t.flags), (before.duration_ms, before.mtime, before.added, before.flags));
        assert_eq!(count(&lib), 1);
    }

    #[test]
    fn nothing_is_saved_when_part_of_an_edit_is_wrong() {
        let (s, lib) = Scratch::new();
        let ids = lib.album_track_ids(lib.albums_of_test());
        let good = TagChanges { album: Some("After".into()), ..Default::default() };
        let bad = TagChanges { year: Some("soon".into()), ..Default::default() };
        assert!(edit(&lib, &[(ids[0], good.clone()), (ids[1], bad)]).is_err());
        assert!(edit(&lib, &[(ids[0], good), (999_999, TagChanges { track: Some(1), ..Default::default() })]).is_err());
        assert_eq!((count(&lib), album_title(&lib, &s.song(1))), (0, "Before".into()));
    }

    #[test]
    fn an_edit_reaches_the_file_and_keeps_the_album() {
        let (s, lib) = Scratch::new();
        assert_eq!(rename(&lib, "After"), 2);
        let album = lib.albums_of_test();
        assert_eq!(read(&s.song(1)).album, "Before");
        assert_eq!(s.write(&lib, now()), Round { written: 2, failed: 0 });
        assert_eq!(read(&s.song(1)).album, "After");
        assert_eq!((count(&lib), lib.albums_of_test()), (0, album));
        // The watcher knows the write, and the next scan has nothing to read.
        assert!(tagedit::is_own_write(&s.song(1)));
        assert!(!scan::scan(&lib, &s.roots, &[], false, false, &s.scan).changed);
        assert_eq!(s.write(&lib, now()), Round::default());
    }

    #[test]
    fn a_rescan_keeps_waiting_edits() {
        let (s, lib) = Scratch::new();
        rename(&lib, "After");
        s.rescan(&lib);
        assert_eq!(album_title(&lib, &s.song(1)), "After");
        scan::refresh(&lib, &s.roots, &[s.song(2)]);
        assert_eq!(album_title(&lib, &s.song(2)), "After");
        // The folder is renamed before the files are written: found again.
        let moved = s.roots[0].0.join("Renamed");
        std::fs::rename(s.roots[0].0.join("Album"), &moved).unwrap();
        s.rescan(&lib);
        assert_eq!(album_title(&lib, &moved.join("01.flac")), "After");
        assert_eq!(s.write(&lib, now()).written, 2);
        assert_eq!(read(&moved.join("02.flac")).album, "After");
    }

    #[test]
    fn the_last_of_quick_edits_wins() {
        let (s, lib) = Scratch::new();
        let id = lib.find_track_by_path(&s.song(1)).unwrap();
        let title = |t: &str| TagChanges { title: Some(t.into()), ..Default::default() };
        edit(&lib, &[(id, TagChanges { genre: Some("Jazz".into()), ..title("First") })]).unwrap();
        edit(&lib, &[(id, title("Second"))]).unwrap();
        assert_eq!(count(&lib), 1);
        // More arrive while the file is being written.
        std::thread::scope(|sc| {
            let writer = sc.spawn(|| (0..30).map(|_| s.write(&lib, now()).written).sum::<usize>());
            for n in 0..30 {
                edit(&lib, &[(id, title(&format!("Take {n}")))]).unwrap();
            }
            edit(&lib, &[(id, title("Third"))]).unwrap();
            assert!(writer.join().unwrap() > 0);
        });
        while s.write(&lib, now()) != Round::default() {}
        let file = read(&s.song(1));
        assert_eq!((file.title.as_str(), file.genres), ("Third", vec!["Jazz".to_string()]));
        assert_eq!(lib.track(id).unwrap().title, "Third");
        // A tool that writes the file itself replaces what was waiting.
        edit(&lib, &[(id, title("Fourth"))]).unwrap();
        write_now(&lib, &s.song(1), &title("Fifth")).unwrap();
        assert_eq!((count(&lib), read(&s.song(1)).title.as_str()), (0, "Fifth"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_write_is_kept_shown_and_tried_again() {
        use std::os::unix::fs::PermissionsExt;
        let (s, lib) = Scratch::new();
        let folder = s.roots[0].0.join("Album");
        let lock = |on: bool| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(if on { 0o555 } else { 0o755 })).unwrap();
        lock(true);
        if std::fs::write(folder.join("probe"), b"").is_ok() {
            lock(false);
            return; // root ignores permissions
        }
        rename(&lib, "After");
        let at = now();
        let round = s.write(&lib, at);
        s.rescan(&lib);
        let kept = album_title(&lib, &s.song(1));
        let failed = failures(&lib);
        // Not again straight away, but later, and less often each time.
        let too_soon = s.write(&lib, at + 1);
        let again = s.write(&lib, at + 30);
        let next = failures(&lib)[0].retry;
        lock(false);
        assert_eq!(round, Round { written: 0, failed: 2 });
        assert_eq!(kept, "After");
        assert_eq!((failed.len(), failed[0].title.as_str(), failed[0].paths.len()), (1, "After", 2));
        assert!(failed[0].error.contains("isn't allowed to change it"), "{}", failed[0].error);
        assert_eq!((too_soon, again.failed, next), (Round::default(), 2, at + 150));
        assert_eq!(read(&s.song(1)).album, "Before");
        retry(&lib, &failed[0].paths).unwrap();
        assert_eq!(s.write(&lib, at + 31).written, 2);
        assert!(failures(&lib).is_empty() && read(&s.song(1)).album == "After");
    }

    #[test]
    fn a_missing_file_says_so_and_can_be_given_up() {
        let (s, lib) = Scratch::new();
        rename(&lib, "After");
        let away = s.dir.join("away.flac");
        std::fs::rename(s.song(1), &away).unwrap();
        assert_eq!(s.write(&lib, now()), Round { written: 1, failed: 1 });
        let failed = failures(&lib);
        assert!(failed[0].error.contains("isn't there any more"), "{}", failed[0].error);
        std::fs::rename(&away, s.song(1)).unwrap();
        forget(&lib, &failed[0].paths).unwrap();
        scan::refresh(&lib, &s.roots, &[s.song(1)]);
        assert_eq!((count(&lib), album_title(&lib, &s.song(1))), (0, "Before".into()));
    }

    /// The server is stopped after an edit is saved and before it is written.
    #[tokio::test]
    async fn waiting_edits_are_written_after_a_restart() {
        let (s, lib) = Scratch::new();
        rename(&lib, "After");
        lib.db.write(|c| c.execute("UPDATE tag_edits SET retry = ?1, error = 'x'", [now() + 9999])).unwrap();
        drop(lib);
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = s.dir.clone();
        cfg.library.music_dirs = vec![s.roots[0].0.clone()];
        let (server, _rx) = Server::new(cfg);
        assert_eq!(count(&server.lib), 2);
        start(server.clone());
        for _ in 0..200 {
            if count(&server.lib) == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(count(&server.lib), 0);
        assert_eq!(read(&s.song(2)).album, "After");
        assert_eq!(album_title(&server.lib, &s.song(2)), "After");
    }
}
