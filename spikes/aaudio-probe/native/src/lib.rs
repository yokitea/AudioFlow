//! AAudio bit-perfect probe (M0 of docs/BITPERFECT_PLAN.md).
//!
//! Direct FFI into libaaudio.so instead of cpal, because cpal never asks for
//! a sharing mode and therefore cannot answer the questions this probe exists
//! to answer. For every (sample rate, sharing mode, performance mode) combo it
//!
//!  1. opens a 2-channel stream (float preferred, int16 fallback),
//!  2. reads back what the system actually granted (sharing, performance,
//!     rate, format, device id, burst, buffer capacity, xruns),
//!  3. plays a 4 s 440 Hz tone and compares the callback clock against wall
//!     clock to catch "slow motion" paths,
//!  4. logs an OPEN line and a PLAY line under logcat tag `AFProbe`.
//!
//! Symbols newer than API 26 — getHardwareSampleRate/Format/ChannelCount
//! (API 34) and isMMapUsed (API 36) — are resolved with dlsym so the probe
//! still loads on minSdk 31 devices; anything missing logs UNAVAILABLE.

use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use jni::objects::JObject;
use jni::sys::jint;
use jni::EnvUnowned;
use log::{error, info};

// ---------------------------------------------------------------- constants
// Mirrored from NDK aaudio/AAudio.h; every aaudio_*_t is int32_t.

type AAudioResult = i32;
type AAudioFormat = i32;
type AAudioSharing = i32;
type AAudioPerf = i32;
type AAudioState = i32;

const AAUDIO_OK: AAudioResult = 0;
const AAUDIO_FORMAT_PCM_I16: AAudioFormat = 1;
const AAUDIO_FORMAT_PCM_FLOAT: AAudioFormat = 2;
const AAUDIO_SHARING_MODE_EXCLUSIVE: AAudioSharing = 0;
const AAUDIO_SHARING_MODE_SHARED: AAudioSharing = 1;
const AAUDIO_PERFORMANCE_MODE_NONE: AAudioPerf = 10;
const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: AAudioPerf = 12;
const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;

// Opaque handles; the header only ever passes pointers around.
type AAudioStreamBuilder = c_void;
type AAudioStream = c_void;

// ------------------------------------------------------- core API-26 FFI

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> AAudioResult;
    fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, sample_rate: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channel_count: i32);
    fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: AAudioFormat);
    fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, sharing: AAudioSharing);
    fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, perf: AAudioPerf);
    fn AAudioStreamBuilder_setDataCallback(
        builder: *mut AAudioStreamBuilder,
        callback: Option<unsafe extern "C" fn(*mut AAudioStream, *mut c_void, *mut c_void, i32) -> i32>,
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
    fn AAudioStream_getFramesPerDataCallback(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getXRunCount(stream: *mut AAudioStream) -> i32;
    fn AAudioStream_getState(stream: *mut AAudioStream) -> AAudioState;
    fn AAudio_convertResultToText(result: AAudioResult) -> *const c_char;
}

// ------------------------------------------- dlsym for newer-than-API-26

type GetHardwareSampleRate = unsafe extern "C" fn(*mut AAudioStream) -> i32;
type GetHardwareFormat = unsafe extern "C" fn(*mut AAudioStream) -> i32;
type GetHardwareChannelCount = unsafe extern "C" fn(*mut AAudioStream) -> i32;
type IsMMapUsed = unsafe extern "C" fn(*mut AAudioStream) -> bool;

struct OptionalApi {
    hw_rate: Option<GetHardwareSampleRate>,
    hw_format: Option<GetHardwareFormat>,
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

/// libaaudio.so is already mapped (we link against it); dlopen just attaches
/// to it and dlsym picks up symbols the NDK headers gate by API level.
unsafe fn resolve_optional() -> OptionalApi {
    let lib = libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW);
    if lib.is_null() {
        error!("dlopen(libaaudio.so) failed; hardware getters unavailable");
        return OptionalApi {
            hw_rate: None,
            hw_format: None,
            hw_channels: None,
            is_mmap: None,
        };
    }
    OptionalApi {
        hw_rate: dlsym_fn!(lib, c"AAudioStream_getHardwareSampleRate", GetHardwareSampleRate),
        hw_format: dlsym_fn!(lib, c"AAudioStream_getHardwareFormat", GetHardwareFormat),
        hw_channels: dlsym_fn!(lib, c"AAudioStream_getHardwareChannelCount", GetHardwareChannelCount),
        is_mmap: dlsym_fn!(lib, c"AAudioStream_isMMapUsed", IsMMapUsed),
    }
}

// ------------------------------------------------------------ tone source

const TONE_HZ: f64 = 440.0;
const TONE_AMP: f32 = 0.25;

struct ToneState {
    /// Format actually granted by the system (float or int16).
    format: AAudioFormat,
    /// Sample rate actually granted (the phase step depends on it).
    rate: f64,
    /// Sine phase; only touched from the AAudio callback thread.
    phase: Cell<f64>,
    frames: AtomicU64,
    callbacks: AtomicU64,
}

unsafe extern "C" fn tone_callback(
    _stream: *mut AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> i32 {
    // SAFETY: user_data points at the ToneState owned by the probe thread,
    // which stays alive until after AAudioStream_close returns.
    let state = unsafe { &*(user_data as *const ToneState) };
    let n = num_frames as usize;
    let step = std::f64::consts::TAU * TONE_HZ / state.rate;
    let mut phase = state.phase.get();

    match state.format {
        AAUDIO_FORMAT_PCM_FLOAT => {
            // SAFETY: audio_data points at n frames * 2 channels of f32.
            let buf = unsafe { std::slice::from_raw_parts_mut(audio_data.cast::<f32>(), n * 2) };
            for f in 0..n {
                let v = (phase.sin() * f64::from(TONE_AMP)) as f32;
                buf[2 * f] = v;
                buf[2 * f + 1] = v; // same sine on L and R
                phase += step;
                if phase >= std::f64::consts::TAU {
                    phase -= std::f64::consts::TAU;
                }
            }
        }
        AAUDIO_FORMAT_PCM_I16 => {
            // SAFETY: audio_data points at n frames * 2 channels of i16.
            let buf = unsafe { std::slice::from_raw_parts_mut(audio_data.cast::<i16>(), n * 2) };
            for f in 0..n {
                let v = (phase.sin() * f64::from(TONE_AMP)) as f32;
                let scaled = (v * 32767.0).round() as i32;
                buf[2 * f] = scaled.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                buf[2 * f + 1] = buf[2 * f];
                phase += step;
                if phase >= std::f64::consts::TAU {
                    phase -= std::f64::consts::TAU;
                }
            }
        }
        other => {
            error!("unexpected granted format {other}; aborting stream");
            return 1; // AAUDIO_CALLBACK_RESULT_STOP
        }
    }

    state.phase.set(phase);
    state.frames.fetch_add(n as u64, Ordering::Relaxed);
    state.callbacks.fetch_add(1, Ordering::Relaxed);
    AAUDIO_CALLBACK_RESULT_CONTINUE
}

// ------------------------------------------------------------- probe combos

#[derive(Clone, Copy)]
struct Combo {
    label: &'static str,
    /// None = leave the builder at its default (the system decides).
    sharing: Option<AAudioSharing>,
    perf: Option<AAudioPerf>,
}

const COMBOS: &[Combo] = &[
    Combo { label: "default", sharing: None, perf: None },
    Combo { label: "exclusive", sharing: Some(AAUDIO_SHARING_MODE_EXCLUSIVE), perf: None },
    Combo { label: "low_latency", sharing: None, perf: Some(AAUDIO_PERFORMANCE_MODE_LOW_LATENCY) },
    Combo { label: "exclusive+low_latency", sharing: Some(AAUDIO_SHARING_MODE_EXCLUSIVE), perf: Some(AAUDIO_PERFORMANCE_MODE_LOW_LATENCY) },
];

const RATES: &[i32] = &[44_100, 48_000, 96_000, 192_000];

const PLAY_SECS: Duration = Duration::from_secs(4);

// ------------------------------------------------------------- name helpers

fn fmt_name(f: AAudioFormat) -> &'static str {
    match f {
        AAUDIO_FORMAT_PCM_I16 => "int16",
        AAUDIO_FORMAT_PCM_FLOAT => "float",
        _ => "other",
    }
}

fn sharing_name(s: AAudioSharing) -> &'static str {
    match s {
        AAUDIO_SHARING_MODE_EXCLUSIVE => "EXCLUSIVE",
        AAUDIO_SHARING_MODE_SHARED => "SHARED",
        _ => "?",
    }
}

fn perf_name(p: AAudioPerf) -> &'static str {
    match p {
        AAUDIO_PERFORMANCE_MODE_NONE => "NONE",
        11 => "POWER_SAVING",
        AAUDIO_PERFORMANCE_MODE_LOW_LATENCY => "LOW_LATENCY",
        13 => "POWER_SAVING_OFFLOADED",
        _ => "?",
    }
}

fn state_name(s: AAudioState) -> &'static str {
    match s {
        0 => "UNINITIALIZED",
        1 => "UNKNOWN",
        2 => "OPEN",
        3 => "STARTING",
        4 => "STARTED",
        5 => "PAUSING",
        6 => "PAUSED",
        7 => "FLUSHING",
        8 => "FLUSHED",
        9 => "STOPPING",
        10 => "STOPPED",
        11 => "CLOSING",
        12 => "CLOSED",
        13 => "DISCONNECTED",
        _ => "?",
    }
}

fn result_text(r: AAudioResult) -> String {
    if r == AAUDIO_OK {
        return "OK".to_string();
    }
    // SAFETY: the pointer returned by AAudio_convertResultToText is static.
    unsafe { CStr::from_ptr(AAudio_convertResultToText(r)).to_string_lossy().into_owned() }
}

// --------------------------------------------------------------- one combo

fn run_combo(rate: i32, combo: Combo, opt: &OptionalApi) {
    let mut builder: *mut AAudioStreamBuilder = std::ptr::null_mut();
    unsafe {
        let r = AAudio_createStreamBuilder(&mut builder);
        if r != AAUDIO_OK {
            info!("OPEN rate={rate} combo={} builder_err={}", combo.label, result_text(r));
            return;
        }

        // Try float first; int16 as fallback (log both attempts when both fail).
        let mut stream: *mut AAudioStream = std::ptr::null_mut();
        let mut errs: Vec<(AAudioFormat, AAudioResult)> = Vec::new();
        let mut state: Option<Box<ToneState>> = None;
        for fmt in [AAUDIO_FORMAT_PCM_FLOAT, AAUDIO_FORMAT_PCM_I16] {
            AAudioStreamBuilder_setFormat(builder, fmt);
            AAudioStreamBuilder_setChannelCount(builder, 2);
            AAudioStreamBuilder_setSampleRate(builder, rate);
            if let Some(s) = combo.sharing {
                AAudioStreamBuilder_setSharingMode(builder, s);
            }
            if let Some(p) = combo.perf {
                AAudioStreamBuilder_setPerformanceMode(builder, p);
            }
            let mut st = Box::new(ToneState {
                format: fmt,
                rate: f64::from(rate),
                phase: Cell::new(0.0),
                frames: AtomicU64::new(0),
                callbacks: AtomicU64::new(0),
            });
            let st_ptr = &mut *st as *mut ToneState as *mut c_void;
            AAudioStreamBuilder_setDataCallback(builder, Some(tone_callback), st_ptr);
            let open_err = AAudioStreamBuilder_openStream(builder, &mut stream);
            errs.push((fmt, open_err));
            if open_err == AAUDIO_OK {
                state = Some(st);
                break;
            }
        }

        if stream.is_null() || state.is_none() {
            let parts: Vec<String> = errs
                .iter()
                .map(|(f, e)| format!("fmt={} err={}", fmt_name(*f), result_text(*e)))
                .collect();
            info!(
                "OPEN rate={rate} combo={} FAILED {}",
                combo.label,
                parts.join(" | ")
            );
            let _ = AAudioStreamBuilder_delete(builder);
            return;
        }

        // Read back everything the system actually granted.
        let actual_sharing = AAudioStream_getSharingMode(stream);
        let actual_perf = AAudioStream_getPerformanceMode(stream);
        let stream_rate = AAudioStream_getSampleRate(stream);
        let actual_fmt = AAudioStream_getFormat(stream);
        let channels = AAudioStream_getChannelCount(stream);
        let device_id = AAudioStream_getDeviceId(stream);
        let burst = AAudioStream_getFramesPerBurst(stream);
        let capacity = AAudioStream_getBufferCapacityInFrames(stream);
        let cb_frames = AAudioStream_getFramesPerDataCallback(stream);
        let (hw_rate, hw_fmt, hw_ch, mmap) = (
            opt.hw_rate.map(|f| f(stream)),
            opt.hw_format.map(|f| f(stream)),
            opt.hw_channels.map(|f| f(stream)),
            opt.is_mmap.map(|f| f(stream)),
        );

        info!(
            "OPEN rate={rate} combo={} OK fmt={} ch={} stream={} hw={} hwfmt={} hwch={} sharing={} perf={} dev={} burst={} cap={} cb={} state={}",
            combo.label,
            fmt_name(actual_fmt),
            channels,
            stream_rate,
            fmt_or_unavail(hw_rate.map(|v| v.to_string())),
            fmt_or_unavail(hw_fmt.map(|v| v.to_string())),
            fmt_or_unavail(hw_ch.map(|v| v.to_string())),
            sharing_name(actual_sharing),
            perf_name(actual_perf),
            device_id,
            burst,
            capacity,
            if cb_frames <= 0 { "unspecified".to_string() } else { cb_frames.to_string() },
            state_name(AAudioStream_getState(stream)),
        );
        if let Some(m) = mmap {
            info!("  combo={} isMMapUsed={}", combo.label, m);
        } else {
            info!("  combo={} isMMapUsed=UNAVAILABLE (needs API 36)", combo.label);
        }

        // The granted format may differ from what we asked for.
        let st = state.as_mut().unwrap();
        st.format = actual_fmt;
        st.rate = f64::from(stream_rate);

        // 4 s tone; measure the callback clock against wall clock.
        let start_result = AAudioStream_requestStart(stream);
        if start_result != AAUDIO_OK {
            info!(
                "PLAY rate={rate} combo={} START-FAILED err={}",
                combo.label,
                result_text(start_result)
            );
            let _ = AAudioStream_close(stream);
            return;
        }

        let t0 = Instant::now();
        std::thread::sleep(PLAY_SECS / 2);
        let f1 = st.frames.load(Ordering::Relaxed);
        std::thread::sleep(PLAY_SECS - PLAY_SECS / 2);
        let f2 = st.frames.load(Ordering::Relaxed);
        let wall = t0.elapsed().as_secs_f64();
        let stop_result = AAudioStream_requestStop(stream);
        let xruns = AAudioStream_getXRunCount(stream);
        let state_after = AAudioStream_getState(stream);
        let close_result = AAudioStream_close(stream);
        drop(state);

        let eff = f2 as f64 / wall;
        let span = (f2 - f1) as f64 / (wall - PLAY_SECS.as_secs_f64() / 2.0).max(0.5);
        let slow_motion = span < f64::from(stream_rate) * 0.9;
        // Candidate = exclusive + requested rate granted + hardware agrees
        // (unknown hardware counts as "not disproven").
        let candidate =
            actual_sharing == AAUDIO_SHARING_MODE_EXCLUSIVE
                && stream_rate == rate
                && hw_rate.map_or(true, |h| h == stream_rate);

        info!(
            "PLAY rate={rate} combo={} frames={f2} wall={wall:.3}s eff={:.1}Hz span={:.1}Hz xrun={} stop={} close={} state_after={} slow_motion={} bitperfect_candidate={}",
            combo.label,
            eff,
            span,
            xruns,
            result_text(stop_result),
            result_text(close_result),
            state_name(state_after),
            if slow_motion { "YES" } else { "no" },
            if candidate { "YES" } else { "NO" },
        );
        let _ = AAudioStreamBuilder_delete(builder);
    }
}

fn fmt_or_unavail(v: Option<String>) -> String {
    v.unwrap_or_else(|| "UNAVAILABLE".to_string())
}

// -------------------------------------------------------------- full matrix

static BUSY: AtomicBool = AtomicBool::new(false);

fn run(rate_filter: i32, mode: i32) {
    if BUSY.swap(true, Ordering::SeqCst) {
        info!("probe already running; ignoring this request");
        return;
    }

    let rates: Vec<i32> = if rate_filter <= 0 {
        RATES.to_vec()
    } else {
        vec![rate_filter]
    };
    let combos: Vec<Combo> = if !(0..=3).contains(&mode) {
        COMBOS.to_vec()
    } else {
        vec![COMBOS[mode as usize]]
    };

    info!(
        "matrix start: rates={rates:?} combos={}",
        combos.iter().map(|c| c.label).collect::<Vec<_>>().join(",")
    );

    // SAFETY: single probe thread owns `opt` and every stream opened in it.
    let opt = unsafe { resolve_optional() };
    info!(
        "optional api: hw_rate={} hw_format={} hw_channels={} isMMapUsed={}",
        fmt_or_unavail(opt.hw_rate.map(|_| "present".to_string())),
        fmt_or_unavail(opt.hw_format.map(|_| "present".to_string())),
        fmt_or_unavail(opt.hw_channels.map(|_| "present".to_string())),
        fmt_or_unavail(opt.is_mmap.map(|_| "present".to_string())),
    );

    for &r in &rates {
        for c in &combos {
            run_combo(r, *c, &opt);
        }
    }

    info!("matrix done");
    BUSY.store(false, Ordering::SeqCst);
}

// --------------------------------------------------------------- JNI entry

fn init_logging_once() {
    let _ = android_logger::init_once(
        android_logger::Config::default()
            .with_tag("AFProbe")
            .with_max_level(log::LevelFilter::Info),
    );
}

/// Called from Kotlin. rate: 0 = all rates; mode: 0..3 single combo,
/// anything else = all combos. Results go to logcat tag AFProbe.
#[no_mangle]
pub extern "C" fn Java_app_audioflow_aaprobe_Probe_start<'caller>(
    _unowned_env: EnvUnowned<'caller>,
    _class: JObject<'caller>,
    rate: jint,
    mode: jint,
) {
    init_logging_once();
    std::thread::spawn(move || run(rate, mode));
}
