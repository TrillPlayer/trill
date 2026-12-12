//! Restarting Trill from inside, so settings saved in the browser that are
//! only read at start take effect.
//!
//! A restart asked for this way waits until no player is in the middle of a
//! bedtime story, then shuts down the same way as on SIGTERM (players note
//! where they are and carry on afterwards) and starts the very same program
//! again with the same arguments. It re-runs the running build
//! (`/proc/self/exe`), never whatever has since been built on disk, so it
//! can't bypass `scripts/deploy.sh`.

use crate::server::Server;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

/// Told when it's time to shut down and start again.
pub static NOW: Notify = Notify::const_new();
static WAITING: AtomicBool = AtomicBool::new(false);

/// Whether a restart has been asked for and hasn't happened yet.
pub fn pending() -> bool {
    WAITING.load(Ordering::Relaxed)
}

/// Names of the players playing a bedtime story right now.
pub async fn bedtime_playing(server: &Server) -> Vec<String> {
    server.call(|c| c.players.values()
        .filter(|p| p.bedtime_end.is_some() && p.mode == crate::core::Mode::Play)
        .map(|p| p.name.clone()).collect()).await
}

/// Restart once no bedtime story is playing. Asking again while one is
/// already waiting changes nothing.
pub fn when_idle(server: Arc<Server>) {
    if WAITING.swap(true, Ordering::Relaxed) {
        return;
    }
    tokio::spawn(async move {
        loop {
            let busy = bedtime_playing(&server).await;
            if busy.is_empty() {
                break;
            }
            tracing::info!("restart waiting for bedtime players: {}", busy.join(", "));
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
        tracing::info!("restarting to apply saved settings");
        NOW.notify_one();
    });
}

/// Replace this process with a fresh copy of the same build and arguments.
pub fn exec_self() -> ! {
    use std::os::unix::process::CommandExt;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let error = std::process::Command::new("/proc/self/exe").arg0(std::env::args_os().next().unwrap_or_default()).args(args).exec();
    tracing::error!("couldn't restart: {error}");
    std::process::exit(1);
}
