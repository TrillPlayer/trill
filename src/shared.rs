//! Shared buffering for internet sources (radio, podcasts, BBC live).
//!
//! A group fetches each remote stream exactly once. ffmpeg turns it into
//! fixed-rate PCM (44.1 kHz, 16-bit, stereo) written into a ring buffer;
//! every member reads from the same buffer, starting at the same byte, so
//! the players hear identical audio. Because the rate is fixed, a byte offset
//! is an exact time, so a player joining later starts at the group's current
//! position and the sync engine keeps it locked like any local file.

use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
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
    readers: AtomicUsize,
    idle_since: Mutex<Option<Instant>>,
    /// HLS: the stream timestamp (EXT-X-PROGRAM-DATE-TIME, unix ms) of the
    /// first sample in the buffer; 0 = unknown.
    origin_ms: AtomicI64,
}

/// The stream timestamp at the start of a shared HLS stream, if known.
pub fn origin_ms(key: &str) -> Option<i64> {
    TEES.lock().get(key).map(|t| t.origin_ms.load(Ordering::Relaxed)).filter(|v| *v > 0)
}

/// Stream timestamp (unix ms) at the start of segment `seq` in an HLS media
/// playlist, from its EXT-X-PROGRAM-DATE-TIME and segment durations.
pub fn segment_time_ms(playlist: &str, seq: u64) -> Option<i64> {
    let mut first: Option<u64> = None;
    let mut pdt: Option<i64> = None;
    let mut cur_seq = 0u64;
    let mut t = 0f64;
    for line in playlist.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            first = v.trim().parse().ok();
            cur_seq = first?;
        } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            if pdt.is_none() {
                pdt = chrono::DateTime::parse_from_rfc3339(v.trim()).ok().map(|d| d.timestamp_millis());
            }
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            if cur_seq == seq {
                return pdt.map(|p| p + (t * 1000.0) as i64);
            }
            t += v.split(',').next()?.trim().parse::<f64>().ok()?;
            cur_seq += 1;
        }
    }
    let _ = first;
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
fn get_or_start(key: &str, url: &str, from_ms: u32, ffmpeg: PathBuf) -> Arc<Tee> {
    reap();
    if let Some(t) = TEES.lock().get(key) {
        return t.clone();
    }
    let tee = Arc::new(Tee {
        inner: Mutex::new(Inner { chunks: VecDeque::new(), end: 0, done: false }),
        notify: Notify::new(),
        readers: AtomicUsize::new(0),
        idle_since: Mutex::new(None),
        origin_ms: AtomicI64::new(0),
    });
    TEES.lock().insert(key.to_string(), tee.clone());
    let weak = Arc::downgrade(&tee);
    let url = url.to_string();
    let key = key.to_string();
    tokio::spawn(async move {
        let mut cmd = tokio::process::Command::new(ffmpeg);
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
        cmd.arg("-i")
            .arg(&url)
            .args(["-vn", "-ac", "2", "-ar", &RATE.to_string(), "-f", "s16le", "-acodec", "pcm_s16le", "-"])
            .stdout(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("shared stream {key}: ffmpeg failed to start: {e}");
                if let Some(t) = weak.upgrade() {
                    t.inner.lock().done = true;
                    t.notify.notify_waiters();
                }
                return;
            }
        };
        tracing::info!("shared stream {key}: fetching {url}");
        if let Some(err) = child.stderr.take() {
            let (weak, url) = (weak.clone(), url.clone());
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(err).lines();
                let mut dated = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    if dated {
                        continue; // keep draining so ffmpeg never blocks
                    }
                    let Some(seq) = opened_segment(&line) else { continue };
                    dated = true;
                    let text = match reqwest::get(&url).await {
                        Ok(r) => r.text().await.unwrap_or_default(),
                        Err(_) => continue,
                    };
                    if let (Some(t), Some(ms)) = (weak.upgrade(), segment_time_ms(&text, seq)) {
                        t.origin_ms.store(ms, Ordering::Relaxed);
                        tracing::debug!("shared stream: starts at segment {seq}, stamped {ms}");
                    }
                }
            });
        }
        let mut out = child.stdout.take().unwrap();
        loop {
            let mut buf = bytes::BytesMut::with_capacity(CHUNK);
            let n = match out.read_buf(&mut buf).await {
                Ok(0) | Err(_) => 0,
                Ok(n) => n,
            };
            let Some(t) = weak.upgrade() else { break };
            {
                let mut i = t.inner.lock();
                if n == 0 {
                    i.done = true;
                } else {
                    let start = i.end;
                    i.end += n as u64;
                    i.chunks.push_back((start, buf.freeze()));
                    while i.chunks.front().map(|c| i.end - c.0 > KEEP).unwrap_or(false) {
                        i.chunks.pop_front();
                    }
                }
            }
            t.notify.notify_waiters();
            if n == 0 {
                break;
            }
            // Stop fetching once nobody has listened for a while.
            if t.readers.load(Ordering::SeqCst) == 0 && t.idle_since.lock().map(|i| i.elapsed() > Duration::from_secs(20)).unwrap_or(false) {
                break;
            }
        }
        let _ = child.kill().await;
        tracing::info!("shared stream {key}: closed");
        reap();
    });
    tee
}

struct ReaderGuard(Arc<Tee>);
impl Drop for ReaderGuard {
    fn drop(&mut self) {
        if self.0.readers.fetch_sub(1, Ordering::SeqCst) == 1 {
            *self.0.idle_since.lock() = Some(Instant::now());
        }
    }
}

/// Open a reader on shared stream `key` from byte `start`.
pub fn open(key: &str, url: &str, start: u64, from_ms: u32, ffmpeg: PathBuf) -> mpsc::Receiver<Result<Bytes, std::io::Error>> {
    let tee = get_or_start(key, url, from_ms, ffmpeg);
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
    fn dates_segments() {
        let p = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:100\n#EXT-X-PROGRAM-DATE-TIME:2026-12-01T13:55:05.600000Z\n#EXTINF:6.4, no desc\na-100.ts\n#EXTINF:6.4, no desc\na-101.ts\n#EXTINF:6.4, no desc\na-102.ts\n";
        let base = chrono::DateTime::parse_from_rfc3339("2026-12-01T13:55:05.600Z").unwrap().timestamp_millis();
        assert_eq!(segment_time_ms(p, 100), Some(base));
        assert_eq!(segment_time_ms(p, 102), Some(base + 12_800));
        assert_eq!(segment_time_ms(p, 99), None);
        assert_eq!(opened_segment("[hls @ 0x5] Opening 'http://x/bbc_radio_two-audio=96000-280645832.ts' for reading"), Some(280645832));
    }
}
