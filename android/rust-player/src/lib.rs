//! JNI-facing lifecycle and the Android audio output for the Rust player.

use std::collections::VecDeque;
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
static TAP: Mutex<VecDeque<f32>> = Mutex::new(VecDeque::new());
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
            slow_status: !HOST_VOLUME.load(Ordering::Relaxed),
            sounds: false,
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
const POWER_SAVING: c_int = 11;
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
    fn AAudioStream_getPerformanceMode(stream: *mut c_void) -> c_int;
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
    format: Option<Format>,
    /// Trill says the player is by itself, and since when.
    alone: bool,
    alone_since: Option<Instant>,
    /// The open stream is the power-saving one.
    saving: bool,
    /// The power-saving stream has begun to play and has its full buffer.
    grown: bool,
    /// Frames of silence at the end of what the stream was given.
    padding: i64,
    /// Times a power-saving stream stood still. After two, or if one can't be
    /// opened, the phone gets the prompt output for good.
    stalls: u8,
    refused: bool,
    /// When the stream was last started, on AAudio's clock.
    started_ns: i64,
    unheard: Unheard,
}

/// What a stream was given lately, so that another can take over from the
/// sample last heard.
#[derive(Default)]
struct Unheard {
    /// Samples given to the open stream, oldest first.
    given: VecDeque<f32>,
    /// Samples the next stream has yet to be given.
    again: VecDeque<f32>,
    /// Frames in the open stream that weren't heard at the last look.
    queued: usize,
}

impl Unheard {
    fn gave(&mut self, samples: &[f32], channels: usize, rate: i64) {
        self.given.extend(samples);
        self.queued += samples.len() / channels.max(1);
        // More than any stream holds. Trimmed rarely, not on each write.
        let keep = rate.max(0) as usize * channels * 2;
        if self.given.len() > keep * 2 {
            self.given.drain(..self.given.len() - keep);
        }
    }

    /// The stream is about to close: what it didn't play comes first.
    fn take_back(&mut self, channels: usize) {
        let count = (self.queued * channels).min(self.given.len());
        for sample in self.given.drain(self.given.len() - count..).rev() {
            self.again.push_front(sample);
        }
        self.given.clear();
        self.queued = 0;
    }

    fn forget(&mut self) {
        *self = Self::default();
    }
}

const STATE_UNKNOWN: c_int = 1;
const STATE_STARTING: c_int = 3;
const STATE_STARTED: c_int = 4;
const ERROR_DISCONNECTED: c_int = -899;
const ERROR_INVALID_STATE: c_int = -895;
const STALL: Duration = Duration::from_millis(1500);
const RETRY: Duration = Duration::from_millis(250);
/// How long a player that leaves a group keeps the prompt output. Changing
/// over is a short gap in the sound, and it may be about to join another.
const SETTLE: Duration = Duration::from_secs(5);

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
                // Stopping would let a long buffer play out.
                if self.saving {
                    AAudioStream_requestPause(stream.as_ptr());
                } else {
                    AAudioStream_requestStop(stream.as_ptr());
                }
                AAudioStream_close(stream.as_ptr());
            }
        }
    }

    fn may_save(&self) -> bool {
        self.alone && !self.refused && !HOST_VOLUME.load(Ordering::Relaxed)
    }

    /// Close the stream, and keep what wasn't heard for the next one.
    fn hand_over(&mut self) {
        self.retire();
        self.unheard.take_back(self.channels);
    }

    /// The device went away or stood still. A power-saving stream holds up
    /// to a second, too much to lose.
    fn lost(&mut self) {
        if self.saving {
            self.hand_over();
        } else {
            self.retire();
            self.unheard.forget();
        }
    }

    fn stood_still(&mut self) {
        if self.saving {
            self.stalls += 1;
            self.refused |= self.stalls >= 2;
        }
        self.lost();
    }

    /// Change between the prompt and the power-saving output when the player
    /// joins or leaves a group.
    fn suit(&mut self) {
        if self.handle.is_none() || self.saving == self.may_save() {
            return;
        }
        let settled = self.alone_since.is_none_or(|since| since.elapsed() >= SETTLE);
        if self.saving || self.paused || settled {
            self.hand_over();
        }
    }

    /// Give the open stream what the last one didn't play.
    fn catch_up(&mut self) -> io::Result<()> {
        if self.paused || self.unheard.again.is_empty() {
            return Ok(());
        }
        let Some(format) = self.format else { return Ok(()) };
        if self.handle.is_none() && !self.reopen(format)? {
            return Ok(());
        }
        let space = self.space()? * self.channels;
        let samples: Vec<f32> = self.unheard.again.iter().take(space).copied().collect();
        if !samples.is_empty() {
            let accepted = self.submit(&samples)?;
            self.unheard.again.drain(..accepted * self.channels);
        }
        Ok(())
    }

    /// Frames the open stream has room for.
    fn space(&mut self) -> io::Result<usize> {
        let stream = self
            .handle
            .ok_or_else(|| io::Error::other("AAudio is closed"))?
            .as_ptr();
        // The presentation timestamp can stall after an underrun. The
        // read/write counters describe the buffer's capacity independently.
        let (written, read) = unsafe { (AAudioStream_getFramesWritten(stream), AAudioStream_getFramesRead(stream)) };
        if !self.saving {
            self.grow_on_underrun(stream);
        } else if !self.grown && read > 0 {
            // Android starts a stream once its buffer is full, so the long
            // buffer has to wait until the sound has begun.
            self.grown = true;
            if let Ok(size) = result(unsafe { AAudioStream_setBufferSizeInFrames(stream, self.capacity_frames as c_int) }) {
                self.buffer_frames = i64::from(size);
            }
        }
        Ok(self.buffer_frames.saturating_sub(written.saturating_sub(read).max(0)).max(0) as usize)
    }

    /// Write to the open stream without waiting. Returns the frames it took.
    fn submit(&mut self, samples: &[f32]) -> io::Result<usize> {
        let stream = self
            .handle
            .ok_or_else(|| io::Error::other("AAudio is closed"))?;
        let frames = (samples.len() / self.channels) as c_int;
        // Zero timeout keeps the SlimProto loop responsive to stop and status.
        let written = unsafe { AAudioStream_write(stream.as_ptr(), samples.as_ptr().cast(), frames, 0) };
        if matches!(written, ERROR_DISCONNECTED | ERROR_INVALID_STATE) {
            self.lost();
            return Ok(0);
        }
        let written = result(written)? as usize;
        if self.progress.write_blocked(Instant::now(), written) {
            self.stood_still();
            return Ok(0);
        }
        let taken = &samples[..written * self.channels];
        if !HOST_VOLUME.load(Ordering::Relaxed) {
            self.unheard.gave(taken, self.channels, self.rate);
        }
        tap(taken, self.channels);
        Ok(written)
    }

    fn start(&mut self, stream: *mut c_void) -> io::Result<()> {
        self.started_ns = monotonic_ns();
        result(unsafe { AAudioStream_requestStart(stream) }).map(|_| ())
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
        if self.may_save() {
            match self.open_as(format, true) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    eprintln!("Trill Rust player: no power-saving output: {error}");
                    self.retire();
                    self.refused = true;
                }
            }
        }
        self.open_as(format, false)
    }

    fn open_as(&mut self, format: Format, saving: bool) -> io::Result<()> {
        self.saving = saving;
        self.grown = false;
        self.padding = 0;
        let mut builder = ptr::null_mut();
        let mut handle = ptr::null_mut();
        // AAudio owns the builder and stream handles. Only this player thread
        // accesses either handle, including during open and close.
        unsafe {
            result(AAudio_createStreamBuilder(&mut builder))?;
            AAudioStreamBuilder_setSampleRate(builder, format.rate as c_int);
            AAudioStreamBuilder_setChannelCount(builder, c_int::from(format.channels));
            AAudioStreamBuilder_setFormat(builder, PCM_FLOAT);
            AAudioStreamBuilder_setPerformanceMode(builder, if saving { POWER_SAVING } else { LOW_LATENCY });
            let capacity = if saving { format.rate } else { format.rate / 4 };
            AAudioStreamBuilder_setBufferCapacityInFrames(builder, capacity as c_int);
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
            if saving && AAudioStream_getPerformanceMode(handle) != POWER_SAVING {
                return Err(io::Error::other("AAudio chose another mode"));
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
            self.start(handle)?;
            DEVICE_ID.store(AAudioStream_getDeviceId(handle), Ordering::Relaxed);
        }
        Ok(())
    }

    /// Note how much of the open stream's audio has yet to be heard.
    fn look(&mut self) -> io::Result<()> {
        let Some(stream) = self.handle else {
            return Ok(());
        };
        let stream = stream.as_ptr();
        if self.paused {
            // Nothing moves, so there is no stall or timestamp to watch.
            let queued = unsafe { AAudioStream_getFramesWritten(stream) - AAudioStream_getFramesRead(stream) };
            self.unheard.queued = queued.max(0) as usize;
            return Ok(());
        }
        // getState alone is cached. Poll even during drain, before a full
        // buffer can prevent the write that would report a disconnect.
        let mut state = STATE_UNKNOWN;
        let status = unsafe { AAudioStream_waitForStateChange(stream, STATE_UNKNOWN, &mut state, 0) };
        if status < 0 {
            state = unsafe { AAudioStream_getState(stream) };
        }
        if status == ERROR_DISCONNECTED || !matches!(state, STATE_STARTING | STATE_STARTED) {
            self.lost();
            return Ok(());
        }
        let written = unsafe { AAudioStream_getFramesWritten(stream) };
        let read = unsafe { AAudioStream_getFramesRead(stream) };
        if self.progress.stalled(Instant::now(), read, written) {
            self.stood_still();
            return Ok(());
        }
        let mut frame = 0;
        let mut nanos = 0;
        // AAudio's monotonic timestamp estimates audible presentation. Use
        // the device's read cursor while the timestamp is absent or stale.
        // A power-saving output updates it less often and holds more audio of
        // its own, so the cursor would be some way ahead of the sound.
        let limit = if self.saving { 2_000_000_000 } else { 100_000_000 };
        let known = unsafe { AAudioStream_getTimestamp(stream, MONOTONIC, &mut frame, &mut nanos) } == 0;
        let age = monotonic_ns().saturating_sub(nanos);
        let presented = if !known || !(0..=limit).contains(&age) || self.saving && nanos < self.started_ns {
            read
        } else if self.saving {
            (frame + age * self.rate / 1_000_000_000).min(read)
        } else {
            frame + age * self.rate / 1_000_000_000
        };
        self.unheard.queued = (written - presented - self.padding).max(0) as usize;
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
        self.format = Some(format);
        self.reopen(format).map(|_| ())
    }

    fn writable_frames(&mut self, format: Format, _queued: usize) -> io::Result<usize> {
        if self.handle.is_none() && !self.reopen(format)? {
            return Ok(0);
        }
        self.catch_up()?;
        if self.handle.is_none() || !self.unheard.again.is_empty() {
            return Ok(0);
        }
        self.space()
    }

    fn write(&mut self, samples: &[i32]) -> io::Result<usize> {
        let mut floats = std::mem::take(&mut self.samples);
        floats.clear();
        floats.extend(
            samples
                .iter()
                .map(|sample| (*sample as f64 / 2_147_483_648.0) as f32),
        );
        let written = self.submit(&floats);
        self.samples = floats;
        written
    }

    /// Called until the queue is empty, with nothing more to write.
    fn finish(&mut self) -> io::Result<()> {
        self.catch_up()?;
        let Some(stream) = self.handle.filter(|_| self.saving && !self.grown) else { return Ok(()) };
        let (written, read) = unsafe {
            (AAudioStream_getFramesWritten(stream.as_ptr()), AAudioStream_getFramesRead(stream.as_ptr()))
        };
        // A sound too short to fill the buffer would never start: add silence.
        let short = self.buffer_frames - written;
        if read == 0 && written > 0 && short > 0 {
            let silence = vec![0_f32; short as usize * self.channels];
            let added = unsafe { AAudioStream_write(stream.as_ptr(), silence.as_ptr().cast(), short as c_int, 0) };
            self.padding += i64::from(added.max(0));
        }
        Ok(())
    }

    fn queued_frames(&mut self) -> io::Result<usize> {
        self.look()?;
        self.suit();
        Ok(self.unheard.queued + self.unheard.again.len() / self.channels.max(1))
    }

    fn clear(&mut self) -> io::Result<()> {
        self.retire();
        self.unheard.forget();
        self.format = None;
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
        let asked = if paused {
            result(unsafe { AAudioStream_requestPause(stream.as_ptr()) }).map(|_| ())
        } else {
            self.start(stream.as_ptr())
        };
        if asked.is_err() {
            // The device went away meanwhile: open another for the next write.
            self.lost();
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
        let most = if self.saving { 250 } else { 25 };
        Some(Duration::from_millis(held.clamp(2, most) as u64))
    }

    fn alone(&mut self, alone: bool) {
        if self.alone != alone {
            self.alone = alone;
            self.alone_since = alone.then(Instant::now);
        }
    }

    fn changed(&mut self) {
        changed();
    }
}

fn monotonic_ns() -> i64 {
    let mut now = TimeSpec { seconds: 0, nanoseconds: 0 };
    unsafe { clock_gettime(MONOTONIC, &mut now) };
    i64::from(now.seconds).saturating_mul(1_000_000_000).saturating_add(i64::from(now.nanoseconds))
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

    #[test]
    fn the_next_stream_starts_at_the_sample_last_heard() {
        let mut unheard = Unheard::default();
        let sound: Vec<f32> = (0..2000).map(|n| n as f32).collect();
        unheard.gave(&sound, 2, 1000);
        unheard.queued = 300;
        unheard.take_back(2);
        assert!(unheard.again.iter().eq(&sound[1400..]));
        // The next one takes some, plays part of that, and closes as well.
        let some: Vec<f32> = unheard.again.drain(..200).collect();
        unheard.gave(&some, 2, 1000);
        unheard.queued = 40;
        unheard.take_back(2);
        assert!(unheard.again.iter().eq(&sound[1520..]));
    }

    /// Plays silence on the phone it runs on (see android/README.md).
    #[cfg(target_os = "android")]
    #[test]
    fn a_phone_changes_outputs_without_losing_its_place() {
        const RATE: usize = 44_100;
        let format = Format { rate: RATE as u32, channels: 2, bits: 16, little_endian: true };
        let mut device = Device::default();
        let (mut given, mut heard, mut passes) = (0_usize, 0_usize, 0);
        // Returns how long the sound stood still at most.
        let mut play = |device: &mut Device, time: Duration| {
            let (start, from) = (Instant::now(), heard);
            let (mut moved, mut still, mut first) = (start, Duration::ZERO, None);
            while start.elapsed() < time {
                let queued = device.queued_frames().unwrap();
                let now = given.saturating_sub(queued);
                if now > heard {
                    first.get_or_insert(start.elapsed());
                    still = still.max(moved.elapsed());
                    (heard, moved) = (now, Instant::now());
                }
                let space = device.writable_frames(format, queued).unwrap();
                if space > 0 {
                    given += device.write(&vec![0; space * 2]).unwrap();
                }
                passes += 1;
                std::thread::sleep(device.slack().unwrap());
            }
            println!("  {:?}: heard {} ms, first {first:?}, longest wait {still:?}, {passes} passes, holds {} ms, power saving {}, xruns {}",
                start.elapsed(), (heard - from) * 1000 / RATE, device.buffer_frames * 1000 / RATE as i64, device.saving,
                device.handle.map_or(-1, |s| unsafe { AAudioStream_getXRunCount(s.as_ptr()) }));
            passes = 0;
            (heard - from) as f64 / RATE as f64 / start.elapsed().as_secs_f64()
        };
        device.alone(true);
        device.configure(format).unwrap();
        println!("alone, from the start:");
        play(&mut device, Duration::from_secs(3));
        assert!(device.saving && device.grown);
        let pace = play(&mut device, Duration::from_secs(8));
        assert!((0.95..1.05).contains(&pace), "{pace}");
        println!("paused and resumed:");
        let before = device.queued_frames().unwrap();
        device.pause(true).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        println!("  {} ms played on into the pause", before.saturating_sub(device.queued_frames().unwrap()) * 1000 / RATE);
        device.pause(false).unwrap();
        play(&mut device, Duration::from_secs(3));
        println!("joined a group:");
        device.alone(false);
        play(&mut device, Duration::from_secs(4));
        assert!(!device.saving);
        println!("left it:");
        device.alone(true);
        play(&mut device, Duration::from_secs(4));
        assert!(!device.saving);
        play(&mut device, Duration::from_secs(5));
        assert!(device.saving);
        println!("a skip:");
        let start = Instant::now();
        device.clear().unwrap();
        device.configure(format).unwrap();
        println!("  closed and opened in {:?}", start.elapsed());
        println!("a very short sound:");
        assert!(device.writable_frames(format, 0).unwrap() > 1000);
        assert_eq!(device.write(&[0; 2000]).unwrap(), 1000);
        let start = Instant::now();
        while device.queued_frames().unwrap() > 0 {
            device.finish().unwrap();
            assert!(start.elapsed() < Duration::from_secs(4), "never played");
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("  over after {:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(1) && device.saving);
    }

    /// Prints when the output changes over.
    #[cfg(target_os = "android")]
    struct Watched(Device, Option<(bool, bool)>, Instant);

    #[cfg(target_os = "android")]
    impl Output for Watched {
        fn configure(&mut self, format: Format) -> io::Result<()> {
            self.0.configure(format)
        }
        fn write(&mut self, samples: &[i32]) -> io::Result<usize> {
            assert!(samples.iter().all(|s| s.abs() < 1 << 20), "only silence, please");
            self.0.write(samples)
        }
        fn queued_frames(&mut self) -> io::Result<usize> {
            let queued = self.0.queued_frames()?;
            let state = Some((self.0.handle.is_some(), self.0.saving));
            if self.1 != state {
                println!("{:?}: open {}, power saving {}", self.2.elapsed(), self.0.handle.is_some(), self.0.saving);
                self.1 = state;
            }
            Ok(queued)
        }
        fn writable_frames(&mut self, format: Format, queued: usize) -> io::Result<usize> {
            self.0.writable_frames(format, queued)
        }
        fn finish(&mut self) -> io::Result<()> {
            self.0.finish()
        }
        fn clear(&mut self) -> io::Result<()> {
            println!("{:?}: clear", self.2.elapsed());
            self.0.clear()
        }
        fn pause(&mut self, paused: bool) -> io::Result<()> {
            println!("{:?}: pause {paused}", self.2.elapsed());
            self.0.pause(paused)
        }
        fn slack(&self) -> Option<Duration> {
            self.0.slack()
        }
        fn alone(&mut self, alone: bool) {
            self.0.alone(alone);
        }
    }

    /// Joins the Trill at `TRILL_TEST_HOST` for `TRILL_TEST_SECONDS`.
    #[cfg(target_os = "android")]
    #[test]
    fn a_phone_plays_silence_for_trill() {
        let Ok(host) = std::env::var("TRILL_TEST_HOST") else { return };
        let seconds = std::env::var("TRILL_TEST_SECONDS").unwrap().parse().unwrap();
        let config = Config {
            server: SocketAddr::new(host.parse().unwrap(), 3483),
            address: [2, 0x18, 0x92, 0, 0, 1],
            name: "Phone test".into(),
            local_volume: true,
            host_volume: false,
            slow_status: true,
            sounds: false,
        };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(seconds));
            STOP.store(true, Ordering::Relaxed);
        });
        let mut device = Watched(Device::default(), None, Instant::now());
        trill_slimproto_player::play_on_route(&config, &mut device, &STOP, &Route::new(config.server)).unwrap();
    }
}
