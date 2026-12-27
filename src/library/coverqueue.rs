//! New album covers: shown at once, saved in the music folders afterwards.
//!
//! The picture itself is kept in the library database until it is in place,
//! so nothing is lost if Trill stops or the folder can't be reached. Each
//! file still to be written has one row in `cover_edits`: `cover.jpg` in the
//! album's folder, or, when the folder holds other albums too, every song of
//! the album (the cover goes inside them). `artwork::original` shows a
//! waiting cover in place of the one on disk. `tagqueue`'s worker writes the
//! rows, under the same locks and with the same retries as tag edits.

use super::tagedit;
use super::*;
use rusqlite::Transaction;
use std::collections::HashSet;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS cover_images(id INTEGER PRIMARY KEY AUTOINCREMENT, jpeg BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS cover_edits(
 path TEXT PRIMARY KEY, embed INTEGER NOT NULL, image INTEGER NOT NULL, previous INTEGER, rev INTEGER NOT NULL,
 attempts INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0, error TEXT);
";

/// Where an album's folder cover lives (None when the folder holds other
/// albums too).
pub fn folder_cover(lib: &Library, id: AlbumId) -> Option<PathBuf> {
    if lib.album_folder_shared(id) {
        return None;
    }
    let al = lib.album(id)?;
    let first = *lib.album_track_ids(id).first()?;
    let dir = al.dir_id.and_then(|d| lib.dir(d)).map(|d| d.path).or_else(|| lib.track_path(first).and_then(|p| p.parent().map(|p| p.to_path_buf())))?;
    Some(dir.join("cover.jpg"))
}

fn previous_file(cover: &Path) -> PathBuf {
    cover.with_file_name("cover.previous.jpg")
}

/// Give an album a new cover. Touches no music file or folder. Returns where
/// it will be saved: "folder" or "embedded".
pub fn save(lib: &Library, id: AlbumId, picture: &[u8]) -> Result<&'static str, String> {
    let jpeg = tagedit::to_jpeg(picture)?;
    let songs: Vec<PathBuf> = lib.album_track_ids(id).into_iter().filter_map(|t| lib.track_path(t)).collect();
    if songs.is_empty() {
        return Err("unknown album".into());
    }
    let cover = folder_cover(lib, id);
    put(lib, cover.as_deref(), &songs, &jpeg, false)?;
    Ok(if cover.is_some() { "folder" } else { "embedded" })
}

/// Swap an album's cover with the one before it (so that can be undone too).
pub fn restore(lib: &Library, id: AlbumId) -> Result<(), String> {
    let cover = folder_cover(lib, id).ok_or("this album's cover is stored in its files; there's no earlier cover to restore")?;
    let jpeg = previous(lib, &cover).ok_or("there's no earlier cover to restore")?;
    put(lib, Some(&cover), &[], &jpeg, true)
}

/// Queue `jpeg` for the folder's `cover`, or for inside each of `songs`.
/// `swap`: a cover that was still waiting becomes the previous one.
fn put(lib: &Library, cover: Option<&Path>, songs: &[PathBuf], jpeg: &[u8], swap: bool) -> Result<(), String> {
    lib.db
        .write(|c| {
            let tx = c.transaction()?;
            tx.execute("INSERT INTO cover_images(jpeg) VALUES(?1)", [jpeg])?;
            let image = tx.last_insert_rowid();
            let add = |path: &Path, embed: bool| {
                tx.execute(
                    "INSERT INTO cover_edits(path, embed, image, rev) VALUES(?1, ?2, ?3, 1)
                     ON CONFLICT(path) DO UPDATE SET embed = ?2, previous = CASE WHEN ?4 THEN image END, image = ?3,
                       rev = rev + 1, attempts = 0, retry = 0, error = NULL",
                    params![path.to_string_lossy(), embed, image, swap],
                )
            };
            match cover {
                Some(cover) => {
                    add(cover, false)?;
                    // Covers for inside the songs, from when others shared the folder.
                    for p in songs {
                        tx.execute("DELETE FROM cover_edits WHERE path = ?1", [p.to_string_lossy()])?;
                    }
                }
                None => {
                    for p in songs {
                        add(p, true)?;
                    }
                }
            }
            tidy(&tx)?;
            changed_in(&tx)?;
            tx.commit()
        })
        .map_err(|e| format!("The library couldn't save that cover ({e})"))?;
    lib.bump_generation();
    tagqueue::wake();
    Ok(())
}

/// Drop pictures nothing waits for any more.
fn tidy(c: &Connection) -> DbResult<()> {
    c.execute("DELETE FROM cover_images WHERE id NOT IN (SELECT image FROM cover_edits) AND id NOT IN (SELECT previous FROM cover_edits WHERE previous IS NOT NULL)", [])?;
    Ok(())
}

/// Give covers new addresses in web pages, whose browsers keep them a while.
fn changed_in(c: &Connection) -> DbResult<()> {
    let last = c.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'covers'", [], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0);
    c.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('covers', ?1)", [chrono::Utc::now().timestamp_millis().max(last + 1).to_string()])?;
    Ok(())
}

/// A cover changed on disk by other means.
pub fn changed(lib: &Library) {
    let _ = lib.db.write(|c| changed_in(c));
}

/// When any cover last changed (milliseconds; 0 if none has).
pub fn version(lib: &Library) -> i64 {
    lib.db.read(|c| c.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'covers'", [], |r| r.get(0)).optional()).ok().flatten().unwrap_or(0)
}

fn image(c: &Connection, id: i64) -> DbResult<Vec<u8>> {
    c.prepare_cached("SELECT jpeg FROM cover_images WHERE id = ?1")?.query_row([id], |r| r.get(0))
}

/// The cover still to be written to `path` (a song, or a folder's cover.jpg).
pub(super) fn waiting(lib: &Library, path: &Path) -> Option<Vec<u8>> {
    lib.db
        .read(|c| {
            c.prepare_cached("SELECT i.jpeg FROM cover_edits e JOIN cover_images i ON i.id = e.image WHERE e.path = ?1")?
                .query_row([path.to_string_lossy()], |r| r.get(0))
                .optional()
        })
        .ok()
        .flatten()
}

/// The cover before the present one. While a new one waits, that is the one
/// still on disk (or the one a waiting swap set aside).
pub fn previous(lib: &Library, cover: &Path) -> Option<Vec<u8>> {
    let row: Option<(i64, Option<i64>)> = lib
        .db
        .read(|c| c.query_row("SELECT image, previous FROM cover_edits WHERE path = ?1", [cover.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?))).optional())
        .ok()?;
    if let Some((new, aside)) = row {
        if let Some(aside) = aside {
            return lib.db.read(|c| image(c, aside)).ok();
        }
        // The same picture on disk: it has just been written.
        if let Ok(old) = std::fs::read(cover)
            && lib.db.read(|c| image(c, new)).is_ok_and(|new| new != old)
        {
            return Some(old);
        }
    }
    std::fs::read(previous_file(cover)).ok()
}

pub fn has_previous(lib: &Library, cover: &Path) -> bool {
    let waiting = lib.db.read(|c| c.prepare_cached("SELECT 1 FROM cover_edits WHERE path = ?1")?.exists([cover.to_string_lossy()])).unwrap_or(false);
    previous_file(cover).exists() || waiting && (cover.exists() || previous(lib, cover).is_some())
}

/// A cover to write.
pub(super) struct Due {
    pub path: String,
    embed: bool,
    image: i64,
    previous: Option<i64>,
    pub rev: i64,
    pub attempts: u32,
}

const DUE: &str = "SELECT path, embed, image, previous, rev, attempts FROM cover_edits";

fn due_row(r: &rusqlite::Row) -> DbResult<Due> {
    Ok(Due { path: r.get(0)?, embed: r.get(1)?, image: r.get(2)?, previous: r.get(3)?, rev: r.get(4)?, attempts: r.get(5)? })
}

pub(super) fn due(c: &Connection, at: i64, most: usize) -> DbResult<Vec<Due>> {
    c.prepare_cached(&format!("{DUE} WHERE retry <= ?1 ORDER BY retry, rowid LIMIT ?2"))?.query_map(params![at, most as i64], due_row)?.collect()
}

impl Due {
    /// Put the cover where it belongs. The song that changed, if one did.
    /// `tagqueue::writing` must be held.
    pub(super) fn write(&self, lib: &Library) -> Result<Option<PathBuf>, String> {
        let load = |id: i64| lib.db.read(|c| image(c, id)).map_err(|e| e.to_string());
        let (path, jpeg) = (Path::new(&self.path), load(self.image)?);
        if self.embed {
            return Ok(tagedit::embed_cover(path, &jpeg)?.then(|| path.to_path_buf()));
        }
        let previous = self.previous.map(load).transpose()?;
        write_folder(path, &jpeg, previous.as_deref()).map_err(|e| {
            let e = e.to_string();
            format!("The cover couldn't be saved in “{}”: {}", folder_name(path), tagedit::disk_trouble(&e).unwrap_or(e))
        })?;
        Ok(None)
    }
}

fn folder_name(cover: &Path) -> String {
    cover.parent().and_then(|d| d.file_name()).unwrap_or_default().to_string_lossy().into_owned()
}

/// Make `jpeg` the folder's cover.jpg, keeping the one it replaces (or
/// `previous`, when given) as cover.previous.jpg. Doing it again after
/// stopping half-way ends the same.
fn write_folder(cover: &Path, jpeg: &[u8], previous: Option<&[u8]>) -> std::io::Result<()> {
    let place = |to: &Path, bytes: &[u8], keep: Option<&Path>| -> std::io::Result<()> {
        use std::io::Write;
        let tmp = tagedit::temp_path(to);
        let _ = std::fs::remove_file(&tmp);
        let done = (|| {
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            if let Some(keep) = keep
                && to.exists()
            {
                std::fs::rename(to, keep)?;
            }
            std::fs::rename(&tmp, to)
        })();
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done
    };
    let has = |p: &Path, bytes: &[u8]| std::fs::read(p).is_ok_and(|b| b == bytes);
    let old = previous_file(cover);
    if has(cover, jpeg) {
        // The newest cover.* is the one shown.
        let _ = std::fs::File::options().write(true).open(cover).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    } else {
        place(cover, jpeg, Some(&old))?;
    }
    if let Some(previous) = previous
        && !has(&old, previous)
    {
        place(&old, previous, None)?;
    }
    if let Some(Ok(d)) = cover.parent().map(std::fs::File::open) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Note how a write went. A cover chosen meanwhile stays, and is due.
pub(super) fn finish(tx: &Transaction, cover: &Due, retry: i64, error: Option<&str>) -> DbResult<()> {
    match error {
        None => {
            tx.execute("DELETE FROM cover_edits WHERE path = ?1 AND rev = ?2", params![cover.path, cover.rev])?;
            tidy(tx)
        }
        Some(e) => tx
            .execute("UPDATE cover_edits SET attempts = attempts + 1, retry = ?3, error = ?4 WHERE path = ?1 AND rev = ?2", params![cover.path, cover.rev, retry, e])
            .map(|_| ()),
    }
}

/// Finish what waits for a file about to leave the library, if it can be.
pub(super) fn settle(lib: &Library, path: &Path) {
    let _writing = tagqueue::writing();
    let row = lib.db.read(|c| c.query_row(&format!("{DUE} WHERE path = ?1"), [path.to_string_lossy()], due_row).optional()).ok().flatten();
    if let Some(row) = row {
        match row.write(lib) {
            Ok(_) => drop(forget(lib, &[row.path])),
            Err(e) => tracing::warn!("couldn't save a cover before its album was moved away: {e}"),
        }
    }
}

pub(super) fn forget(lib: &Library, paths: &[String]) -> DbResult<()> {
    lib.db.write(|c| {
        let tx = c.transaction()?;
        for p in paths {
            tx.execute("DELETE FROM cover_edits WHERE path = ?1", [p])?;
        }
        tidy(&tx)?;
        tx.commit()
    })
}

/// The albums that show the cover at this path.
fn albums_at(c: &Connection, path: &Path, embed: bool) -> DbResult<Vec<AlbumId>> {
    let (dir, file) = (path.parent().unwrap_or(path).to_string_lossy(), path.file_name().unwrap_or_default().to_string_lossy());
    let sql = if embed {
        "SELECT t.album_id FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE d.path = ?1 AND t.file = ?2 AND t.album_id IS NOT NULL"
    } else {
        "SELECT al.id FROM albums al JOIN dirs d ON d.id = al.dir_id WHERE d.path = ?1 AND al.tracks > 0 AND ?2 <> ''
         UNION SELECT t.album_id FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE d.path = ?1 AND t.album_id IS NOT NULL"
    };
    c.prepare_cached(sql)?.query_map(params![dir, file], |r| r.get(0))?.collect()
}

/// Albums with a cover waiting (or, given `paths`, with one waiting there).
pub fn albums(lib: &Library, paths: Option<&[String]>) -> Vec<AlbumId> {
    lib.db
        .read(|c| {
            let rows: Vec<(String, bool)> = c.prepare_cached("SELECT path, embed FROM cover_edits")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<DbResult<_>>()?;
            let mut out = HashSet::new();
            for (path, embed) in rows.iter().filter(|r| paths.is_none_or(|p| p.contains(&r.0))) {
                out.extend(albums_at(c, Path::new(path), *embed)?);
            }
            Ok(out.into_iter().collect())
        })
        .unwrap_or_default()
}

/// Covers that couldn't be saved: (path, error, next try, album, folder name).
pub(super) fn failures(c: &Connection) -> DbResult<Vec<(String, String, i64, Option<AlbumId>, String)>> {
    let rows: Vec<(String, bool, String, i64)> = c
        .prepare_cached("SELECT path, embed, error, retry FROM cover_edits WHERE error IS NOT NULL ORDER BY path")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<DbResult<_>>()?;
    rows.into_iter()
        .map(|(path, embed, error, retry)| {
            let p = Path::new(&path);
            let name = if embed { p.file_name().unwrap_or_default().to_string_lossy().into_owned() } else { folder_name(p) };
            let album = albums_at(c, p, embed)?.first().copied();
            Ok((path, error, retry, album, name))
        })
        .collect()
}

/// Covers follow files a scan finds moved. `moved` finds a song's new place.
pub(super) fn follow(tx: &Transaction, gone: &HashSet<TrackId>, moved: impl Fn(&Path) -> DbResult<Option<PathBuf>>) -> DbResult<()> {
    let rows: Vec<(String, bool)> = tx.prepare("SELECT path, embed FROM cover_edits")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<DbResult<_>>()?;
    for (path, embed) in rows {
        let old = Path::new(&path);
        let new = if embed {
            moved(old)?
        } else {
            // The folder moved if all its songs did, and to the same place.
            let Some(dir) = old.parent() else { continue };
            let songs: Vec<(TrackId, String, String)> = tx
                .prepare_cached("SELECT t.id, d.path, t.file FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE d.path = ?1 OR substr(d.path, 1, length(?1) + 1) = ?1 || '/'")?
                .query_map([dir.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<DbResult<_>>()?;
            let mut homes = HashSet::new();
            for (id, folder, file) in &songs {
                let song = Path::new(folder).join(file);
                let within = song.strip_prefix(dir).unwrap_or(&song);
                let new = if gone.contains(id) { moved(&song)? } else { None };
                homes.insert(new.filter(|n| n.ends_with(within)).and_then(|n| n.ancestors().nth(within.components().count()).map(Path::to_path_buf)));
            }
            match homes.into_iter().collect::<Vec<_>>().as_slice() {
                [Some(home)] => Some(home.join("cover.jpg")),
                _ => None,
            }
        };
        if let Some(new) = new {
            tx.execute("UPDATE OR IGNORE cover_edits SET path = ?2 WHERE path = ?1", params![path, new.to_string_lossy()])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tagqueue::tests::{Scratch, read, rename};
    use super::super::tagqueue::{self, Round};
    use super::*;
    use crate::medic::tests::tagged;

    fn picture(shade: u8) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(32, 32, image::Rgb([shade; 3]))
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90))
            .unwrap();
        out.into_inner()
    }
    fn shown(lib: &Library, song: &Path) -> Option<Vec<u8>> {
        artwork::original(lib, lib.find_track_by_path(song).unwrap()).map(|a| a.0)
    }
    fn pictures(lib: &Library) -> i64 {
        lib.db.read(|c| c.query_row("SELECT COUNT(*) FROM cover_images", [], |r| r.get(0))).unwrap()
    }
    fn write_all(s: &Scratch, lib: &Library) {
        while s.write(lib, chrono::Utc::now().timestamp()) != Round::default() {}
    }
    /// A second album in the same folder, so covers go inside the files.
    fn share(s: &Scratch, lib: &Library) -> AlbumId {
        tagged(&s.song(3), 220, "Other", "Elsewhere", 1, Some(1), true, true);
        s.rescan(lib);
        lib.track(lib.find_track_by_path(&s.song(1)).unwrap()).unwrap().album_id.unwrap()
    }

    #[test]
    fn a_cover_shows_at_once_and_reaches_the_folder() {
        let (s, lib) = Scratch::new();
        let id = lib.albums_of_test();
        let cover = folder_cover(&lib, id).unwrap();
        std::fs::write(&cover, picture(1)).unwrap();
        // Neither a scan, another writer nor a missing folder holds it up.
        let away = s.dir.join("unplugged");
        std::fs::rename(&s.roots[0].0, &away).unwrap();
        {
            let _scanning = s.scan.file_changes.lock();
            let _writer = tagqueue::writing();
            assert_eq!(save(&lib, id, &picture(2)), Ok("folder"));
            assert_eq!(shown(&lib, &s.song(1)), Some(picture(2)));
        }
        std::fs::rename(&away, &s.roots[0].0).unwrap();
        assert_eq!((shown(&lib, &s.song(2)), std::fs::read(&cover).unwrap()), (Some(picture(2)), picture(1)));
        // Neither a scan nor a new start brings the old one back.
        s.rescan(&lib);
        drop(lib);
        let lib = s.open();
        assert_eq!(shown(&lib, &s.song(1)), Some(picture(2)));
        write_all(&s, &lib);
        assert_eq!((std::fs::read(&cover).unwrap(), std::fs::read(previous_file(&cover)).unwrap()), (picture(2), picture(1)));
        assert_eq!((shown(&lib, &s.song(1)), tagqueue::count(&lib), pictures(&lib)), (Some(picture(2)), 0, 0));
        assert!(save(&lib, id, b"not a picture").is_err() && tagqueue::count(&lib) == 0);
    }

    #[test]
    fn the_last_cover_wins_and_the_one_before_can_come_back() {
        let (s, lib) = Scratch::new();
        let id = lib.albums_of_test();
        let cover = folder_cover(&lib, id).unwrap();
        let disk = |p: &Path| std::fs::read(p).ok();
        std::fs::write(&cover, picture(1)).unwrap();
        for shade in [2, 3, 4] {
            save(&lib, id, &picture(shade)).unwrap();
        }
        assert_eq!((pictures(&lib), previous(&lib, &cover)), (1, Some(picture(1))));
        // Swapped back before it was written, and once more, and again.
        restore(&lib, id).unwrap();
        assert_eq!((shown(&lib, &s.song(1)), previous(&lib, &cover)), (Some(picture(1)), Some(picture(4))));
        restore(&lib, id).unwrap();
        assert_eq!((shown(&lib, &s.song(1)), previous(&lib, &cover)), (Some(picture(4)), Some(picture(1))));
        restore(&lib, id).unwrap();
        write_all(&s, &lib);
        assert_eq!((disk(&cover), disk(&previous_file(&cover))), (Some(picture(1)), Some(picture(4))));
        // And with nothing waiting.
        assert!(has_previous(&lib, &cover));
        restore(&lib, id).unwrap();
        assert_eq!(shown(&lib, &s.song(1)), Some(picture(4)));
        write_all(&s, &lib);
        assert_eq!((disk(&cover), disk(&previous_file(&cover))), (Some(picture(4)), Some(picture(1))));
        assert_eq!(pictures(&lib), 0);
        // Chosen while others are being written.
        std::thread::scope(|sc| {
            let writer = sc.spawn(|| (0..30).for_each(|_| drop(s.write(&lib, chrono::Utc::now().timestamp()))));
            for shade in 10..40 {
                save(&lib, id, &picture(shade)).unwrap();
                assert_eq!(shown(&lib, &s.song(1)), Some(picture(shade)));
            }
            writer.join().unwrap();
        });
        write_all(&s, &lib);
        assert_eq!((disk(&cover), pictures(&lib)), (Some(picture(39)), 0));
    }

    #[test]
    fn covers_and_tags_for_the_same_song_both_arrive() {
        let (s, lib) = Scratch::new();
        let id = share(&s, &lib);
        assert_eq!(save(&lib, id, &picture(5)), Ok("embedded"));
        assert_eq!((shown(&lib, &s.song(1)), shown(&lib, &s.song(3))), (Some(picture(5)), None));
        let edits: Vec<_> = lib.album_track_ids(id).into_iter().map(|t| (t, tagedit::TagChanges { album: Some("After".into()), ..Default::default() })).collect();
        tagqueue::edit(&lib, &edits).unwrap();
        s.rescan(&lib);
        assert_eq!(shown(&lib, &s.song(2)), Some(picture(5)));
        write_all(&s, &lib);
        assert_eq!((read(&s.song(1)).album.as_str(), shown(&lib, &s.song(1)), shown(&lib, &s.song(3))), ("After", Some(picture(5)), None));
        // The library has read the files again, so nothing is left to do.
        assert!(!scan::scan(&lib, &s.roots, &[], false, false, &s.scan).changed);
        assert_eq!((tagqueue::count(&lib), pictures(&lib)), (0, 0));
    }

    #[test]
    fn a_failed_cover_is_kept_listed_and_can_be_tried_again_or_dropped() {
        let (s, lib) = Scratch::new();
        let id = lib.albums_of_test();
        let cover = folder_cover(&lib, id).unwrap();
        std::fs::write(&cover, picture(1)).unwrap();
        save(&lib, id, &picture(2)).unwrap();
        let (album, away) = (s.roots[0].0.join("Album"), s.dir.join("away"));
        std::fs::rename(&album, &away).unwrap();
        let at = chrono::Utc::now().timestamp();
        assert_eq!(s.write(&lib, at), Round { written: 0, failed: 1 });
        let failed = tagqueue::failures(&lib);
        assert_eq!((failed.len(), failed[0].album_id, failed[0].cover, failed[0].details, failed[0].retry), (1, Some(id), true, false, at + 30));
        assert!(failed[0].error.contains("“Album”: it isn't there any more"), "{}", failed[0].error);
        assert_eq!((s.write(&lib, at + 1), shown(&lib, &s.song(1))), (Round::default(), Some(picture(2))));
        std::fs::rename(&away, &album).unwrap();
        // Given up: the old cover again, and no old copy of the new one.
        let cache = s.dir.join("artwork");
        let small = || artwork::get(&lib, lib.find_track_by_path(&s.song(1)).unwrap(), artwork::parse_spec("cover_16x16.jpg"), &cache).unwrap().0;
        let new = small();
        assert_eq!(albums(&lib, Some(&failed[0].paths)), vec![id]);
        tagqueue::forget(&lib, &failed[0].paths).unwrap();
        artwork::forget(&cache, id);
        assert_ne!(small(), new);
        assert_eq!((shown(&lib, &s.song(1)), pictures(&lib), tagqueue::failures(&lib).len()), (Some(picture(1)), 0, 0));
        // Tried again instead.
        save(&lib, id, &picture(3)).unwrap();
        lib.db.write(|c| c.execute("UPDATE cover_edits SET retry = ?1, error = 'x'", [at + 9999])).unwrap();
        tagqueue::retry(&lib, &failed[0].paths).unwrap();
        assert_eq!(s.write(&lib, at).written, 1);
        assert_eq!(std::fs::read(&cover).unwrap(), picture(3));
    }

    #[test]
    fn a_waiting_cover_follows_its_folder() {
        let (s, lib) = Scratch::new();
        let id = lib.albums_of_test();
        save(&lib, id, &picture(2)).unwrap();
        rename(&lib, "After");
        let moved = s.roots[0].0.join("Renamed");
        std::fs::rename(s.roots[0].0.join("Album"), &moved).unwrap();
        s.rescan(&lib);
        assert_eq!(shown(&lib, &moved.join("01.flac")), Some(picture(2)));
        write_all(&s, &lib);
        assert_eq!(std::fs::read(moved.join("cover.jpg")).unwrap(), picture(2));
        assert_eq!(tagqueue::count(&lib), 0);
    }

    #[test]
    fn a_save_that_stopped_half_way_ends_the_same() {
        let dir = std::env::temp_dir().join(format!("trill-cover-{}", crate::security::random_hex(8)));
        std::fs::create_dir(&dir).unwrap();
        let cover = dir.join("cover.jpg");
        std::fs::write(&cover, b"old").unwrap();
        // The old one was set aside and Trill stopped.
        std::fs::rename(&cover, previous_file(&cover)).unwrap();
        std::fs::write(tagedit::temp_path(&cover), b"ne").unwrap();
        for _ in 0..2 {
            write_folder(&cover, b"new", None).unwrap();
            assert_eq!((std::fs::read(&cover).unwrap(), std::fs::read(previous_file(&cover)).unwrap()), (b"new".to_vec(), b"old".to_vec()));
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
