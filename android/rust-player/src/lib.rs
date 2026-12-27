//! JNI-facing lifecycle and the Android audio output for the Rust player.

use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use trill_slimproto_player::{Config, Format, Output, Route};

static STOP: AtomicBool = AtomicBool::new(false);
static DEVICE_ID: AtomicI32 = AtomicI32::new(0);
static ROUTE: Mutex<Option<Route>> = Mutex::new(None);
/// Set by the TV: the server's volume control is shown, and the app passes
/// it on to the TV's own volume (and so to an AVR) instead of scaling samples.
static HOST_VOLUME: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_host_volume(on: bool) {
    HOST_VOLUME.store(on, Ordering::Relaxed);
}

/// A copy of what was last written to AAudio, as interleaved stereo, for the
/// TV's visualiser. Filled only while a visualiser is reading it.
static TAP_ON: AtomicBool = AtomicBool::new(false);
static TAP: Mutex<std::collections::VecDeque<f32>> = Mutex::new(std::collections::VecDeque::new());
const TAP_FRAMES: usize = 4096;

#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_tap(on: bool) {
    TAP_ON.store(on, Ordering::Relaxed);
    if let Ok(mut tap) = TAP.lock() {
        tap.clear();
    }
}

/// Move up to `max_frames` stereo frames of recent output into `out`; returns
/// how many frames were copied.
///
/// # Safety
/// `out` must point to room for `max_frames * 2` floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn trill_rust_tap_read(out: *mut f32, max_frames: c_int) -> c_int {
    if out.is_null() || max_frames <= 0 {
        return 0;
    }
    let Ok(mut tap) = TAP.lock() else { return 0 };
    let frames = (tap.len() / 2).min(max_frames as usize);
    let out = unsafe { std::slice::from_raw_parts_mut(out, frames * 2) };
    for (slot, sample) in out.iter_mut().zip(tap.drain(..frames * 2)) {
        *slot = sample;
    }
    frames as c_int
}

/// Keep a stereo copy of written samples. Never blocks the audio thread: if
/// the visualiser holds the lock, this batch is skipped.
fn tap(samples: &[f32], channels: usize) {
    if channels == 0 || !TAP_ON.load(Ordering::Relaxed) {
        return;
    }
    let Ok(mut tap) = TAP.try_lock() else { return };
    for frame in samples.chunks_exact(channels) {
        let left = frame[0];
        tap.push_back(left);
        tap.push_back(if channels > 1 { frame[1] } else { left });
    }
    let excess = tap.len().saturating_sub(TAP_FRAMES * 2);
    tap.drain(..excess);
}

/// The downloads the player may play instead of streaming: one per line,
/// as `revision<TAB>mime<TAB>path`.
///
/// # Safety
/// `list` must point to a live, NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn trill_rust_local_files(list: *const c_char) {
    if list.is_null() {
        return;
    }
    let Ok(list) = unsafe { CStr::from_ptr(list) }.to_str() else { return };
    trill_slimproto_player::set_local_files(list.lines().filter_map(|line| {
        let mut fields = line.splitn(3, '\t');
        let (revision, mime, path) = (fields.next()?, fields.next()?, fields.next()?);
        Some(trill_slimproto_player::LocalFile {
            revision: revision.into(),
            mime: (!mime.is_empty()).then(|| mime.into()),
            path: path.into(),
        })
    }));
}

/// Counts what the player has heard from Trill or started to play, so that the
/// app can ask Trill for its state then instead of asking all the time.
static CHANGES: Mutex<c_int> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();

fn changed() {
    if let Ok(mut changes) = CHANGES.lock() {
        *changes = changes.wrapping_add(1);
        CHANGED.notify_all();
    }
}

/// Sleep until the count differs from `seen`, or the player stops. Returns
/// the count.
#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_wait_change(seen: c_int) -> c_int {
    let Ok(changes) = CHANGES.lock() else { return seen };
    CHANGED.wait_while(changes, |changes| *changes == seen).map_or(seen, |changes| *changes)
}

/// Set while a player runs. A stopped one can take a moment to notice.
static RUNNING: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_prepare() {
    // Clearing STOP before the last player has seen it would leave two running.
    let deadline = Instant::now() + Duration::from_secs(1);
    while STOP.load(Ordering::Relaxed) && RUNNING.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    *ROUTE.lock().expect("Android player route") = None;
    STOP.store(false, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_stop() {
    STOP.store(true, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_device_id() -> c_int {
    DEVICE_ID.load(Ordering::Relaxed)
}

/// # Safety
/// A non-null host must point to a live, NUL-terminated IP address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn trill_rust_route(host: *const c_char) {
    let address = if host.is_null() { None } else {
        unsafe { CStr::from_ptr(host) }.to_str().ok()
            .and_then(|ip| ip.parse::<IpAddr>().ok())
            .map(|ip| SocketAddr::new(ip, 3483))
    };
    let mut route = ROUTE.lock().expect("Android player route");
    if let Some(route) = route.as_ref() {
        route.update(address);
    } else if let Some(address) = address {
        *route = Some(Route::new(address));
    }
}

/// The strings come from JNI and remain valid until this blocking call returns.
///
/// # Safety
/// All pointers must reference live, NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn trill_rust_play(
    host: *const c_char,
    mac: *const c_char,
    name: *const c_char,
) -> c_int {
    RUNNING.store(true, Ordering::Release);
    let outcome = std::panic::catch_unwind(|| -> io::Result<()> {
        if host.is_null() || mac.is_null() || name.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing SlimProto address",
            ));
        }
        let host = unsafe { CStr::from_ptr(host) }
            .to_str()
            .map_err(io::Error::other)?;
        let mac = unsafe { CStr::from_ptr(mac) }
            .to_str()
            .map_err(io::Error::other)?;
        let name = unsafe { CStr::from_ptr(name) }
            .to_str()
            .map_err(io::Error::other)?;
        let ip = host.parse::<IpAddr>().map_err(io::Error::other)?;
        let octets = mac
            .split(':')
            .map(|part| u8::from_str_radix(part, 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let address: [u8; 6] = octets
            .try_into()
            .map_err(|_| io::Error::other("invalid player MAC"))?;
        let config = Config {
            server: SocketAddr::new(ip, 3483),
            address,
            name: name.into(),
            local_volume: !HOST_VOLUME.load(Ordering::Relaxed),
            host_volume: HOST_VOLUME.load(Ordering::Relaxed),
        };
        let route = ROUTE.lock().expect("Android player route").get_or_insert_with(|| Route::new(config.server)).clone();
        trill_slimproto_player::play_on_route(&config, &mut Device::default(), &STOP, &route)
    });
    RUNNING.store(false, Ordering::Release);
    changed();
    match outcome {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            eprintln!("Trill Rust player: {error}");
            1
        }
        Err(_) => 2,
    }
}

const PCM_FLOAT: c_int = 2;
const LOW_LATENCY: c_int = 12;
const MONOTONIC: c_int = 1;

#[repr(C)]
struct TimeSpec {
    seconds: c_long,
    nanoseconds: c_long,
}

#[cfg_attr(target_os = "android", link(name = "aaudio"))]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut *mut c_void) -> c_int;
    fn AAudioStreamBuilder_setSampleRate(builder: *mut c_void, rate: c_int);
    fn AAudioStreamBuilder_setChannelCount(builder: *mut c_void, channels: c_int);
    fn AAudioStreamBuilder_setFormat(builder: *mut c_void, format: c_int);
    fn AAudioStreamBuilder_setPerformanceMode(builder: *mut c_void, mode: c_int);
    fn AAudioStreamBuilder_setBufferCapacityInFrames(builder: *mut c_void, frames: c_int);
    fn AAudioStreamBuilder_openStream(builder: *mut c_void, stream: *mut *mut c_void) -> c_int;
    fn AAudioStreamBuilder_delete(builder: *mut c_void) -> c_int;
    fn AAudioStream_requestStart(stream: *mut c_void) -> c_int;
    fn AAudioStream_requestPause(stream: *mut c_void) -> c_int;
    fn AAudioStream_requestStop(stream: *mut c_void) -> c_int;
    fn AAudioStream_close(stream: *mut c_void) -> c_int;
    fn AAudioStream_getSampleRate(stream: *mut c_void) -> c_int;
    fn AAudioStream_getDeviceId(stream: *mut c_void) -> c_int;
    fn AAudioStream_getChannelCount(stream: *mut c_void) -> c_int;
    fn AAudioStream_getFormat(stream: *mut c_void) -> c_int;
    fn AAudioStream_getFramesWritten(stream: *mut c_void) -> i64;
    fn AAudioStream_getBufferSizeInFrames(stream: *mut c_void) -> c_int;
    fn AAudioStream_setBufferSizeInFrames(stream: *mut c_void, frames: c_int) -> c_int;
    fn AAudioStream_getFramesRead(stream: *mut c_void) -> i64;
    fn AAudioStream_getState(stream: *mut c_void) -> c_int;
    fn AAudioStream_waitForStateChange(
        stream: *mut c_void,
        input: c_int,
        next: *mut c_int,
        timeout_ns: i64,
    ) -> c_int;
    fn AAudioStream_getXRunCount(stream: *mut c_void) -> c_int;
    fn AAudioStream_getBufferCapacityInFrames(stream: *mut c_void) -> c_int;
    fn AAudioStream_getTimestamp(
        stream: *mut c_void,
        clock: c_int,
        frame: *mut i64,
        nanos: *mut i64,
    ) -> c_int;
    fn AAudioStream_write(
        stream: *mut c_void,
        data: *const c_void,
        frames: c_int,
        timeout_ns: i64,
    ) -> c_int;
    fn AAudio_convertResultToText(result: c_int) -> *const c_char;
    fn clock_gettime(clock: c_int, time: *mut TimeSpec) -> c_int;
}

#[derive(Default)]
struct Device {
    handle: Option<NonNull<c_void>>,
    rate: i64,
    channels: usize,
    buffer_frames: i64,
    capacity_frames: i64,
    xruns: c_int,
    progress: Progress,
    retry_after: Option<Instant>,
    failed_since: Option<Instant>,
    /// The stream is held by [`Output::pause`], with its queued audio.
    paused: bool,
    samples: Vec<f32>,
}

const STATE_UNKNOWN: c_int = 1;
const STATE_STARTING: c_int = 3;
const STATE_STARTED: c_int = 4;
const ERROR_DISCONNECTED: c_int = -899;
const ERROR_INVALID_STATE: c_int = -895;
const STALL: Duration = Duration::from_millis(1500);
const RETRY: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Progress {
    pending: Option<(i64, Instant)>,
    blocked: Option<Instant>,
}

impl Progress {
    // A full output prevents further writes. A route can also leave a stream
    // apparently writable but accepting zero frames. Watch both independently.
    fn stalled(&mut self, now: Instant, read: i64, written: i64) -> bool {
        if read >= written {
            self.pending = None;
        } else if let Some((previous, since)) = self.pending && previous == read {
            return now.duration_since(since) >= STALL;
        } else {
            self.pending = Some((read, now));
        }
        false
    }

    fn write_blocked(&mut self, now: Instant, accepted: usize) -> bool {
        if accepted > 0 {
            self.blocked = None;
            return false;
        }
        now.duration_since(*self.blocked.get_or_insert(now)) >= STALL
    }
}

impl Device {
    /// Only the output thread touches the stream. Reopen on the next active
    /// write tick, leaving the SlimProto session, decoder and track intact.
    fn retire(&mut self) {
        DEVICE_ID.store(0, Ordering::Relaxed);
        self.progress = Progress::default();
        self.paused = false;
        if let Some(stream) = self.handle.take() {
            // A disconnected device can refuse the stop. Always close it.
            unsafe {
                AAudioStream_requestStop(stream.as_ptr());
                AAudioStream_close(stream.as_ptr());
            }
        }
    }

    /// Each time the device ran dry, give it a little more audio in hand
    /// (up to the stream's capacity): a phone in a pocket gets less CPU.
    fn grow_on_underrun(&mut self, stream: *mut c_void) {
        let xruns = unsafe { AAudioStream_getXRunCount(stream) };
        if xruns <= self.xruns {
            return;
        }
        self.xruns = xruns;
        let wanted = (self.buffer_frames + self.rate / 50).min(self.capacity_frames);
        if wanted > self.buffer_frames
            && let Ok(size) = result(unsafe { AAudioStream_setBufferSizeInFrames(stream, wanted as c_int) })
        {
            self.buffer_frames = i64::from(size);
        }
    }

    fn open(&mut self, format: Format) -> io::Result<()> {
        let mut builder = ptr::null_mut();
        let mut handle = ptr::null_mut();
        // AAudio owns the builder and stream handles. Only this player thread
        // accesses either handle, including during open and close.
        unsafe {
            result(AAudio_createStreamBuilder(&mut builder))?;
            AAudioStreamBuilder_setSampleRate(builder, format.rate as c_int);
            AAudioStreamBuilder_setChannelCount(builder, c_int::from(format.channels));
            AAudioStreamBuilder_setFormat(builder, PCM_FLOAT);
            AAudioStreamBuilder_setPerformanceMode(builder, LOW_LATENCY);
            AAudioStreamBuilder_setBufferCapacityInFrames(builder, (format.rate / 4) as c_int);
            let opened = AAudioStreamBuilder_openStream(builder, &mut handle);
            AAudioStreamBuilder_delete(builder);
            result(opened)?;
            self.handle = NonNull::new(handle);
            if self.handle.is_none() {
                return Err(io::Error::other("AAudio returned no stream"));
            }
            if AAudioStream_getSampleRate(handle) != format.rate as c_int
                || AAudioStream_getChannelCount(handle) != c_int::from(format.channels)
                || AAudioStream_getFormat(handle) != PCM_FLOAT
            {
                return Err(io::Error::other(
                    "AAudio cannot open the negotiated PCM format",
                ));
            }
            self.rate = i64::from(format.rate);
            self.channels = usize::from(format.channels);
            self.xruns = 0;
            self.capacity_frames = i64::from(AAudioStream_getBufferCapacityInFrames(handle).max(0));
            // A tenth of a second in hand absorbs the control thread's
            // scheduling delays; more is added if the device still runs dry.
            AAudioStream_setBufferSizeInFrames(handle, (format.rate / 10) as c_int);
            self.buffer_frames = i64::from(result(AAudioStream_getBufferSizeInFrames(handle))?);
            if self.buffer_frames == 0 {
                return Err(io::Error::other("AAudio returned an empty playback buffer"));
            }
            result(AAudioStream_requestStart(handle))?;
            DEVICE_ID.store(AAudioStream_getDeviceId(handle), Ordering::Relaxed);
        }
        Ok(())
    }

    fn reopen(&mut self, format: Format) -> io::Result<bool> {
        let now = Instant::now();
        if self.retry_after.is_some_and(|deadline| now < deadline) {
            return Ok(false);
        }
        // A Bluetooth output may disappear again while Android is routing.
        // Bound retries without sleeping on the network/control thread.
        self.retry_after = Some(now + RETRY);
        if let Err(error) = self.open(format) {
            self.retire();
            if now.duration_since(*self.failed_since.get_or_insert(now)) >= Duration::from_secs(5) {
                return Err(error);
            }
            return Ok(false);
        }
        self.failed_since = None;
        Ok(true)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.retire();
    }
}

impl Output for Device {
    fn configure(&mut self, format: Format) -> io::Result<()> {
        self.clear()?;
        self.reopen(format).map(|_| ())
    }

    fn writable_frames(&mut self, format: Format, _queued: usize) -> io::Result<usize> {
        if self.handle.is_none() && !self.reopen(format)? {
            return Ok(0);
        }
        let stream = self
            .handle
            .ok_or_else(|| io::Error::other("AAudio is closed"))?
            .as_ptr();
        self.grow_on_underrun(stream);
        // The presentation timestamp can stall after an underrun. The
        // read/write counters describe the buffer's capacity independently.
        let buffered = unsafe {
            AAudioStream_getFramesWritten(stream)
                .saturating_sub(AAudioStream_getFramesRead(stream))
                .max(0)
        };
        Ok(self.buffer_frames.saturating_sub(buffered).max(0) as usize)
    }

    fn write(&mut self, samples: &[i32]) -> io::Result<usize> {
        let stream = self
            .handle
            .ok_or_else(|| io::Error::other("AAudio is closed"))?;
        self.samples.clear();
        self.samples.extend(
            samples
                .iter()
                .map(|sample| (*sample as f64 / 2_147_483_648.0) as f32),
        );
        let frames = (samples.len() / self.channels) as c_int;
        // Zero timeout keeps the SlimProto loop responsive to stop and status.
        let written =
            unsafe { AAudioStream_write(stream.as_ptr(), self.samples.as_ptr().cast(), frames, 0) };
        if matches!(written, ERROR_DISCONNECTED | ERROR_INVALID_STATE) {
            self.retire();
            return Ok(0);
        }
        let written = result(written)? as usize;
        if self.progress.write_blocked(Instant::now(), written) {
            self.retire();
            return Ok(0);
        }
        tap(&self.samples[..written * self.channels], self.channels);
        Ok(written)
    }

    fn queued_frames(&mut self) -> io::Result<usize> {
        let Some(stream) = self.handle else {
            return Ok(0);
        };
        let stream = stream.as_ptr();
        if self.paused {
            // Nothing moves, so there is no stall or timestamp to watch.
            let queued = unsafe { AAudioStream_getFramesWritten(stream) - AAudioStream_getFramesRead(stream) };
            return Ok(queued.max(0) as usize);
        }
        // getState alone is cached. Poll even during drain, before a full
        // buffer can prevent the write that would report a disconnect.
        let mut state = STATE_UNKNOWN;
        let status = unsafe { AAudioStream_waitForStateChange(stream, STATE_UNKNOWN, &mut state, 0) };
        if status < 0 {
            state = unsafe { AAudioStream_getState(stream) };
        }
        if status == ERROR_DISCONNECTED || !matches!(state, STATE_STARTING | STATE_STARTED) {
            self.retire();
            return Ok(0);
        }
        let written = unsafe { AAudioStream_getFramesWritten(stream) };
        let read = unsafe { AAudioStream_getFramesRead(stream) };
        if self.progress.stalled(Instant::now(), read, written) {
            self.retire();
            return Ok(0);
        }
        let mut frame = 0;
        let mut nanos = 0;
        let mut now = TimeSpec {
            seconds: 0,
            nanoseconds: 0,
        };
        // AAudio's monotonic timestamp estimates audible presentation. Use
        // the device's read cursor while the timestamp is absent or stale.
        let presented = unsafe {
            if AAudioStream_getTimestamp(stream, MONOTONIC, &mut frame, &mut nanos)
                == 0
                && clock_gettime(MONOTONIC, &mut now) == 0
            {
                let current = i64::from(now.seconds)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(i64::from(now.nanoseconds));
                let age = current.saturating_sub(nanos);
                if (0..=100_000_000).contains(&age) {
                    frame + age * self.rate / 1_000_000_000
                } else {
                    read
                }
            } else {
                read
            }
        };
        Ok(written.saturating_sub(presented).max(0) as usize)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.retire();
        self.retry_after = None;
        self.failed_since = None;
        Ok(())
    }

    /// A running stream keeps the phone awake even when it plays nothing. The
    /// TV has no battery, and its visualiser and AVR prefer a steady stream.
    fn pause(&mut self, paused: bool) -> io::Result<()> {
        if HOST_VOLUME.load(Ordering::Relaxed) || self.paused == paused {
            return Ok(());
        }
        let Some(stream) = self.handle else { return Ok(()) };
        let asked = unsafe {
            if paused { AAudioStream_requestPause(stream.as_ptr()) } else { AAudioStream_requestStart(stream.as_ptr()) }
        };
        if asked < 0 {
            // The device went away meanwhile: open another for the next write.
            self.retire();
            return Ok(());
        }
        self.progress = Progress::default();
        self.paused = paused;
        Ok(())
    }

    fn slack(&self) -> Option<Duration> {
        if HOST_VOLUME.load(Ordering::Relaxed) {
            return None;
        }
        // A quarter of what the device holds, so three can be missed.
        let held = if self.handle.is_some() && self.rate > 0 { self.buffer_frames * 1000 / self.rate / 4 } else { 10 };
        Some(Duration::from_millis(held.clamp(2, 25) as u64))
    }

    fn changed(&mut self) {
        changed();
    }
}

fn result(code: c_int) -> io::Result<c_int> {
    if code >= 0 {
        return Ok(code);
    }
    // AAudio returns a static, NUL-terminated description for result codes.
    let description = unsafe { CStr::from_ptr(AAudio_convertResultToText(code)) };
    Err(io::Error::other(format!(
        "AAudio: {}",
        description.to_string_lossy()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_output_recovers_even_when_no_more_writes_fit() {
        let mut progress = Progress::default();
        let start = Instant::now();
        assert!(!progress.stalled(start, 0, 4410));
        assert!(!progress.stalled(start + STALL / 2, 0, 4410));
        assert!(progress.stalled(start + STALL, 0, 4410));
    }

    #[test]
    fn consuming_or_drained_streams_do_not_reopen() {
        let mut progress = Progress::default();
        let start = Instant::now();
        assert!(!progress.stalled(start, 0, 4410));
        assert!(!progress.stalled(start + STALL, 4410, 8820));
        assert!(!progress.stalled(start + STALL * 2, 8820, 8820));
        assert!(!progress.stalled(start + STALL * 10, 8820, 8820));
        assert!(!progress.stalled(start + STALL * 11, 8820, 13230));
    }

    #[test]
    fn temporary_backpressure_is_distinct_from_repeated_zero_writes() {
        let mut progress = Progress::default();
        let start = Instant::now();
        assert!(!progress.write_blocked(start, 0));
        assert!(!progress.write_blocked(start + STALL / 2, 1));
        assert!(!progress.write_blocked(start + STALL, 0));
        assert!(progress.write_blocked(start + STALL * 2, 0));
    }
}
