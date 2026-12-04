//! What the server is busy with, for the web app's sidebar: lookups on the
//! internet, podcast checks. Work registers itself with
//! [`begin`] and is listed until the returned guard is dropped; the last few
//! finished items are kept too.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    pub id: u64,
    /// What kind of work: "lookup", "podcast", "scan", "artwork".
    pub kind: &'static str,
    pub label: String,
    pub detail: String,
    /// Unix ms.
    pub started: i64,
    pub finished: Option<i64>,
}

struct Reg {
    running: Vec<Item>,
    recent: VecDeque<Item>,
}

static REG: LazyLock<Mutex<Reg>> = LazyLock::new(|| Mutex::new(Reg { running: vec![], recent: VecDeque::new() }));
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Bumped on every change (the web app's event streams watch it).
pub static CHANGED: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

fn bump() {
    CHANGED.send_modify(|v| *v += 1);
}

pub struct Guard(u64);

impl Guard {
    pub fn detail(&self, d: impl Into<String>) {
        if let Some(i) = REG.lock().running.iter_mut().find(|i| i.id == self.0) {
            i.detail = d.into();
        }
        bump();
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut r = REG.lock();
        if let Some(pos) = r.running.iter().position(|i| i.id == self.0) {
            let mut it = r.running.remove(pos);
            it.finished = Some(chrono::Utc::now().timestamp_millis());
            // Streams are noted while they run; finished ones would crowd out the rest.
            if it.kind != "stream" {
                r.recent.push_front(it);
                r.recent.truncate(6);
            }
        }
        drop(r);
        bump();
    }
}

pub fn begin(kind: &'static str, label: impl Into<String>, detail: impl Into<String>) -> Guard {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    REG.lock().running.push(Item { id, kind, label: label.into(), detail: detail.into(), started: chrono::Utc::now().timestamp_millis(), finished: None });
    bump();
    Guard(id)
}

/// (running, recently finished)
pub fn snapshot() -> (Vec<Item>, Vec<Item>) {
    let r = REG.lock();
    (r.running.clone(), r.recent.iter().cloned().collect())
}
