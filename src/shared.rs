//! Shared buffering for internet sources (radio, podcasts, BBC live).
//!
//! A group fetches each remote stream exactly once. A pipe worker turns it into
//! fixed-rate PCM (44.1 kHz, 16-bit, stereo) written into a ring buffer;
//! every member reads from the same buffer, starting at the same byte, so
//! the players hear identical audio. Because the rate is fixed, a byte offset
//! is an exact time, so a player joining later starts at the group's current
//! position and the sync engine keeps it locked like any local file.

use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{Notify, mpsc};

pub const RATE: u32 = 44_100;
pub const BYTES_PER_MS: f64 = (RATE * 4) as f64 / 1000.0;
/// How much audio the buffer keeps for late joiners and network hiccups.
const KEEP: u64 = (RATE as u64) * 4 * 60;
const CHUNK: usize = 16 * 1024;

struct Inner {
    chunks: VecDeque<(u64, Bytes)>,
    end: u64,
    done: bool,
}

pub struct Tee {
    inner: Mutex<Inner>,
    notify: Notify,
    space: Notify,
    delivered: AtomicU64,
    cancel: Arc<Notify>,
    readers: AtomicUsize,
    idle_since: Mutex<Option<Instant>>,
    /// HLS: the stream timestamp (EXT-X-PROGRAM-DATE-TIME, unix ms) of the
    /// first sample in the buffer; 0 = unknown.
    origin_ms: AtomicI64,
}

impl std::fmt::Debug for Tee {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tee").finish_non_exhaustive()
    }
}

impl Tee {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner { chunks: VecDeque::new(), end: 0, done: false }),
            notify: Notify::new(),
            space: Notify::new(),
            delivered: AtomicU64::new(0),
            cancel: Arc::new(Notify::new()),
            readers: AtomicUsize::new(0),
            idle_since: Mutex::new(None),
            origin_ms: AtomicI64::new(0),
        })
    }

    pub fn push(&self, audio: Bytes) {
        let mut inner = self.inner.lock();
        if inner.done || audio.is_empty() { return; }
        let start = inner.end;
        inner.end += audio.len() as u64;
        inner.chunks.push_back((start, audio));
        while inner.chunks.front().is_some_and(|chunk| inner.end - chunk.0 > KEEP) {
            inner.chunks.pop_front();
        }
        drop(inner);
        self.notify.notify_waiters();
    }

    pub fn finish(&self) {
        self.inner.lock().done = true;
        self.notify.notify_waiters();
    }
}

/// The stream timestamp at the start of a shared HLS stream, if known.
pub fn origin_ms(key: &str) -> Option<i64> {
    TEES.lock().get(key).map(|t| t.origin_ms.load(Ordering::Relaxed)).filter(|v| *v > 0)
}

/// Stream timestamp (unix ms) at the start of segment `seq` in an HLS media
/// playlist, from its EXT-X-PROGRAM-DATE-TIME and segment durations.
pub fn segment_time_ms(playlist: &str, seq: u64) -> Option<i64> {
    let mut pdt: Option<i64> = None;
    let mut cur_seq = 0u64;
    let mut t = 0f64;
    for line in playlist.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            cur_seq = v.trim().parse().ok()?;
        } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            if pdt.is_none() {
                pdt = chrono::DateTime::parse_from_rfc3339(v.trim()).ok().map(|d| d.timestamp_millis());
            }
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            if cur_seq == seq {
                let ms = pdt?.checked_add((t * 1000.0) as i64)?;
                // Discard dates outside the calendar range before playback adds elapsed time.
                chrono::DateTime::from_timestamp_millis(ms)?;
                return Some(ms);
            }
            let duration = v.split(',').next()?.trim().parse::<f64>().ok()?;
            if !duration.is_finite() || duration < 0.0 {
                return None;
            }
            t += duration;
            cur_seq = cur_seq.checked_add(1)?;
        }
    }
    None
}

type Feed = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>;

/// An internet source on its way in: the parent fetches it (`feed`), and
/// Trill's sandboxed audio worker turns it into what the players need
/// (`out`), seeing only a pipe. MP3 and FLAC for a player that decodes them
/// itself need no worker at all.
struct Source {
    out: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    feed: Feed,
    child: Option<tokio::process::Child>,
}

impl Source {
    fn start(url: &str, from_ms: u32, carry: Option<crate::stream::Carry>, origin: impl Fn(i64) + Send + Sync + 'static) -> std::io::Result<Source> {
        use crate::audio::job::{Input, Job, Output};
        use crate::stream::Carry;
        let manifest = crate::adaptive::is_manifest(url);
        let url = url.to_string();
        let output = match carry {
            None => Output::Pcm { rate: RATE, bits: 16, channels: 2 },
            Some(Carry::Mp3) => Output::Mp3,
            Some(Carry::Flac) if from_ms == 0 && !manifest => {
                // As it comes: nothing to decode.
                let (mut tx, rx) = tokio::io::duplex(64 * 1024);
                let feed = Box::pin(async move { crate::adaptive::feed(&url, &mut tx, &origin).await });
                return Ok(Source { out: Box::new(rx), feed, child: None });
            }
            Some(Carry::Flac) => Output::Pcm { rate: RATE, bits: 16, channels: 2 },
            // A conversion stays within what the player's connection carries.
            Some(Carry::Aac { max_rate, he, max_kbps }) => Output::AacKeep {
                rate: RATE, bitrate: if max_kbps == 0 { 160_000 } else { (max_kbps * 1000).clamp(48_000, 160_000) }, max_rate, he,
            },
        };
        let job = Job { input: if manifest { Input::Segments } else { Input::Pipe }, output, seek_ms: from_ms, sound: None, strict: false };
        let mut child = crate::audio::job::spawn(&job, None)?;
        if let Some(err) = child.stderr.take() {
            tokio::spawn(watch_aac(url.clone(), err));
        }
        let out = child.stdout.take().ok_or_else(|| std::io::Error::other("no worker output"))?;
        let mut input = child.stdin.take().ok_or_else(|| std::io::Error::other("no worker input"))?;
        let feed = Box::pin(async move {
            let want = carry.map(|c| c.want()).unwrap_or_default();
            let result = crate::adaptive::feed_wanting(&url, &mut input, &origin, want).await;
            drop(input);
            result
        });
        Ok(Source { out: Box::new(out), feed, child: Some(child) })
    }
}

/// Whether the worker last kept each source's AAC as it came, by URL, for
/// telling people how the audio reaches the player.
static AAC_KEPT: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn aac_kept(url: &str) -> Option<bool> {
    AAC_KEPT.lock().get(url).copied()
}

/// Read what the worker says on standard error: its choice, or a problem.
async fn watch_aac(url: String, err: tokio::process::ChildStderr) {
    use crate::audio::job::{ENCODED, KEPT};
    use tokio::io::AsyncBufReadExt;
    let mut lines = tokio::io::BufReader::new(err).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let kept = match line.as_str() {
            KEPT => true,
            ENCODED => false,
            _ => {
                tracing::warn!("audio worker: {line}");
                continue;
            }
        };
        tracing::info!("{}: {}", if kept { "AAC as it comes" } else { "AAC encoded" }, reqwest::Url::parse(&url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default());
        let mut map = AAC_KEPT.lock();
        if map.len() > 200 {
            map.clear();
        }
        map.insert(url.clone(), kept);
    }
}

/// A recorded internet source (a podcast episode) for one player that
/// decodes it itself, compressed, from `from_ms`.
pub fn passthrough(url: &str, from_ms: u32, carry: crate::stream::Carry) -> mpsc::Receiver<Result<Bytes, std::io::Error>> {
    let (tx, rx) = mpsc::channel(4);
    let source = Source::start(url, from_ms, Some(carry), |_| {});
    tokio::spawn(async move {
        let Source { mut out, feed, child } = match source {
            Ok(source) => source,
            Err(e) => {
                let _ = tx.send(Err(e)).await;
                return;
            }
        };
        tokio::pin!(feed);
        let mut feeding = true;
        loop {
            let mut buf = bytes::BytesMut::with_capacity(CHUNK);
            let n = tokio::select! {
                result = &mut feed, if feeding => {
                    feeding = false;
                    if let Err(e) = result {
                        tracing::warn!("episode: {e}");
                    }
                    continue;
                }
                read = out.read_buf(&mut buf) => read,
                _ = tx.closed() => break,
            };
            match n {
                Ok(0) => break,
                Ok(_) => if tx.send(Ok(buf.freeze())).await.is_err() { break },
                Err(e) => { let _ = tx.send(Err(e)).await; break }
            }
        }
        if let Some(mut child) = child {
            let _ = child.kill().await;
        }
    });
    rx
}

static TEES: LazyLock<Mutex<HashMap<String, Arc<Tee>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Byte offset for a position in ms (frame-aligned).
pub fn offset_for_ms(ms: u32) -> u64 {
    ((ms as f64 * BYTES_PER_MS) as u64) & !3
}

fn reap() {
    let mut tees = TEES.lock();
    tees.retain(|_, t| {
        t.readers.load(Ordering::SeqCst) > 0 || t.idle_since.lock().map(|i| i.elapsed() < Duration::from_secs(20)).unwrap_or(true)
    });
}

/// Get the shared stream `key` (created on first use), reading from `url`.
fn get_or_start(key: &str, url: &str, from_ms: u32, on_demand: bool, carry: Option<crate::stream::Carry>) -> Arc<Tee> {
    reap();
    if let Some(t) = TEES.lock().get(key) {
        return t.clone();
    }
    let tee = {
        let mut tees = TEES.lock();
        if let Some(existing) = tees.get(key) { return existing.clone(); }
        let tee = Tee::new();
        tees.insert(key.to_string(), tee.clone());
        tee
    };
    let weak = Arc::downgrade(&tee);
    let cancel = tee.cancel.clone();
    let url = url.to_string();
    let key = key.to_string();
    tokio::spawn(async move {
        // A file or static playlist can arrive much faster than playback.
        // Live radio arrives in real time, and stalling it would drop the
        // connection.
        let pace = on_demand;
        let origin = weak.clone();
        let source = match Source::start(&url, from_ms, carry, move |ms| {
            if let Some(t) = origin.upgrade() {
                t.origin_ms.store(ms, Ordering::Relaxed);
            }
        }) {
            Ok(source) => source,
            Err(e) => {
                tracing::warn!("shared stream {key}: decoder failed to start: {e}");
                if let Some(t) = weak.upgrade() { t.finish(); }
                return;
            }
        };
        tracing::info!("shared stream {key}: fetching media");
        let Source { mut out, feed, child } = source;
        let mut feeding = true;
        let feed = async {
            if let Err(e) = feed.await {
                tracing::warn!("shared stream {key}: {e}");
            }
        };
        tokio::pin!(feed);
        loop {
            // A whole episode can decode in seconds. Leave half the ring
            // available behind the readers instead of overwriting unread audio.
            if pace && let Some(t) = weak.upgrade()
                && t.inner.lock().end >= t.delivered.load(Ordering::Relaxed) + KEEP / 2
            {
                if t.idle_since.lock().is_some_and(|i| i.elapsed() >= Duration::from_secs(20)) {
                    break;
                }
                tokio::select! {
                    _ = cancel.notified() => break,
                    _ = t.space.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(20)) => {}
                }
                continue;
            }
            let mut buf = bytes::BytesMut::with_capacity(CHUNK);
            let n = tokio::select! {
                _ = cancel.notified() => break,
                _ = &mut feed, if feeding => { feeding = false; continue; }
                read = out.read_buf(&mut buf) => read.unwrap_or(0),
            };
            let Some(t) = weak.upgrade() else { break };
            if n == 0 {
                break;
            }
            t.push(buf.freeze());
            // Stop fetching once nobody has listened for a while.
            if t.readers.load(Ordering::SeqCst) == 0 && t.idle_since.lock().map(|i| i.elapsed() > Duration::from_secs(20)).unwrap_or(false) {
                break;
            }
        }
        if let Some(t) = weak.upgrade() { t.finish(); }
        if let Some(mut child) = child {
            let _ = child.kill().await;
        }
        tracing::info!("shared stream {key}: closed");
        reap();
    });
    tee
}

/// Start fetching `key` ready for [`open`], decoded; how much there is, in ms.
pub fn warm(key: &str, url: &str, on_demand: bool) -> u32 {
    let tee = get_or_start(key, url, 0, on_demand, None);
    // Nobody reads it yet: like one left behind, it stops if nobody does.
    if tee.readers.load(Ordering::SeqCst) == 0 { *tee.idle_since.lock() = Some(Instant::now()); }
    let end = tee.inner.lock().end;
    (end as f64 / BYTES_PER_MS) as u32
}

/// End a shared stream whose provider has been disabled.
pub fn close(key: &str) {
    if let Some(tee) = TEES.lock().remove(key) {
        tee.finish();
        tee.cancel.notify_one();
    }
}

struct ReaderGuard(Arc<Tee>);
impl Drop for ReaderGuard {
    fn drop(&mut self) {
        if self.0.readers.fetch_sub(1, Ordering::SeqCst) == 1 {
            *self.0.idle_since.lock() = Some(Instant::now());
            self.0.space.notify_one();
        }
    }
}

/// Open a reader on shared stream `key` from byte `start`.
pub fn open(key: &str, url: &str, start: u64, from_ms: u32, on_demand: bool, carry: Option<crate::stream::Carry>) -> mpsc::Receiver<Result<Bytes, std::io::Error>> {
    let tee = get_or_start(key, url, from_ms, on_demand, carry);
    read(tee, start)
}

pub fn read(tee: Arc<Tee>, start: u64) -> mpsc::Receiver<Result<Bytes, std::io::Error>> {
    tee.readers.fetch_add(1, Ordering::SeqCst);
    *tee.idle_since.lock() = None;
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        let guard = ReaderGuard(tee);
        let tee = &guard.0;
        let mut pos = start & !3;
        loop {
            let notified = tee.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let next: Option<Bytes> = {
                let i = tee.inner.lock();
                if let Some(first) = i.chunks.front() {
                    if pos < first.0 {
                        // Fell behind what's kept: jump forward (sync correction re-aligns).
                        pos = first.0;
                    }
                }
                let found = i.chunks.iter().find(|(s, b)| pos < s + b.len() as u64).map(|(s, b)| b.slice((pos - s) as usize..));
                match found {
                    Some(b) => Some(b),
                    None if i.done => break,
                    None => None,
                }
            };
            match next {
                Some(b) => {
                    pos += b.len() as u64;
                    if tx.send(Ok(b)).await.is_err() {
                        break;
                    }
                    if tee.delivered.fetch_max(pos, Ordering::Relaxed) < pos {
                        tee.space.notify_one();
                    }
                }
                None => {
                    if tokio::time::timeout(Duration::from_secs(30), notified).await.is_err() {
                        break; // source stalled
                    }
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets() {
        assert_eq!(offset_for_ms(1000), 176_400);
        assert_eq!(offset_for_ms(1) % 4, 0);
    }
}

#[cfg(test)]
mod hls_tests {
    use super::*;
    #[test]
    fn rejects_wrapped_segment_numbers() {
        let playlist = format!("#EXT-X-MEDIA-SEQUENCE:{}\n#EXT-X-PROGRAM-DATE-TIME:2026-01-01T00:00:00Z\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts", u64::MAX);
        assert!(segment_time_ms(&playlist, u64::MAX).is_some());
        assert_eq!(segment_time_ms(&playlist, 0), None);
    }

    #[test]
    fn rejects_invalid_segment_times() {
        for duration in ["1e300", "1e16", "1e15", "9223372036854775", "NaN", "-1", "inf"] {
            let playlist = format!("#EXT-X-PROGRAM-DATE-TIME:2026-01-01T00:00:00Z\n#EXTINF:{duration},\na.ts\n#EXTINF:1,\nb.ts");
            assert_eq!(segment_time_ms(&playlist, 1), None, "{duration}");
        }
    }

    #[test]
    fn dates_segments() {
        let p = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:100\n#EXT-X-PROGRAM-DATE-TIME:2026-12-01T13:55:05.600000Z\n#EXTINF:6.4, no desc\na-100.ts\n#EXTINF:6.4, no desc\na-101.ts\n#EXTINF:6.4, no desc\na-102.ts\n";
        let base = chrono::DateTime::parse_from_rfc3339("2026-12-01T13:55:05.600Z").unwrap().timestamp_millis();
        assert_eq!(segment_time_ms(p, 100), Some(base));
        assert_eq!(segment_time_ms(p, 102), Some(base + 12_800));
        assert_eq!(segment_time_ms(p, 99), None);
    }
}
