//! Filesystem watcher: debounced rescans of just the folders that changed.
//!
//! Trill's own tag writes are skipped (the library was already updated from
//! those files), as are files the scanner doesn't read (covers, NFOs, hidden
//! and temporary files). A changed song or lyrics file rescans its folder; a
//! folder created, moved or removed rescans that folder. When the system
//! drops events, or too many folders changed at once, the whole library is
//! rescanned as before.

use crate::library::Format;
use crate::server::Server;
use notify::{RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Past this many changed folders, one whole rescan is simpler.
const MAX_FOLDERS: usize = 200;

enum Seen {
    Paths(Vec<PathBuf>),
    /// Events were lost (queue overflow) or came without paths.
    Everything,
}

pub fn start(server: Arc<Server>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Seen>();
    let reserved: Vec<_> = if server.cfg.library.intake {
        crate::intake::folder_paths(&server).flat_map(|(root, _)| {
            let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
            [crate::intake::inbox_of(&root), root.join(crate::intake::WORK)]
        }).collect()
    } else { vec![] };
    let watched: Vec<PathBuf> = server.cfg.library.music_dirs.iter().chain(&server.cfg.library.audiobook_dirs).cloned().collect();
    // Events name paths under the folder as configured; the library keeps
    // them under the real (canonical) folder.
    let roots: Vec<(PathBuf, PathBuf)> = watched.iter().map(|d| (d.clone(), d.canonicalize().unwrap_or_else(|_| d.clone()))).collect();
    let mut watcher = match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else {
            let _ = tx.send(Seen::Everything);
            return;
        };
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        if ev.need_rescan() || ev.paths.is_empty() {
            let _ = tx.send(Seen::Everything);
            return;
        }
        let paths: Vec<PathBuf> = ev.paths.iter().map(|p| canonical(&roots, p)).filter(|p| !reserved.iter().any(|dir| p.starts_with(dir))).collect();
        if !paths.is_empty() {
            let _ = tx.send(Seen::Paths(paths));
        }
    }) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("file watching unavailable: {e}");
            return;
        }
    };
    for d in &watched {
        if let Err(e) = watcher.watch(d, RecursiveMode::Recursive) {
            tracing::warn!("cannot watch {}: {e}", d.display());
        }
    }
    tokio::spawn(async move {
        let _keep = watcher;
        while let Some(first) = rx.recv().await {
            let mut everything = false;
            let mut paths: HashSet<PathBuf> = HashSet::new();
            let mut take = |seen: Seen| match seen {
                Seen::Everything => everything = true,
                Seen::Paths(p) => paths.extend(p),
            };
            take(first);
            // Bound the wait even if an importer is continuously writing.
            let started = tokio::time::Instant::now();
            loop {
                if started.elapsed() >= Duration::from_secs(12) {
                    break;
                }
                match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
                    Ok(Some(seen)) => take(seen),
                    Ok(None) => return,
                    Err(_) => break,
                }
            }
            if everything {
                tracing::info!("music folder changed (events were lost); rescanning everything");
                server.rescan(false);
                continue;
            }
            let roots: Vec<PathBuf> = server.cfg.library.music_dirs.iter().chain(&server.cfg.library.audiobook_dirs)
                .map(|d| d.canonicalize().unwrap_or_else(|_| d.clone())).collect();
            let mut paths: Vec<PathBuf> = paths.into_iter().collect();
            let s = server.clone();
            let folders = tokio::task::spawn_blocking(move || {
                let _guard = s.scan.file_changes.lock();
                match crate::library::analysis::import(&s.lib, &mut paths) {
                    Ok(0) => {}
                    Ok(n) => {
                        s.invalidate_views();
                        s.emit(None, &["rescan", "done"]);
                        tracing::info!("imported analysis for {n} tracks without rescanning");
                    }
                    Err(e) => tracing::warn!("analysis import failed, checking folders normally: {e}"),
                }
                folders_to_scan(&roots, &paths)
            }).await.unwrap_or(None);
            match folders {
                None => {
                    tracing::info!("music folder changed; rescanning everything");
                    server.rescan(false);
                }
                Some(f) if f.is_empty() => tracing::debug!("music folder changed, nothing the library uses (or Trill's own writes)"),
                Some(f) => {
                    tracing::info!("music folder changed; rescanning {} folder(s)", f.len());
                    server.rescan_folders(f);
                }
            }
        }
    });
}

/// `path` under the canonical library folder it was watched through.
fn canonical(roots: &[(PathBuf, PathBuf)], path: &Path) -> PathBuf {
    for (watched, real) in roots {
        if let Ok(rest) = path.strip_prefix(watched) {
            return real.join(rest);
        }
    }
    path.to_path_buf()
}

/// Is any part of `path` below its library folder hidden (the scanner skips
/// those, and Trill's temporary files are hidden)?
fn hidden(roots: &[PathBuf], path: &Path) -> bool {
    let rest = roots.iter().find_map(|r| path.strip_prefix(r).ok()).unwrap_or(path);
    rest.components().any(|c| {
        let n = c.as_os_str().to_string_lossy();
        n.starts_with('.') || n.starts_with("@eaDir")
    })
}

/// A file the scanner reads: a song or a lyrics sidecar.
fn scanned_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| Format::from_ext(e).is_some() || e.eq_ignore_ascii_case("lrc") || e.eq_ignore_ascii_case("txt"))
}

/// The folders to rescan for these changed paths: none for Trill's own
/// writes and files the scanner ignores; a song's or sidecar's folder; a
/// folder itself when it appeared, moved or went away. None means rescan
/// everything (a library folder itself changed, or too much did).
fn folders_to_scan(roots: &[PathBuf], paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if hidden(roots, p) {
            continue;
        }
        if roots.iter().any(|r| r == p) {
            return None;
        }
        if !roots.iter().any(|r| p.starts_with(r)) {
            continue;
        }
        let folder = match std::fs::metadata(p) {
            Ok(md) if md.is_dir() => p.clone(),
            Ok(_) if !scanned_file(p) => continue,
            Ok(_) if crate::library::tagedit::is_own_write(p) => continue,
            Ok(_) => p.parent()?.to_path_buf(),
            // Gone: a song or sidecar rescans its folder; anything else
            // might have been a folder, so it is scanned (finding nothing,
            // its songs leave the library). Gone covers or NFOs don't count.
            Err(_) if scanned_file(p) => p.parent()?.to_path_buf(),
            Err(_) if p.extension().is_some_and(|e| matches!(e.to_string_lossy().to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "nfo" | "webp" | "gif" | "cue" | "log" | "m3u" | "m3u8" | "pdf")) => continue,
            Err(_) => p.clone(),
        };
        if !out.contains(&folder) {
            out.push(folder);
        }
    }
    let out = crate::library::scan::outermost(&roots.iter().map(|r| (r.clone(), crate::library::Kind::Music)).collect::<Vec<_>>(), &out);
    if out.len() > MAX_FOLDERS {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("trill-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Artist/Album")).unwrap();
        dir
    }

    #[test]
    fn changed_song_rescans_its_folder_only() {
        let root = scratch("song");
        let song = root.join("Artist/Album/01.flac");
        std::fs::write(&song, b"x").unwrap();
        let got = folders_to_scan(std::slice::from_ref(&root), &[song.clone(), root.join("Artist/Album/cover.jpg"), root.join("Artist/Album/.01.flac.trill-tmp")]);
        assert_eq!(got, Some(vec![root.join("Artist/Album")]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn covers_nfos_and_hidden_files_change_nothing() {
        let root = scratch("ignored");
        let cover = root.join("Artist/Album/cover.jpg");
        std::fs::write(&cover, b"x").unwrap();
        let got = folders_to_scan(std::slice::from_ref(&root), &[cover, root.join("Artist/artist.nfo"), root.join(".Trash-1000/x.flac")]);
        assert_eq!(got, Some(vec![]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folders_that_appear_or_vanish_are_scanned_and_nested_ones_merge() {
        let root = scratch("dirs");
        let gone = root.join("Old Artist");
        let got = folders_to_scan(std::slice::from_ref(&root), &[root.join("Artist"), root.join("Artist/Album"), gone.clone(), root.join("Artist/Album/02.mp3")]);
        let mut got = got.unwrap();
        got.sort();
        assert_eq!(got, vec![root.join("Artist"), gone]);
        assert_eq!(folders_to_scan(std::slice::from_ref(&root), std::slice::from_ref(&root)), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
