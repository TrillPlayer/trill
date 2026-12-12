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
use std::path::PathBuf;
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

/// "...-280645832.ts' for reading" -> 280645832
fn opened_segment(line: &str) -> Option<u64> {
    let i = line.find(".ts' for reading")?;
    let head = &line[..i];
    let digits: String = head.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    digits.parse().ok()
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
fn get_or_start(key: &str, url: &str, from_ms: u32, on_demand: bool, carry: Option<crate::stream::Carry>, ffmpeg: Option<PathBuf>) -> Arc<Tee> {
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
        // A native file or static playlist can arrive much faster than playback.
        let pace = on_demand || ffmpeg.is_none();
        let mut cmd = if let Some(ffmpeg) = ffmpeg {
            let Ok(mut cmd) = crate::media_worker::internet(&ffmpeg, &url) else {
                if let Some(t) = weak.upgrade() { t.finish(); }
                return;
            };
            // HLS: verbose logging says which segment playback starts from, which
            // dates the audio exactly (see `origin_ms`).
            let hls = url.contains(".m3u8");
            cmd.args(["-hide_banner", "-loglevel", if hls { "verbose" } else { "error" }, "-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "10"]);
            if hls {
                cmd.stderr(std::process::Stdio::piped());
            }
            if from_ms > 0 {
                // Seek in the remote file (HTTP range requests), not by decoding up to it.
                cmd.args(["-ss", &format!("{:.3}", from_ms as f64 / 1000.0)]);
            }
            cmd.args(crate::stream::INTERNET_PROTOCOLS).arg("-i").arg(&url);
            match carry {
                Some(carry) => cmd.args(["-map", "0:a:0", "-vn"]).args(carry.ffmpeg_args()),
                None => cmd.args(["-vn", "-ac", "2", "-ar", &RATE.to_string(), "-f", "s16le", "-acodec", "pcm_s16le", "-"]),
            };
            cmd.stdout(std::process::Stdio::piped())
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            cmd
        } else {
            let Ok(mut cmd) = std::env::current_exe().and_then(|exe| crate::media_worker::pipe(&exe)) else {
                if let Some(t) = weak.upgrade() { t.finish(); }
                return;
            };
            cmd.arg(if crate::adaptive::is_manifest(&url) { "--decode-segments" } else { "--decode-pipe" }).stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped()).kill_on_drop(true);
            cmd
        };
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("shared stream {key}: decoder failed to start: {e}");
                if let Some(t) = weak.upgrade() { t.finish(); }
                return;
            }
        };
        tracing::info!("shared stream {key}: fetching media");
        if let Some(err) = child.stderr.take() {
            let (weak, url) = (weak.clone(), url.clone());
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(err).take(65536).lines();
                let mut dated = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    if lines.get_mut().limit() == 0 || dated {
                        // Discard any further diagnostics in fixed-size chunks.
                        let mut err = lines.into_inner().into_inner();
                        let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
                        break;
                    }
                    lines.get_mut().set_limit(65536);
                    let Some(seq) = opened_segment(&line) else { continue };
                    dated = true;
                    let Ok(addr) = crate::outbound::url(&url) else { continue };
                    let Ok(client) = crate::outbound::client().timeout(std::time::Duration::from_secs(10)).build() else { continue };
                    let Ok(r) = client.get(addr).send().await else { continue };
                    let Ok(bytes) = crate::outbound::bounded(r, 2 << 20).await else { continue };
                    let text = String::from_utf8_lossy(&bytes);
                    if let (Some(t), Some(ms)) = (weak.upgrade(), segment_time_ms(&text, seq)) {
                        t.origin_ms.store(ms, Ordering::Relaxed);
                        tracing::debug!("shared stream: starts at segment {seq}, stamped {ms}");
                    }
                }
            });
        }
        let mut out = child.stdout.take().unwrap();
        let input = child.stdin.take();
        let mut feeding = input.is_some();
        let feed = async {
            if let Some(mut input) = input
                && let Err(e) = crate::adaptive::feed(&url, &mut input).await {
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
        let _ = child.kill().await;
        tracing::info!("shared stream {key}: closed");
        reap();
    });
    tee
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
pub fn open(key: &str, url: &str, start: u64, from_ms: u32, on_demand: bool, carry: Option<crate::stream::Carry>, ffmpeg: Option<PathBuf>) -> mpsc::Receiver<Result<Bytes, std::io::Error>> {
    let tee = get_or_start(key, url, from_ms, on_demand, carry, ffmpeg);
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
        assert_eq!(opened_segment("[hls @ 0x5] Opening 'http://x/bbc_radio_two-audio=96000-280645832.ts' for reading"), Some(280645832));
    }
}
