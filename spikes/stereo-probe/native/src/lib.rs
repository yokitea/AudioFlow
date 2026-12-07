//! Minimal cpal/AAudio stereo probe, hosted by a Kotlin Activity so that
//! ndk_context has a real JavaVM + Context.
//!
//! Modes: 0 = L-only 440 Hz, 1 = R-only 440 Hz, 2 = L 440 / R 880 Hz.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, StreamConfig};
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::JObject;
use jni::sys::jint;
use jni::EnvUnowned;
use log::{error, info};

static INIT: OnceLock<()> = OnceLock::new();

#[derive(Default)]
struct Meter {
    frames: u64,
    sum_l: f64,
    sum_r: f64,
    peak_l: f32,
    peak_r: f32,
    callbacks: u64,
    first_sizes: Vec<usize>,
}

#[derive(Default)]
struct Phase {
    l: f64,
    r: f64,
}

fn init_logging_once() {
    let _ = android_logger::init_once(
        android_logger::Config::default()
            .with_tag("AFProbe")
            .with_max_level(log::LevelFilter::Info),
    );
}

/// Called from Kotlin with an Activity/Context as `context`.
#[no_mangle]
pub extern "C" fn Java_app_audioflow_probe_Probe_start<'caller>(
    mut unowned_env: EnvUnowned<'caller>,
    _class: JObject<'caller>,
    context: JObject<'caller>,
    mode: jint,
) {
    init_logging_once();

    if !(0..=2).contains(&mode) {
        error!("bad mode {mode}");
        return;
    }

    let need_init = INIT.set(()).is_ok();
    let outcome = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        if need_init {
            let vm = env.get_java_vm()?;
            let global = env.new_global_ref(&context)?;
            // SAFETY: JavaVM pointer and global Context ref stay valid for process life.
            unsafe {
                ndk_context::initialize_android_context(
                    vm.get_raw().cast::<c_void>(),
                    global.into_raw().cast::<c_void>(),
                )
            };
            info!("ndk_context initialized");
        } else {
            info!("ndk_context already initialized; reusing it");
        }
        Ok(())
    });
    let _: () = outcome.resolve::<ThrowRuntimeExAndDefault>();
    // Clear any pending JNI exception so the JVM does not kill the thread on detach.
    let _ = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        Ok(())
    });

    std::thread::spawn(move || {
        if let Err(e) = run_probe(mode as u8) {
            error!("probe mode {mode} failed: {e}");
        }
    });
}

fn run_probe(mode: u8) -> Result<(), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_string())?;
    let desc = device
        .description()
        .map_err(|e| format!("device description: {e}"))?;
    info!("device: {desc:?}");
    match device.default_output_config() {
        Ok(c) => info!(
            "default config: {}ch / {}Hz / {:?}",
            c.channels(),
            c.sample_rate(),
            c.sample_format()
        ),
        Err(e) => info!("default config unavailable: {e}"),
    }

    let mut last_err = String::new();
    for format in [SampleFormat::F32, SampleFormat::I16] {
        let cfg = StreamConfig {
            channels: 2,
            sample_rate: 48_000,
            buffer_size: BufferSize::Fixed(1024),
        };
        let meter = Arc::new(Mutex::new(Meter::default()));
        let phase = Arc::new(Mutex::new(Phase::default()));
        let result = match format {
            SampleFormat::F32 => build_and_run::<f32>(
                &device, cfg, mode, format, meter.clone(), phase,
            ),
            SampleFormat::I16 => build_and_run::<i16>(
                &device, cfg, mode, format, meter.clone(), phase,
            ),
            _ => unreachable!(),
        };
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e;
                info!("format {format:?} failed, trying next");
            }
        }
    }
    Err(format!("all formats failed: {last_err}"))
}

fn build_and_run<T>(
    device: &cpal::Device,
    cfg: StreamConfig,
    mode: u8,
    format: SampleFormat,
    meter: Arc<Mutex<Meter>>,
    phase: Arc<Mutex<Phase>>,
) -> Result<(), String>
where
    T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static,
{
    let meter_cb = meter.clone();
    let phase_cb = phase.clone();
    let stream = device
        .build_output_stream(
            cfg,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                fill_samples(data, mode, &meter_cb, &phase_cb);
            },
            |e| error!("stream error: {e}"),
            None,
        )
        .map_err(|e| format!("build_output_stream({format:?}): {e}"))?;

    // AAudio host's Stream does not expose config(); infer channels from the
    // first callback buffer sizes (frames * channels) logged by METER.
    info!(
        "STREAM mode={mode} format={format:?} requested=2ch/48000/fixed1024"
    );

    stream.play().map_err(|e| format!("play: {e}"))?;
    std::thread::sleep(Duration::from_secs(3));
    drop(stream);

    let m = meter.lock().map_err(|e| e.to_string())?;
    info!(
        "METER mode={mode} callbacks={} frames={} rms_l={:.6} rms_r={:.6} peak_l={:.6} peak_r={:.6} first_sizes={:?}",
        m.callbacks,
        m.frames,
        (m.sum_l / m.frames.max(1) as f64).sqrt(),
        (m.sum_r / m.frames.max(1) as f64).sqrt(),
        m.peak_l,
        m.peak_r,
        m.first_sizes
    );
    Ok(())
}

fn fill_samples<T>(
    data: &mut [T],
    mode: u8,
    meter: &Arc<Mutex<Meter>>,
    phase: &Arc<Mutex<Phase>>,
) where
    T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static,
{
    let channels = 2usize;
    let frames = data.len() / channels;
    let mut ph = phase.lock().unwrap();
    let mut m = meter.lock().unwrap();
    if m.callbacks < 4 {
        m.first_sizes.push(data.len());
    }
    m.callbacks += 1;
    m.frames += frames as u64;

    for frame in 0..frames {
        let l = if mode == 1 {
            0.0
        } else {
            sine(440.0, 48_000.0, &mut ph.l) * 0.25
        };
        let r = if mode == 0 {
            0.0
        } else {
            sine(if mode == 2 { 880.0 } else { 440.0 }, 48_000.0, &mut ph.r) * 0.25
        };
        let base = frame * channels;
        data[base] = T::from_sample(l);
        data[base + 1] = T::from_sample(r);
        m.sum_l += (l as f64) * (l as f64);
        m.sum_r += (r as f64) * (r as f64);
        m.peak_l = m.peak_l.max(l.abs());
        m.peak_r = m.peak_r.max(r.abs());
    }
}

fn sine(freq: f64, sample_rate: f64, phase: &mut f64) -> f32 {
    let v = (*phase).sin() as f32;
    *phase += 2.0 * std::f64::consts::PI * freq / sample_rate;
    if *phase >= 2.0 * std::f64::consts::PI {
        *phase -= 2.0 * std::f64::consts::PI;
    }
    v
}
