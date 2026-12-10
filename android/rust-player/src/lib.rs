//! JNI-facing lifecycle and the Android audio output for the Rust player.

use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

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

#[unsafe(no_mangle)]
pub extern "C" fn trill_rust_prepare() {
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

#[link(name = "aaudio")]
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
    /// What the stream was opened for, to open it again if Android stops it.
    format: Option<Format>,
    rate: i64,
    channels: usize,
    buffer_frames: i64,
    capacity_frames: i64,
    xruns: c_int,
    revived: Option<std::time::Instant>,
    samples: Vec<f32>,
}

const STATE_STARTING: c_int = 3;
const STATE_STARTED: c_int = 4;
const ERROR_DISCONNECTED: c_int = -899;

impl Device {
    /// A stream Android stopped or disconnected (a pause, a change of
    /// output, the app in the background) plays nothing however much is
    /// written to it: open a new one.
    fn revive(&mut self) -> io::Result<bool> {
        let Some(stream) = self.handle else { return Ok(false) };
        let state = unsafe { AAudioStream_getState(stream.as_ptr()) };
        if matches!(state, STATE_STARTING | STATE_STARTED)
            || self.revived.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
        {
            return Ok(false);
        }
        self.revived = Some(std::time::Instant::now());
        let format = self.format.ok_or_else(|| io::Error::other("AAudio format unknown"))?;
        self.configure(format)?;
        Ok(true)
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
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

impl Output for Device {
    fn configure(&mut self, format: Format) -> io::Result<()> {
        self.clear()?;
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
                self.clear()?;
                return Err(io::Error::other(
                    "AAudio cannot open the negotiated PCM format",
                ));
            }
            self.rate = i64::from(format.rate);
            self.channels = usize::from(format.channels);
            self.format = Some(format);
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

    fn writable_frames(&mut self, _format: Format, _queued: usize) -> io::Result<usize> {
        self.revive()?;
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
        if written == ERROR_DISCONNECTED {
            // Headphones out, Bluetooth gone: carry on with the new output.
            let format = self.format.ok_or_else(|| io::Error::other("AAudio format unknown"))?;
            self.configure(format)?;
            return Ok(0);
        }
        let written = result(written)? as usize;
        tap(&self.samples[..written * self.channels], self.channels);
        Ok(written)
    }

    fn queued_frames(&mut self) -> io::Result<usize> {
        let Some(stream) = self.handle else {
            return Ok(0);
        };
        let stream = stream.as_ptr();
        let mut frame = 0;
        let mut nanos = 0;
        let mut now = TimeSpec {
            seconds: 0,
            nanoseconds: 0,
        };
        // AAudio's monotonic timestamp estimates audible presentation. Use
        // the device's read cursor while the timestamp is absent or stale.
        let (written, presented) = unsafe {
            let written = AAudioStream_getFramesWritten(stream);
            let presented = if AAudioStream_getTimestamp(stream, MONOTONIC, &mut frame, &mut nanos)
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
                    AAudioStream_getFramesRead(stream)
                }
            } else {
                AAudioStream_getFramesRead(stream)
            };
            (written, presented)
        };
        Ok(written.saturating_sub(presented).max(0) as usize)
    }

    fn clear(&mut self) -> io::Result<()> {
        DEVICE_ID.store(0, Ordering::Relaxed);
        if let Some(stream) = self.handle.take() {
            result(unsafe { AAudioStream_close(stream.as_ptr()) })?;
        }
        Ok(())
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
