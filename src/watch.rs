//! Filesystem watcher: debounced incremental rescans when music changes.

use crate::server::Server;
use notify::{RecursiveMode, Watcher};
use std::sync::Arc;
use std::time::Duration;

pub fn start(server: Arc<Server>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let reserved: Vec<_> = if server.cfg.library.intake {
        crate::intake::folder_paths(&server).flat_map(|(root, _)| {
            let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
            [root.join(crate::intake::INBOX), root.join(crate::intake::WORK)]
        }).collect()
    } else { vec![] };
    let mut watcher = match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res
            && !matches!(ev.kind, notify::EventKind::Access(_))
            && (ev.paths.is_empty() || ev.paths.iter().any(|path| !reserved.iter().any(|dir| path.starts_with(dir)))) {
                let _ = tx.send(());
            }
    }) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("file watching unavailable: {e}");
            return;
        }
    };
    for d in server.cfg.library.music_dirs.iter().chain(&server.cfg.library.audiobook_dirs) {
        if let Err(e) = watcher.watch(d, RecursiveMode::Recursive) {
            tracing::warn!("cannot watch {}: {e}", d.display());
        }
    }
    tokio::spawn(async move {
        let _keep = watcher;
        while rx.recv().await.is_some() {
            // debounce: wait for 5s of quiet
            loop {
                match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
                    Ok(Some(())) => continue,
                    Ok(None) => return,
                    Err(_) => break,
                }
            }
            tracing::info!("music folder changed; rescanning");
            server.rescan(false);
        }
    });
}
