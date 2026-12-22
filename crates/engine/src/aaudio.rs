//! The Android output backend: AAudio, directly.
//!
//! cpal's Android path never asks for a sharing mode, so it cannot see - or hold - the exclusive
//! MMAP path the M0 probe proved exists on some devices (docs/BITPERFECT_ANDROID.md). This module
//! talks to libaaudio.so the way the probe does: request EXCLUSIVE + LOW_LATENCY at the source
//! rate, read back what the system actually granted, and let the player take the exclusive path
//! only when the readback passes every gate. Anything the device will not grant falls back to
//! cpal's shared stream, exactly as before - the exclusive path is an upgrade, never a risk.
//!
//! Symbols newer than the minSdk's API level (`getHardwareSampleRate` & friends, `isMMapUsed`)
//! are resolved with dlsym and reported as `None` when absent. M0 proved availability does not
//! follow the header's API gate - Android 12 has `isMMapUsed`, Android 15 has the hardware
//! getters - so the readback answers honestly instead of assuming.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use log::{info, warn};
use rtrb::Consumer;

use crate::meter::MeterBank;
use crate::model::{Hertz, OutputReality, Performance, Sharing, WireFormat};
use crate::pipeline::FeedStatus;
use crate::player::{callback, Callback};

// ---------------------------------------------------------------- constants
// Mirrored from the NDK's aaudio/AAudio.h; every aaudio_*_t is int32_t.

type AAudioResult = i32;
type AAudioFormat = i32;
type AAudioSharing = i32;
type AAudioPerf = i32;

const AAUDIO_OK: AAudioResult = 0;
const AAUDIO_FORMAT_PCM_I16: AAudioFormat = 1;
const AAUDIO_FORMAT_PCM_FLOAT: AAudioFormat = 2;
const AAUDIO_SHARING_MODE_EXCLUSIVE: AAudioSharing = 0;
const AAUDIO_SHARING_MODE_SHARED: AAudioSharing = 1;
const AAUDIO_SHARING_MODE_NON_REALTIME: AAudioSharing = 2;
const AAUDIO_PERFORMANCE_MODE_NONE: AAudioPerf = 10;
const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: AAudioPerf = 12;
const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;
const AAUDIO_CALLBACK_RESULT_STOP: i32 = 1;

// Opaque handles; the header only ever passes pointers around.
type AAudioStreamBuilder = c_void;
type AAudioStream = c_void;

// ------------------------------------------------------- core API FFI

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> AAudioResult;
    fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, sample_rate: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channel_count: i32);
    fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: AAudioFormat);
    fn AAudioStreamBuilder_setSharingMode(
        builder: *mut AAudioStreamBuilder,
        sharing: AAudioSharing,
    );
    fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, perf: AAudioPerf);
    fn AAudioStreamBuilder_setDataCallback(
        builder: *mut AAudioStreamBuilder,
        callback: Option<
            unsafe extern "C" fn(*mut AAudioStream, *mut c_void, *mut c_void, i32) -> i32,
        >,
        user_data: *mut c_void,
    );
    fn AAudioStreamBuilder_openStream(
        builder: *mut AAudioStreamBuilder,
        stream: *mut *mut AAudioStream,
    ) -> AAudioResult;
    fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> AAudioResult;
    fn AAudioStream_requestStart(stream: *mut AAudioStream) -> AAudioResult;
    fn AAudioStream_requestStop(stream: *mut AAudioStream) -> AAudioResult;
    fn AAudioStream_close(stream: *mut AAudioStream) -> AAudioResult;
    fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getFormat(stream: *mut AAudioStream) -> AAudioFormat;
    fn AAudioStream_getSharingMode(stream: *mut AAudioStream) -> AAudioSharing;
    fn AAudioStream_getPerformanceMode(stream: *mut AAudioStream) -> AAudioPerf;
    fn AAudioStream_getDeviceId(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getFramesPerBurst(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getBufferCapacityInFrames(stream: *mut AAudioStream) -> i32;
    fn AAudio_convertResultToText(result: AAudioResult) -> *const c_char;
}

// ------------------------------------------- dlsym for newer-than-minSdk

type GetHardwareSampleRate = unsafe extern "C" fn(*mut AAudioStream) -> i32;
type GetHardwareFormat = unsafe extern "C" fn(*mut AAudioStream) -> i32;
type GetHardwareChannelCount = unsafe extern "C" fn(*mut AAudioStream) -> i32;
type IsMMapUsed = unsafe extern "C" fn(*mut AAudioStream) -> bool;

struct OptionalApi {
    hw_rate: Option<GetHardwareSampleRate>,
    #[allow(dead_code)]
    hw_format: Option<GetHardwareFormat>,
    #[allow(dead_code)]
    hw_channels: Option<GetHardwareChannelCount>,
    is_mmap: Option<IsMMapUsed>,
}

/// Resolve a function symbol; the caller picks the concrete fn-pointer type.
/// SAFETY: the symbol stays loaded for the process lifetime.
macro_rules! dlsym_fn {
    ($lib:expr, $name:expr, $ty:ty) => {{
        let sym = unsafe { libc::dlsym($lib, $name.as_ptr()) };
        if sym.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute::<*mut c_void, $ty>(sym) })
        }
    }};
}

/// libaaudio.so is already mapped (we link against it); dlopen just attaches to it and dlsym
/// picks up the symbols the NDK headers gate by API level.
///
/// SAFETY: the handle is kept for the process lifetime (never dlclose'd), so every resolved
/// pointer stays valid as long as the process lives.
unsafe fn resolve_optional() -> OptionalApi {
    let lib = libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW);
    if lib.is_null() {
        warn!("dlopen(libaaudio.so) failed; hardware getters unavailable");
        return OptionalApi {
            hw_rate: None,
            hw_format: None,
            hw_channels: None,
            is_mmap: None,
        };
    }
    OptionalApi {
        hw_rate: dlsym_fn!(
            lib,
            c"AAudioStream_getHardwareSampleRate",
            GetHardwareSampleRate
        ),
        hw_format: dlsym_fn!(lib, c"AAudioStream_getHardwareFormat", GetHardwareFormat),
        hw_channels: dlsym_fn!(
            lib,
            c"AAudioStream_getHardwareChannelCount",
            GetHardwareChannelCount
        ),
        is_mmap: dlsym_fn!(lib, c"AAudioStream_isMMapUsed", IsMMapUsed),
    }
}

static OPTIONAL: OnceLock<OptionalApi> = OnceLock::new();

/// The optional symbols, resolved once per process.
fn optional_api() -> &'static OptionalApi {
    OPTIONAL.get_or_init(|| unsafe { resolve_optional() })
}

fn map_format(f: AAudioFormat) -> WireFormat {
    match f {
        AAUDIO_FORMAT_PCM_I16 => WireFormat::Int16,
        AAUDIO_FORMAT_PCM_FLOAT => WireFormat::Float,
        _ => WireFormat::Unknown,
    }
}

fn map_sharing(s: AAudioSharing) -> Sharing {
    match s {
        AAUDIO_SHARING_MODE_EXCLUSIVE => Sharing::Exclusive,
        AAUDIO_SHARING_MODE_SHARED => Sharing::Shared,
        AAUDIO_SHARING_MODE_NON_REALTIME => Sharing::NonRealtime,
        _ => Sharing::Unknown,
    }
}

fn map_perf(p: AAudioPerf) -> Performance {
    match p {
        AAUDIO_PERFORMANCE_MODE_NONE => Performance::Off,
        AAUDIO_PERFORMANCE_MODE_LOW_LATENCY => Performance::LowLatency,
        _ => Performance::Unknown,
    }
}

/// The AAudio error text for a result code, for logs and the deck's tooltip.
fn result_text(rc: AAudioResult) -> String {
    let s = unsafe { AAudio_convertResultToText(rc) };
    if s.is_null() {
        format!("result {rc}")
    } else {
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

/// Read back everything the stream reports, next to what was requested.
///
/// SAFETY: `stream` must be an open, live stream.
unsafe fn readback(stream: *mut AAudioStream, requested_rate: Hertz) -> OutputReality {
    let opt = optional_api();
    let mut r = OutputReality {
        requested_rate,
        stream_rate: AAudioStream_getSampleRate(stream).max(0) as u32,
        hardware_rate: None,
        sharing: map_sharing(AAudioStream_getSharingMode(stream)),
        performance: map_perf(AAudioStream_getPerformanceMode(stream)),
        format: map_format(AAudioStream_getFormat(stream)),
        channels: AAudioStream_getChannelCount(stream).max(0) as u16,
        device_id: AAudioStream_getDeviceId(stream),
        burst: AAudioStream_getFramesPerBurst(stream).max(0) as u32,
        capacity: AAudioStream_getBufferCapacityInFrames(stream).max(0) as u32,
        mmap_used: None,
        accepted: false,
    };
    if let Some(f) = opt.hw_rate {
        let h = f(stream);
        if h > 0 {
            r.hardware_rate = Some(h as u32);
        }
    }
    if let Some(f) = opt.is_mmap {
        r.mmap_used = Some(f(stream));
    }
    r
}

/// Open a stream the way the exclusive path would - EXCLUSIVE + LOW_LATENCY at the requested
/// rate - and read back what the system actually granted. The stream is closed right away: this
/// is a question, not playback. A refused open answers with an all-`Unknown` reality that no
/// grant check can pass, so the caller falls back to the shared path.
pub fn probe(rate: Hertz, channels: u16, format: WireFormat) -> OutputReality {
    let want = match format {
        WireFormat::Int16 => AAUDIO_FORMAT_PCM_I16,
        WireFormat::Float => AAUDIO_FORMAT_PCM_FLOAT,
        WireFormat::Unknown => AAUDIO_FORMAT_PCM_I16,
    };
    let mut builder: *mut AAudioStreamBuilder = std::ptr::null_mut();
    let rc = unsafe { AAudio_createStreamBuilder(&mut builder) };
    if rc != AAUDIO_OK || builder.is_null() {
        warn!(
            "AAudio_createStreamBuilder failed ({}); exclusive probe refused",
            result_text(rc)
        );
        return OutputReality {
            requested_rate: rate,
            ..Default::default()
        };
    }
    let mut stream: *mut AAudioStream = std::ptr::null_mut();
    let open_rc = unsafe {
        AAudioStreamBuilder_setFormat(builder, want);
        AAudioStreamBuilder_setChannelCount(builder, channels.max(1) as i32);
        AAudioStreamBuilder_setSampleRate(builder, rate as i32);
        // The exact combination M0 proved some devices grant: EXCLUSIVE + LOW_LATENCY (MMAP).
        AAudioStreamBuilder_setSharingMode(builder, AAUDIO_SHARING_MODE_EXCLUSIVE);
        AAudioStreamBuilder_setPerformanceMode(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
        AAudioStreamBuilder_openStream(builder, &mut stream)
    };
    if open_rc != AAUDIO_OK || stream.is_null() {
        unsafe {
            AAudioStreamBuilder_delete(builder);
        }
        info!(
            "exclusive probe at {} Hz refused ({}); shared path stays",
            rate,
            result_text(open_rc)
        );
        return OutputReality {
            requested_rate: rate,
            ..Default::default()
        };
    }
    let reality = unsafe { readback(stream, rate) };
    unsafe {
        AAudioStream_close(stream);
        AAudioStreamBuilder_delete(builder);
    }
    info!(
        "exclusive probe at {} Hz granted: {:?} {:?} {} ch burst {} cap {} mmap={} hw={:?}",
        reality.stream_rate,
        reality.sharing,
        reality.performance,
        reality.channels,
        reality.burst,
        reality.capacity,
        reality.mmap_used.unwrap_or(false),
        reality.hardware_rate,
    );
    reality
}

/// What the audio thread's callback owns. Boxed and handed to AAudio as `user_data`; the box is
/// freed only after `AAudioStream_close` returns - close waits for the callback to leave - so
/// the pointer is never read across a lifetime.
struct CallbackState {
    cons: Consumer<f32>,
    cb: Callback,
    bank: MeterBank,
    feed: Arc<FeedStatus>,
    ch: usize,
    format: WireFormat,
    /// Frames the device actually pulled since start - the clock the player's gate measures.
    /// Written only from the audio thread, read from the control thread; shared through an Arc
    /// so neither thread borrows the other's reference.
    frames: Arc<AtomicU64>,
}

/// The AAudio data callback: runs the engine's one callback - the same function the WASAPI
/// render thread runs - and counts what the device pulled.
///
/// SAFETY: `user_data` points at the `CallbackState` owned by the `AaudioStream`, which outlives
/// the stream: `AAudioStream_close` returns before the box is freed. `audio_data` points at
/// `num_frames * channels` samples of the container `format` names.
unsafe extern "C" fn trampoline(
    _stream: *mut AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> i32 {
    let st = unsafe { &mut *(user_data.cast::<CallbackState>()) };
    st.frames
        .fetch_add(num_frames.max(0) as u64, Ordering::Relaxed);
    let n = num_frames.max(0) as usize * st.ch;
    match st.format {
        WireFormat::Float => {
            let buf = unsafe { std::slice::from_raw_parts_mut(audio_data.cast::<f32>(), n) };
            callback(buf, st.ch, &mut st.cons, &mut st.cb, &mut st.bank, &st.feed);
        }
        WireFormat::Int16 => {
            let buf = unsafe { std::slice::from_raw_parts_mut(audio_data.cast::<i16>(), n) };
            callback(buf, st.ch, &mut st.cons, &mut st.cb, &mut st.bank, &st.feed);
        }
        // The engine only opens streams it can carry; anything else ends the stream rather than
        // writing samples into a buffer whose container cannot be named.
        _ => return AAUDIO_CALLBACK_RESULT_STOP,
    }
    AAUDIO_CALLBACK_RESULT_CONTINUE
}

/// A started AAudio stream: the exclusive playback path. The player holds it exactly like the
/// cpal stream; the AAudio thread runs the engine's one callback.
pub struct AaudioStream {
    stream: *mut AAudioStream,
    state: *mut CallbackState,
    /// The same counter the callback writes through, read by the player's clock gate.
    frames: Arc<AtomicU64>,
    /// `requestStart` has gone out: `play()` is then a no-op, because AAudio keeps pulling
    /// whether or not the transport flag says PLAY (the callback writes silence while paused).
    started: AtomicBool,
    /// When the stream started; the player's clock gate measures against this. Written once,
    /// before the player takes ownership, then read-only.
    t0: Option<Instant>,
    rate: Hertz,
}

// The player moves the stream between threads through its state; the raw pointers inside are
// only ever touched on the thread that opened the stream and on the AAudio callback thread,
// which `AAudioStream_close` synchronises before the state box is freed.
unsafe impl Send for AaudioStream {}

impl AaudioStream {
    /// Open the exclusive stream at `(rate, channels)` in container `format`, wired to the ring
    /// consumer `cons`. Nothing plays until [`Self::start`].
    ///
    /// Fails - with the AAudio text - when the builder or the open refuses; the player then
    /// falls back to the shared cpal path, so a refusal here costs nothing audible.
    pub fn open(
        rate: Hertz,
        channels: u16,
        format: WireFormat,
        cons: Consumer<f32>,
        bank: MeterBank,
        feed: Arc<FeedStatus>,
    ) -> Result<Self, String> {
        let frames = Arc::new(AtomicU64::new(0));
        let state = Box::new(CallbackState {
            cons,
            cb: Callback::new(),
            bank,
            feed,
            ch: channels.max(1) as usize,
            format,
            frames: frames.clone(),
        });
        let state_ptr = Box::into_raw(state);

        let mut builder: *mut AAudioStreamBuilder = std::ptr::null_mut();
        let rc = unsafe { AAudio_createStreamBuilder(&mut builder) };
        if rc != AAUDIO_OK || builder.is_null() {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            return Err(format!("AAudio_createStreamBuilder: {}", result_text(rc)));
        }
        let want = match format {
            WireFormat::Int16 => AAUDIO_FORMAT_PCM_I16,
            WireFormat::Float => AAUDIO_FORMAT_PCM_FLOAT,
            WireFormat::Unknown => AAUDIO_FORMAT_PCM_I16,
        };
        let mut stream: *mut AAudioStream = std::ptr::null_mut();
        let open_rc = unsafe {
            AAudioStreamBuilder_setFormat(builder, want);
            AAudioStreamBuilder_setChannelCount(builder, channels.max(1) as i32);
            AAudioStreamBuilder_setSampleRate(builder, rate as i32);
            AAudioStreamBuilder_setSharingMode(builder, AAUDIO_SHARING_MODE_EXCLUSIVE);
            AAudioStreamBuilder_setPerformanceMode(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
            AAudioStreamBuilder_setDataCallback(
                builder,
                Some(trampoline),
                state_ptr.cast::<c_void>(),
            );
            AAudioStreamBuilder_openStream(builder, &mut stream)
        };
        if open_rc != AAUDIO_OK || stream.is_null() {
            unsafe {
                AAudioStreamBuilder_delete(builder);
                drop(Box::from_raw(state_ptr));
            }
            return Err(format!("AAudio exclusive open: {}", result_text(open_rc)));
        }
        Ok(Self {
            stream,
            state: state_ptr,
            frames,
            started: AtomicBool::new(false),
            t0: None,
            rate,
        })
    }

    /// Start the device pulling. The player calls this once, before handing the stream out,
    /// then measures the real clock with [`Self::measured_hz`] before committing to it.
    pub fn start(&mut self) -> Result<(), String> {
        if self.started.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.t0 = Some(Instant::now());
        let rc = unsafe { AAudioStream_requestStart(self.stream) };
        if rc != AAUDIO_OK {
            return Err(format!("AAudio requestStart: {}", result_text(rc)));
        }
        self.started.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// The clock gate: waits `window`, then reports the rate the device actually pulled at.
    /// M0's "slow motion" case - a stream granted a high rate that runs lower - shows up here
    /// as a fraction of `rate`, never as a number near it. `0.0` when nothing was pulled.
    pub fn measured_hz(&self, window: Duration) -> f64 {
        std::thread::sleep(window);
        let frames = self.frames.load(Ordering::Relaxed);
        match self.t0 {
            Some(t0) => {
                let elapsed = t0.elapsed().as_secs_f64();
                if elapsed > 0.0 {
                    frames as f64 / elapsed
                } else {
                    0.0
                }
            }
            None => 0.0,
        }
    }

    /// What the device actually granted on this stream, read back after it is live. The player
    /// runs the grant gates on this, then sets `accepted` itself.
    pub fn reality(&self) -> OutputReality {
        // SAFETY: the stream is open for the lifetime of `self`.
        unsafe { readback(self.stream, self.rate) }
    }

    /// PLAY on a started stream is a no-op: the transport flag inside the callback gates sound,
    /// and AAudio keeps pulling either way. Pausing likewise never stops the stream - an
    /// exclusive stream that stops might hand the device back - the callback writes silence
    /// while the transport is paused.
    pub fn play(&self) -> Result<(), String> {
        if !self.started.load(Ordering::Relaxed) {
            // Defensive: the player always starts the stream before taking it. If a PLAY
            // somehow arrives first, start the device here; the clock gate already ran on a
            // started stream, so `t0` stays as it is.
            let rc = unsafe { AAudioStream_requestStart(self.stream) };
            if rc != AAUDIO_OK {
                return Err(format!("AAudio requestStart: {}", result_text(rc)));
            }
            self.started.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn pause(&self) {
        // No-op, by design: see `play()`.
    }
}

impl Drop for AaudioStream {
    fn drop(&mut self) {
        if self.started.load(Ordering::Relaxed) {
            let rc = unsafe { AAudioStream_requestStop(self.stream) };
            if rc != AAUDIO_OK {
                warn!("AAudio requestStop: {}", result_text(rc));
            }
        }
        // SAFETY: `close` waits for the audio thread to leave the callback (the AAudio
        // contract), so the state box is only freed here - never while the callback can still
        // reach it.
        let rc = unsafe { AAudioStream_close(self.stream) };
        if rc != AAUDIO_OK {
            warn!("AAudio close: {}", result_text(rc));
        }
        unsafe {
            drop(Box::from_raw(self.state));
        }
    }
}
