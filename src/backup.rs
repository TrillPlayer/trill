//! Daily database backups: a compact copy (`VACUUM INTO`) once a day, keeping
//! only the newest few, so backups take a bounded amount of space.

use crate::{library::Db, server::Server};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

const PREFIX: &str = "trill-";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn start(server: Arc<Server>) {
    let keep = server.cfg.backup.keep;
    if keep == 0 {
        return;
    }
    let dir = server.cfg.backup_dir();
    tokio::spawn(async move {
        // Let startup work (scans, artwork checks) settle first.
        tokio::time::sleep(Duration::from_secs(10 * 60)).await;
        loop {
            let (server, dir) = (server.clone(), dir.clone());
            let _ = tokio::task::spawn_blocking(move || {
                if due(&dir) {
                    run(&server.lib.db, &dir, keep);
                }
            })
            .await;
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    });
}

/// Backups in `dir`, oldest first (names sort by date).
fn backups(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(".db")))
        .collect();
    v.sort();
    v
}

fn due(dir: &Path) -> bool {
    let newest = backups(dir).last().and_then(|p| p.metadata().ok()).and_then(|m| m.modified().ok());
    newest.is_none_or(|t| SystemTime::now().duration_since(t).unwrap_or_default() >= DAY)
}

fn run(db: &Db, dir: &Path, keep: u32) {
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!("database backup: can't create {}: {e}", dir.display());
        return;
    }
    let name = format!("{PREFIX}{}.db", chrono::Local::now().format("%Y-%m-%d-%H%M"));
    let path = dir.join(&name);
    let part = dir.join(format!("{name}.part"));
    let _ = std::fs::remove_file(&part);
    let t0 = std::time::Instant::now();
    let made = db.read(|c| c.execute("VACUUM INTO ?1", [part.to_string_lossy()]));
    match made.map_err(|e| e.to_string()).and_then(|_| std::fs::rename(&part, &path).map_err(|e| e.to_string())) {
        Ok(()) => {
            let kib = path.metadata().map(|m| m.len() / 1024).unwrap_or(0);
            tracing::info!("database backed up to {} ({kib} KiB, {:.1?})", path.display(), t0.elapsed());
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            tracing::warn!("database backup failed: {e}");
            return;
        }
    }
    let all = backups(dir);
    for old in all.iter().take(all.len().saturating_sub(keep as usize)) {
        if let Err(e) = std::fs::remove_file(old) {
            tracing::warn!("database backup: can't remove {}: {e}", old.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_backups_oldest_first() {
        let dir = std::env::temp_dir().join(format!("trill-backups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["trill-2026-12-06-0300.db", "trill-2026-12-05-0300.db", "trill-2026-12-07-0300.db.part", "notes.txt"] {
            std::fs::write(dir.join(n), b"").unwrap();
        }
        let names: Vec<_> = backups(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["trill-2026-12-05-0300.db", "trill-2026-12-06-0300.db"]);
        assert!(!due(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn makes_a_copy_and_keeps_the_newest() {
        let dir = std::env::temp_dir().join(format!("trill-backup-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lib = crate::library::Library::open(&dir.join("live.db")).unwrap();
        lib.db.set_setting("uuid", Some("kept"));
        let out = dir.join("backups");
        std::fs::create_dir_all(&out).unwrap();
        for n in ["trill-2000-01-01-0000.db", "trill-2000-01-02-0000.db"] {
            std::fs::write(out.join(n), b"").unwrap();
        }
        run(&lib.db, &out, 2);
        let left = backups(&out);
        assert_eq!(left.len(), 2);
        assert!(left[0].ends_with("trill-2000-01-02-0000.db"));
        let copy = crate::library::Library::open(&left[1]).unwrap();
        assert_eq!(copy.db.get_setting("uuid").as_deref(), Some("kept"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
