//! Ending async work that blocking threads wait for, before the runtime goes.
//!
//! When the Tokio runtime shuts down it drops its tasks, but it can't drop a
//! future a blocking thread is driving with `Handle::block_on` (a plugin's
//! web request, say). It wakes them instead, and any timer in one then panics
//! because the clock has gone, which ends the program (`panic = "abort"`).
//! So those threads use `Gate::block_on` here, and `main` calls `stop` while
//! the runtime is still whole.

use std::future::Future;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::watch;

/// How long to wait for the work to end. It only has to reach its next await.
const PATIENCE: Duration = Duration::from_secs(3);

pub struct Gate {
    /// True once closed. Each piece of work holds a receiver while it runs.
    closed: watch::Sender<bool>,
}

static GATE: std::sync::LazyLock<Gate> = std::sync::LazyLock::new(Gate::new);

impl Gate {
    fn new() -> Self {
        Gate { closed: watch::Sender::new(false) }
    }

    /// Run `work` to its end on this thread, or drop it when Trill shuts
    /// down (None). After that, `work` isn't started at all.
    fn block_on<T>(&self, host: &Handle, work: impl Future<Output = T>) -> Option<T> {
        // Taken before looking, so `close` either waits for this or is seen.
        let mut closed = self.closed.subscribe();
        host.block_on(async {
            tokio::select! {
                biased;
                _ = closed.wait_for(|c| *c) => None,
                done = work => Some(done),
            }
        })
    }

    /// Refuse new work, drop what is running, and wait until it has gone.
    async fn close(&self) -> bool {
        self.closed.send_replace(true);
        tokio::time::timeout(PATIENCE, self.closed.closed()).await.is_ok()
    }
}

/// `Handle::block_on` for a thread that may outlive the runtime: None when
/// Trill is shutting down.
pub fn block_on<T>(host: &Handle, work: impl Future<Output = T>) -> Option<T> {
    GATE.block_on(host, work)
}

/// The last thing before the runtime is dropped.
pub async fn stop() {
    if !GATE.close().await {
        tracing::warn!("some requests didn't stop in time for the shutdown");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;

    /// Shut a runtime down while a blocking thread waits on a timer, as a
    /// plugin does between requests. Returns how the thread ended.
    fn shut_down_during(gate: Option<Arc<Gate>>) -> std::thread::Result<Option<()>> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (started, running) = mpsc::channel();
        let (ended, end) = mpsc::channel();
        let (host, own) = (rt.handle().clone(), gate.clone());
        rt.spawn_blocking(move || {
            let work = async {
                started.send(()).unwrap();
                tokio::time::sleep(Duration::from_secs(600)).await;
            };
            let run = || match own {
                Some(gate) => gate.block_on(&host, work),
                None => Some(host.block_on(work)),
            };
            ended.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))).unwrap();
        });
        running.recv().unwrap();
        if let Some(gate) = &gate {
            assert!(rt.block_on(gate.close()));
        }
        rt.shutdown_timeout(Duration::from_secs(5));
        end.recv_timeout(Duration::from_secs(5)).expect("the thread ended")
    }

    #[test]
    fn a_waiting_thread_ends_quietly_at_shutdown() {
        // What Tokio does to a timer left running: the crash this prevents.
        let crash = shut_down_during(None).unwrap_err();
        let said = crash.downcast_ref::<String>().cloned().or_else(|| crash.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
        assert!(said.contains("being shutdown"), "{said}");

        assert!(matches!(shut_down_during(Some(Arc::new(Gate::new()))), Ok(None)));
    }

    #[test]
    fn nothing_starts_after_the_gate_closes() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let gate = Gate::new();
        assert_eq!(gate.block_on(rt.handle(), async { 7 }), Some(7));
        assert!(rt.block_on(gate.close()));
        let host = rt.handle().clone();
        rt.shutdown_timeout(Duration::from_secs(1));
        // Even with the runtime gone: the timer is never looked at.
        assert_eq!(gate.block_on(&host, async { tokio::time::sleep(Duration::from_millis(1)).await }), None);
    }
}
