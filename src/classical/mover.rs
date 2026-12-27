//! Move albums from Music into the Classical library. The files are renamed
//! on disk and the library rows follow them, so every track keeps its ID
//! and with it what Trill has learnt (audio analysis, works and movements,
//! lookups) instead of being forgotten and found again as new songs.

use crate::library::{AlbumId, Kind};
use crate::server::Server;
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// One folder moved: where from and to, and how many songs went with it.
#[derive(Debug, serde::Serialize)]
pub struct Moved {
    pub from: PathBuf,
    pub to: PathBuf,
    pub tracks: usize,
}

/// Tables that name an album by its key, which holds the album's folder.
const ALBUM_KEYS: &[&str] = &["classical_album_marks", "album_progress", "bedtime_books", "child_safe_books", "book_age_ratings"];

/// Move `albums` (Music albums with folders of their own) into the first
/// classical folder, keeping their place below the music folder
/// (`Artist/Album`). An artist folder moves whole, with its photos and
/// notes, when every album in it is moving.
pub fn move_albums(server: &Server, albums: &[AlbumId]) -> Result<Vec<Moved>, String> {
    let cfg = &server.cfg.library;
    let dest_root = cfg.classical_dirs.first().ok_or("No classical folder is set up (library.classical_dirs)")?;
    let dest_root = dest_root.canonicalize().map_err(|e| format!("{}: {e}", dest_root.display()))?;
    let music_roots: Vec<PathBuf> = cfg.music_dirs.iter().filter_map(|d| d.canonicalize().ok()).collect();
    let lib = &server.lib;
    let wanted: HashSet<AlbumId> = albums.iter().copied().collect();

    // Each album's folder, under which music folder.
    let mut folders: Vec<(PathBuf, PathBuf)> = Vec::new();
    for &id in albums {
        let al = lib.album(id).ok_or_else(|| format!("No album {id}"))?;
        if al.kind != Kind::Music {
            continue;
        }
        let dir = al.dir_id.ok_or_else(|| format!("“{}” has no folder of its own", al.title))?;
        let path: String = lib.db.read(|c| c.query_row("SELECT path FROM dirs WHERE id = ?1", [dir], |r| r.get(0))).map_err(|e| e.to_string())?;
        let path = PathBuf::from(path);
        let root = music_roots.iter().find(|r| path.starts_with(r) && path != **r)
            .ok_or_else(|| format!("“{}” isn't inside a music folder", al.title))?;
        folders.push((root.clone(), path));
    }

    // Move an artist folder whole when nothing else of the library is in it.
    let mut units: BTreeSet<(PathBuf, PathBuf)> = BTreeSet::new();
    for (root, path) in folders {
        let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let whole = parent != root && parent.starts_with(&root) && {
            let inside: Vec<i64> = lib.db.read(|c| {
                let mut st = c.prepare("SELECT DISTINCT coalesce(t.album_id, 0) FROM tracks t JOIN dirs d ON d.id = t.dir_id
                    WHERE d.path = ?1 OR substr(d.path, 1, length(?1) + 1) = ?1 || '/'")?;
                st.query_map([parent.to_string_lossy()], |r| r.get(0))?.collect()
            }).map_err(|e| e.to_string())?;
            !inside.is_empty() && inside.iter().all(|a| *a > 0 && wanted.contains(&(*a as AlbumId)))
        };
        units.insert((root, if whole { parent } else { path }));
    }

    let mut done = Vec::new();
    for (root, from) in units {
        if done.iter().any(|m: &Moved| from.starts_with(&m.from)) {
            continue;
        }
        let to = dest_root.join(from.strip_prefix(&root).map_err(|e| e.to_string())?);
        if to.exists() {
            return Err(format!("{} already exists; nothing more was moved", to.display()));
        }
        // Keep the watcher's rescan out until the rows match the files.
        let _files = server.scan.file_changes.lock();
        if let Some(p) = to.parent() {
            fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        fs::rename(&from, &to).map_err(|e| format!("moving {}: {e}", from.display()))?;
        match lib.db.write(|c| {
            let tx = c.transaction()?;
            let n = relocate(&tx, &dest_root, &from, &to)?;
            tx.commit()?;
            Ok(n)
        }) {
            Ok(tracks) => {
                tracing::info!("moved {} to {} ({tracks} songs) for the Classical library", from.display(), to.display());
                done.push(Moved { from, to, tracks });
            }
            Err(e) => {
                let back = fs::rename(&to, &from);
                return Err(format!("library update failed, {} put back{}: {e}", from.display(),
                    back.err().map(|b| format!(" (but couldn't be: {b})")).unwrap_or_default()));
            }
        }
    }
    if !done.is_empty() {
        lib.bump_generation();
        if let Err(e) = crate::classical::rebuild(lib) {
            tracing::warn!("classical index after the move: {e}");
        }
        server.invalidate_views();
        server.emit(None, &["rescan", "done"]);
    }
    Ok(done)
}

/// Point the library at a folder's new place: its folders, songs and albums
/// now belong to Classical, and records kept by path or album key follow.
fn relocate(tx: &Transaction, dest_root: &Path, from: &Path, to: &Path) -> rusqlite::Result<usize> {
    let (from_s, to_s) = (from.to_string_lossy().to_string(), to.to_string_lossy().to_string());
    // The classical folder and every folder between it and the new place.
    tx.execute("INSERT INTO dirs(parent, name, path, kind) VALUES(NULL, ?1, ?1, 2) ON CONFLICT(path) DO NOTHING", [dest_root.to_string_lossy()])?;
    let mut parent: i64 = tx.query_row("SELECT id FROM dirs WHERE path = ?1", [dest_root.to_string_lossy()], |r| r.get(0))?;
    let between: Vec<&Path> = to.ancestors().skip(1).take_while(|p| p.starts_with(dest_root) && *p != dest_root).collect();
    for dir in between.into_iter().rev() {
        let path = dir.to_string_lossy();
        let found: Option<i64> = tx.query_row("SELECT id FROM dirs WHERE path = ?1", [&path], |r| r.get(0)).optional()?;
        parent = match found {
            Some(id) => id,
            None => {
                let name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                tx.execute("INSERT INTO dirs(parent, name, path, kind) VALUES(?1, ?2, ?3, 2)", params![parent, name, path])?;
                tx.last_insert_rowid()
            }
        };
    }
    let under = "(path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/')";
    let dirs: Vec<i64> = {
        let mut st = tx.prepare(&format!("SELECT id FROM dirs WHERE {under}"))?;
        st.query_map([&from_s], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let ids = dirs.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    if ids.is_empty() {
        return Ok(0);
    }
    let albums: Vec<(i64, String)> = {
        let mut st = tx.prepare(&format!(
            "SELECT id, key FROM albums WHERE dir_id IN ({ids}) OR id IN (SELECT album_id FROM tracks WHERE dir_id IN ({ids}))"))?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    tx.execute(&format!("UPDATE dirs SET path = ?2 || substr(path, length(?1) + 1), kind = 2 WHERE {under}"), params![from_s, to_s])?;
    tx.execute("UPDATE dirs SET parent = ?1 WHERE path = ?2", params![parent, to_s])?;
    let tracks = tx.execute(&format!("UPDATE tracks SET kind = 2 WHERE dir_id IN ({ids})"), [])?;
    for (id, key) in albums {
        // The key ends with the album's folder.
        let new_key = match key.rsplit_once('\0') {
            Some((head, dir)) if Path::new(dir).starts_with(from) => format!("{head}\0{to_s}{}", &dir[from_s.len()..]),
            _ => key.clone(),
        };
        tx.execute("UPDATE albums SET kind = 2, key = ?2 WHERE id = ?1", params![id, new_key])?;
        if new_key != key {
            for table in ALBUM_KEYS {
                if !tx.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?.exists([table])? {
                    continue;
                }
                tx.execute(&format!("UPDATE OR IGNORE {table} SET album_key = ?2 WHERE album_key = ?1"), params![key, new_key])?;
            }
        }
    }
    for table in ["stats", "explicit_marks", "tag_edits", "cover_edits"] {
        tx.execute(&format!("UPDATE OR IGNORE {table} SET path = ?2 || substr(path, length(?1) + 1) WHERE substr(path, 1, length(?1) + 1) = ?1 || '/'"),
            params![from_s, to_s])?;
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_the_folder_and_keep_their_ids() {
        let dir = std::env::temp_dir().join(format!("trill-mover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lib = crate::library::Library::open(&dir.join("test.db")).unwrap();
        lib.db.write(|c| {
        c.execute_batch(
            "INSERT INTO dirs(id, parent, name, path, kind) VALUES(1, NULL, '/m', '/m', 0), (2, 1, 'Glass', '/m/Glass', 0), (3, 2, 'Glassworks', '/m/Glass/Glassworks', 0);
             INSERT INTO albums(id, key, kind, title, sort, title_from_tag, dir_id) VALUES(7, 'glassworks' || char(0) || 'philip glass' || char(0) || '/m/Glass/Glassworks', 0, 'Glassworks', 'glassworks', 1, 3);
             INSERT INTO tracks(id, dir_id, file, kind, title, sort, album_id, track_no, disc, year, duration_ms, sample_rate, bits, channels, bitrate, format, flags, size, mtime, added)
               VALUES(42, 3, '01.flac', 0, 'Opening', 'opening', 7, 1, 1, 1982, 1000, 44100, 16, 2, 900, 0, 0, 1, 1, 1);
             INSERT INTO stats(path, plays) VALUES('/m/Glass/Glassworks/01.flac', 3);",
        ).unwrap();
        let tx = c.transaction().unwrap();
        let n = relocate(&tx, Path::new("/c"), Path::new("/m/Glass"), Path::new("/c/Glass")).unwrap();
        tx.commit().unwrap();
        assert_eq!(n, 1);
        let (kind, path): (i64, String) = c.query_row("SELECT t.kind, d.path FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE t.id = 42", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((kind, path.as_str()), (2, "/c/Glass/Glassworks"));
        let (kind, key): (i64, String) = c.query_row("SELECT kind, key FROM albums WHERE id = 7", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(kind, 2);
        assert!(key.ends_with("\0/c/Glass/Glassworks"));
        let parent: String = c.query_row("SELECT p.path FROM dirs d JOIN dirs p ON p.id = d.parent WHERE d.path = '/c/Glass'", [], |r| r.get(0)).unwrap();
        assert_eq!(parent, "/c");
        let plays: i64 = c.query_row("SELECT plays FROM stats WHERE path = '/c/Glass/Glassworks/01.flac'", [], |r| r.get(0)).unwrap();
        assert_eq!(plays, 3);
        Ok(())
        }).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
