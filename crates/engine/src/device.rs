//! Output device discovery and configuration planning.
//!
//! The planning rule is deliberately simple and it is the whole point of a bit-transparent
//! player: **ask the device to run at the file's rate**, and only introduce a sample-rate
//! converter when the device genuinely cannot. A USB DAC connected to a Mac or a Linux box
//! will normally take 44.1/48/88.2/96/176.4/192/384 kHz, so a 96/24 FLAC leaves the machine at
//! 96 kHz with no resampling anywhere in the path.
//!
//! When a device cannot do the file's rate, the *choice of fallback rate* is still a sound-quality
//! decision, so it is made explicitly here rather than inherited from whatever the OS happened to
//! set as default. See [`best_fallback_rate`].

use std::fmt;

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Host, SampleFormat, StreamConfig, SupportedStreamConfig, SupportedStreamConfigRange};
use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Result};
use crate::model::{BitDepth, Hertz};

/// Frames per device period. ALSA's own default buffer here was 32768 frames (~743 ms at
/// 44.1 kHz): the meters are fed when audio enters ALSA, so the needles ran most of a second ahead
/// of the sound, and a seek kept playing the old position from the device buffer long after the
/// ring had been flushed. cpal sets period = this and buffer = 2 periods, so 1024 gives a ~23 ms
/// period and a ~46 ms buffer at 44.1 kHz - small enough to stay in sync, large enough that the
/// 250 ms read-ahead ring, not the device, absorbs disk jitter.
#[cfg(not(target_os = "android"))]
pub const DEVICE_PERIOD_FRAMES: u32 = 1024;

/// Android's AAudio path runs through AudioFlinger and is scheduled by a shared system, not by a
/// dedicated DAC callback. With 1024 frames (~21 ms at 48 kHz, two periods ~43 ms) a Redmi
/// underran continuously even on 44.1/16 FLAC, and the worst late callback was 85 ms. 4096 frames
/// gives ~85 ms per period and ~170 ms of buffer: still far below the 250 ms read-ahead ring, and
/// enough to stop the mixer from starving while a debug build decodes.
#[cfg(target_os = "android")]
pub const DEVICE_PERIOD_FRAMES: u32 = 4096;

/// A device as the UI sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub host: String,
    pub manufacturer: String,
    pub rates: Vec<Hertz>,
    pub channels: Vec<u16>,
    pub formats: Vec<String>,
    pub is_default: bool,
}

/// What the engine decided to run the device at.
#[derive(Clone, Debug)]
pub struct Plan {
    pub device_id: String,
    pub device_name: String,
    pub config: StreamConfig,
    pub sample_format: SampleFormat,
    /// Device-side rate (== `config.sample_rate.0`).
    pub rate: Hertz,
    pub channels: u16,
    /// Source rate we were asked to play; `Some(other)` means a resampler is required.
    pub source_rate: Hertz,
    pub needs_resample: bool,
    pub bits: BitDepth,
    /// Android only: the device granted an exclusive MMAP stream at exactly this rate, so the
    /// player may take the direct AAudio path instead of cpal's shared mixer. Always `false`
    /// everywhere else - the exclusive path is an upgrade, never a requirement.
    pub exclusive: bool,
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} @ {} Hz/{} ch ({})",
            self.device_name, self.rate, self.channels, self.sample_format
        )
    }
}

/// The standard audiophile rate set inside a device's continuous `[min, max]` range.
///
/// cpal reports a *range*, not a list, and a range like 44100..=192000 is not literally every
/// integer between them: the driver accepts the usual rates. Enumerating the known set is what
/// lets the UI offer 88.2/96/192 and lets `plan` pick a sane fallback.
fn rates_in(min: Hertz, max: Hertz) -> Vec<Hertz> {
    const KNOWN: [Hertz; 15] = [
        8000, 11025, 16000, 22050, 32000, 44100, 48000, 88200, 96000, 176400, 192000, 352800,
        384000, 705600, 768000,
    ];
    let mut v: Vec<Hertz> = KNOWN
        .into_iter()
        .filter(|r| *r >= min && *r <= max)
        .collect();
    if !v.contains(&max) {
        v.push(max);
    }
    if !v.contains(&min) {
        v.insert(0, min);
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// The rate to run at when the device cannot do the source rate.
///
/// Order of preference, and why each step is where it is:
///
/// 1. the largest candidate that divides the source exactly. `192 kHz -> 96 kHz` and
///    `176.4 kHz -> 88.2 kHz` are integer decimations: the polyphase filter runs at L:M = 1:2 with
///    two phases, which is both cheaper and cleaner than anything fractional.
/// 2. otherwise the largest candidate in the same clock family (44.1 kHz multiples or 48 kHz
///    multiples). Crossing families is what produces ratios like 147:80; staying inside one keeps
///    the ratio small even when it is not an integer.
/// 3. otherwise the largest candidate at or below the source, because down-sampling only discards
///    information while up-sampling invents some.
/// 4. otherwise the smallest available rate (the source is above everything the device can do).
///
/// An earlier draft skipped all of this and used the host's default configuration, which on a
/// machine idling at 44.1 kHz turned every 192 kHz FLAC into a 640:147 resample.
#[cfg_attr(target_os = "android", allow(dead_code))] // Android never matches the source rate
fn best_fallback_rate(candidates: &[Hertz], source: Hertz) -> Option<Hertz> {
    fn family(r: Hertz) -> Hertz {
        if r.is_multiple_of(44100) {
            44100
        } else if r.is_multiple_of(48000) {
            48000
        } else {
            0
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let mut below: Vec<Hertz> = candidates
        .iter()
        .copied()
        .filter(|r| *r > 0 && *r <= source)
        .collect();
    below.sort_unstable();
    below.dedup();

    // 1. exact integer decimation, largest first
    if let Some(r) = below
        .iter()
        .copied()
        .rev()
        .find(|r| source.is_multiple_of(*r))
    {
        return Some(r);
    }
    // 2. same clock family, largest first
    let sf = family(source);
    if sf != 0 {
        if let Some(r) = below.iter().copied().rev().find(|r| family(*r) == sf) {
            return Some(r);
        }
    }
    // 3. largest rate that still does not require upsampling
    if let Some(r) = below.pop() {
        return Some(r);
    }
    // 4. the source is below everything: take the least bad (lowest) rate
    candidates.iter().copied().min()
}

fn fmt_name(sf: SampleFormat) -> String {
    match sf {
        SampleFormat::F32 => "F32".to_string(),
        SampleFormat::F64 => "F64".to_string(),
        SampleFormat::I8 => "S8".to_string(),
        SampleFormat::I16 => "S16".to_string(),
        SampleFormat::I32 => "S32".to_string(),
        SampleFormat::U8 => "U8".to_string(),
        SampleFormat::I64 => "S64".to_string(),
        other => format!("{other:?}"),
    }
}

/// Formats the deck can actually hand to `build_output_stream`. Keep this in sync with the match
/// in [`crate::player::build_stream`]: a format that is planned but not armed turns into a
/// "sample format … is not supported by the deck" error at `load_reel`, i.e. the album never plays.
/// WASAPI endpoints on Windows do advertise F64, so it has to be a real endpoint, not a ranking
/// quirk that happens to lose on machines with an F32 config as well.
pub fn is_supported_output_format(sf: SampleFormat) -> bool {
    matches!(
        sf,
        SampleFormat::F32
            | SampleFormat::F64
            | SampleFormat::I16
            | SampleFormat::I32
            | SampleFormat::I64
    )
}

/// Preferred sample-format order: float first (native on CoreAudio and on WASAPI shared mode),
/// then the widest integer the device offers, so 24-bit material reaches a 32-bit container
/// without being squashed into 16 bits.
/// Order the sample formats by how much of the source they can carry without loss.
///
/// f32 is first because the engine's internal representation is f32 and every integer width up to
/// 24 bits maps into it exactly, so an f32 endpoint costs nothing. f64 costs no precision either —
/// every f32 is exactly representable in f64 — but doubles the bytes crossing the bus, so it sits
/// behind the integer widths the deck can drive. 32-bit integer is before f64 because it is a
/// native endpoint for 24-bit material; widths the deck cannot arm at all are last and are filtered
/// out before scoring.
fn prefer_format(sf: SampleFormat) -> u8 {
    match sf {
        SampleFormat::F32 => 0,
        SampleFormat::I32 => 1,
        SampleFormat::I16 => 2,
        SampleFormat::I64 => 3,
        SampleFormat::F64 => 4,
        _ => 9,
    }
}

/// Fallback when no advertised range can carry the source rate: prefer the device's own default,
/// but never plan a format `build_stream` cannot arm. Some Windows endpoints report a default
/// config in a format outside the deck's set while still offering a usable one in their ranges.
///
/// Prefers a config whose channel count matches `source_channels`: falling back to a mono default
/// on a stereo source makes the whole album play through one channel (and the meters show one side),
/// which is worse than a rate or format compromise.
fn usable_default_config(
    device: &cpal::Device,
    cfgs: &[SupportedStreamConfigRange],
    source_channels: u16,
) -> Result<SupportedStreamConfig> {
    let score = |c2: &SupportedStreamConfig| -> u16 {
        let ch = if c2.channels() == source_channels {
            0
        } else {
            100
        };
        ch + prefer_format(c2.sample_format()) as u16
    };
    if let Ok(cfg) = device.default_output_config() {
        if is_supported_output_format(cfg.sample_format()) {
            // The host's default is a strong hint, but not when it silently drops to mono for a
            // stereo source and a stereo config exists in the same device's ranges.
            let def = score(&cfg);
            if def == 0 {
                return Ok(cfg);
            }
            let mut best = (def, cfg);
            for c in cfgs {
                if !is_supported_output_format(c.sample_format()) {
                    continue;
                }
                let Some(c2) = c.try_with_sample_rate(c.min_sample_rate()) else {
                    continue;
                };
                let rank = score(&c2);
                if rank < best.0 {
                    best = (rank, c2);
                }
            }
            return Ok(best.1);
        }
    }
    let mut best: Option<(u16, SupportedStreamConfig)> = None;
    for c in cfgs {
        if !is_supported_output_format(c.sample_format()) {
            continue;
        }
        let Some(c2) = c.try_with_sample_rate(c.min_sample_rate()) else {
            continue;
        };
        let rank = score(&c2);
        if best.as_ref().is_none_or(|(b, _)| rank < *b) {
            best = Some((rank, c2));
        }
    }
    best.map(|(_, c)| c).ok_or_else(|| {
        EngineError::Device("no output config in a supported sample format".to_string())
    })
}

pub struct Devices {
    host: Host,
    pub list: Vec<DeviceInfo>,
    /// Id of the host's default output device, when there is one. The deck shows this as the
    /// pre-selected entry and uses it to decide whether an explicit choice is needed at all.
    pub default_id: Option<String>,
}

fn describe_device(d: &cpal::Device, host_name: &str, default_id: Option<&str>) -> DeviceInfo {
    let id = d.id().map(|i| i.to_string()).unwrap_or_default();
    let desc = d.description().ok();
    let name = desc
        .as_ref()
        .map(|x| x.name().to_string())
        .or_else(|| d.description().err().map(|_| "device".to_string()))
        .unwrap_or_else(|| "device".to_string());
    let manufacturer = desc
        .as_ref()
        .and_then(|x| x.manufacturer())
        .unwrap_or("")
        .to_string();
    let mut rates = Vec::new();
    let mut chans = Vec::new();
    let mut fmts = Vec::new();
    if let Ok(cfgs) = d.supported_output_configs() {
        for c in cfgs {
            let min = c.min_sample_rate();
            let max = c.max_sample_rate();
            for r in rates_in(min, max) {
                rates.push(r);
            }
            chans.push(c.channels());
            let f = fmt_name(c.sample_format());
            if !fmts.contains(&f) {
                fmts.push(f);
            }
        }
    }
    rates.sort_unstable();
    rates.dedup();
    chans.sort_unstable();
    chans.dedup();
    // Compare against *this* device's id before it moves into the struct. The first draft
    // of this line looked back at `list.last()`, which both panicked on the very first
    // device and marked the wrong entry as default for every device after it.
    let is_default = default_id == Some(id.as_str());
    DeviceInfo {
        id,
        name,
        host: host_name.to_string(),
        manufacturer,
        rates,
        channels: chans,
        formats: fmts,
        is_default,
    }
}

impl Devices {
    /// Enumerate every output device visible to the default host.
    pub fn scan() -> Result<Devices> {
        let host = cpal::default_host();
        let host_name = host.id().to_string();
        let devices = host
            .output_devices()
            .map_err(|e| EngineError::Device(format!("enumerate: {e}")))?;
        let default = host.default_output_device();
        let default_id = default
            .as_ref()
            .and_then(|d| d.id().ok())
            .map(|i| i.to_string());

        let mut list: Vec<DeviceInfo> = devices
            .map(|d| describe_device(&d, &host_name, default_id.as_deref()))
            .collect();
        // If the host's default device is a virtual endpoint not returned by `output_devices()`,
        // insert it so `is_default` is present and the player does not fall back to list[0].
        if let Some(def) = default.as_ref() {
            if !list.iter().any(|d| d.is_default) {
                let mut info = describe_device(def, &host_name, default_id.as_deref());
                info.is_default = true;
                list.insert(0, info);
            }
        }
        Ok(Devices {
            host,
            list,
            default_id,
        })
    }

    pub fn default_device(&self) -> Option<cpal::Device> {
        self.host.default_output_device()
    }

    pub fn device_by_id(&self, id: &str) -> Option<cpal::Device> {
        if id.is_empty() {
            return self.default_device();
        }
        // Resolve the id against the device list, never against "whatever is default now". The
        // default output can move while the deck runs (taking hog mode on it makes macOS reroute
        // the system default elsewhere), and following it would silently open a different DAC
        // than the one the plan, the hog request and the UI all name.
        self.host
            .output_devices()
            .ok()
            .and_then(|mut it| it.find(|d| d.id().map(|i| i.to_string()).as_deref() == Ok(id)))
            .or_else(|| self.default_device())
    }

    /// The device's supported output configurations, retried while the card is busy.
    ///
    /// cpal asks a device what it supports by opening it, and on Linux that open can meet
    /// EBUSY: the previous holder of the card — our own stream a moment ago, or the system
    /// mixer in front of the hardware (PipeWire keeps the card open until it notices we left)
    /// — is still letting go. cpal's own guidance for DeviceBusy is to retry after a short
    /// delay; a bounded backoff turns a mid-play device switch into a wait of a few hundred
    /// milliseconds instead of a dead deck. Worst case here is about three seconds, and it is
    /// only ever spent on a switch the user just asked for.
    fn output_configs(device: &cpal::Device) -> Result<Vec<SupportedStreamConfigRange>> {
        let mut delay = std::time::Duration::from_millis(25);
        loop {
            match device.supported_output_configs() {
                Ok(c) => return Ok(c.collect()),
                Err(e) => {
                    if e.kind() != cpal::ErrorKind::DeviceBusy
                        || delay > std::time::Duration::from_millis(1600)
                    {
                        return Err(EngineError::Device(format!("configs: {e}")));
                    }
                    std::thread::sleep(delay);
                    delay *= 2;
                }
            }
        }
    }

    /// Pick the configuration that plays `source_rate`/`source_channels` with as little
    /// interference as possible.
    ///
    /// Preference order:
    /// 1. exactly the source rate, exactly the source channel count, float container
    /// 2. exactly the source rate, 2 channels
    /// 3. the device default rate (a resampler will be inserted)
    pub fn plan(
        &self,
        device_id: &str,
        source_rate: Hertz,
        source_channels: u16,
        bits: BitDepth,
    ) -> Result<Plan> {
        let device = self
            .device_by_id(device_id)
            .or_else(|| self.default_device())
            .ok_or(EngineError::NoDevice)?;

        let desc_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "output".into());
        let id = device.id().map(|i| i.to_string()).unwrap_or_default();

        // M1: the exclusive MMAP path, when this device grants it. The probe asks AAudio for
        // EXCLUSIVE + LOW_LATENCY at the source rate and reads back what was actually granted;
        // only a readback that passes every gate becomes an exclusive plan. Any refusal - or
        // any device that cannot grant it (most cannot; see docs/BITPERFECT_ANDROID.md) - falls
        // through to the scored path below, unchanged.
        #[cfg(target_os = "android")]
        {
            let wire = match bits {
                BitDepth::S16 => crate::model::WireFormat::Int16,
                _ => crate::model::WireFormat::Float,
            };
            let probe = crate::aaudio::probe(source_rate, source_channels, wire);
            if probe.grants_exclusive(source_rate, source_channels, wire) {
                return Ok(exclusive_plan(
                    id,
                    desc_name,
                    source_rate,
                    source_channels,
                    bits,
                ));
            }
        }

        let cfgs: Vec<SupportedStreamConfigRange> = Self::output_configs(&device)?;

        // Every supported range is turned into a concrete candidate configuration, then the
        // candidates are compared. Scoring the *range* alone (as an earlier draft did) is wrong
        // because a device usually publishes several ranges: on this machine the built-in output
        // offers 44.1..=96 kHz, and picking whichever range came first produced 44.1 kHz for a
        // 192 kHz file when 96 kHz — an exact 2:1 — was sitting in the same device's list.
        let mut cands: Vec<(u64, SupportedStreamConfig, bool)> = Vec::new();
        for c in cfgs.iter() {
            if !is_supported_output_format(c.sample_format()) {
                continue;
            }
            let min = c.min_sample_rate();
            let max = c.max_sample_rate();
            // Android's AAudio is a mixer on top of AudioFlinger. Its advertised range is not a
            // promise that the hardware clock follows the requested rate: a Redmi accepted
            // 192 kHz for a 192 kHz FLAC and then ran the clock at 48 kHz, which plays the file
            // in slow motion. Pin the stream to the device's own default rate and let the
            // resampler do the conversion; a bit-perfect path is not available through AAudio.
            #[cfg(target_os = "android")]
            let (rate, exact) = {
                let desired = device
                    .default_output_config()
                    .map(|d| d.sample_rate())
                    .unwrap_or(48_000);
                // Clamping would pick a range's minimum (96/192 kHz) and the scorer prefers high
                // rates, undoing this decision. A range that cannot carry the device rate is not
                // a candidate.
                if desired < min || desired > max {
                    continue;
                }
                (desired, desired == source_rate)
            };
            #[cfg(not(target_os = "android"))]
            let (rate, exact) = if source_rate >= min && source_rate <= max {
                (source_rate, true)
            } else {
                match best_fallback_rate(&rates_in(min, max), source_rate) {
                    Some(r) => (r, false),
                    None => continue,
                }
            };
            let c2 = match (*c).try_with_sample_rate(rate) {
                Some(c2) => c2,
                None => continue,
            };
            // Lower score wins: native rate first, then the source's channel count, then the
            // highest rate (a smaller resampling ratio is always the better compromise), then the
            // sample format that can carry the source exactly.
            let ch_rank: u64 = if c2.channels() == source_channels {
                0
            } else {
                1000
            };
            let rate_rank: u64 = if exact { 0 } else { 100 };
            let high: u64 = (source_rate.max(c2.sample_rate()) - c2.sample_rate()) as u64;
            let score =
                rate_rank * 100_000 + ch_rank + high + prefer_format(c2.sample_format()) as u64;
            cands.push((score, c2, exact));
        }
        cands.sort_by_key(|(s, _, _)| *s);
        let chosen: SupportedStreamConfig = match cands.into_iter().next() {
            Some((_, c, _)) => c,
            None => usable_default_config(&device, &cfgs, source_channels)?,
        };
        #[cfg(target_os = "android")]
        log::info!(
            "android plan: device default {:?} Hz, chosen {} Hz/{} ch",
            device.default_output_config().map(|c| c.sample_rate()),
            chosen.sample_rate(),
            chosen.channels()
        );
        let plan = make_plan(&device, id, desc_name, &chosen, source_rate, bits);
        Ok(plan)
    }

    /// The rate the device's clock is actually running at right now. On macOS this reads the HAL
    /// device's nominal sample rate, on Windows the audio engine's shared-mode format. `None` when
    /// the backend will not say.
    pub fn current_rate(&self, device_id: &str) -> Option<Hertz> {
        // ALSA's default output config is a *request* ("what would open if no rate were given"),
        // not a readback of the clock the stream we just opened is running at. On PipeWire it is
        // simply the graph's current rate, so a 44.1 kHz plan gets "corrected" to 48 kHz even
        // though the stream was accepted at 44.1 kHz and is playing at the right pitch. Let the
        // plan stand: ALSA either opens the requested rate or resamples internally, and a device
        // that cannot open it fails in build_stream instead of detuning playback.
        if self.host.id().to_string().eq_ignore_ascii_case("alsa") {
            return None;
        }
        let device = self
            .device_by_id(device_id)
            .or_else(|| self.default_device())?;
        let cfg = device.default_output_config().ok()?;
        let r = cfg.sample_rate();
        if r >= 8_000 {
            Some(r)
        } else {
            None
        }
    }

    /// A plan pinned to `rate` — used when the hardware's own clock disagrees with whatever the
    /// scorer would have chosen. Whatever is playing has to be built for the rate the DAC actually
    /// runs at; nothing else about the choice matters as much.
    pub fn plan_pinned(
        &self,
        device_id: &str,
        rate: Hertz,
        source_rate: Hertz,
        source_channels: u16,
        bits: BitDepth,
    ) -> Result<Plan> {
        let device = self
            .device_by_id(device_id)
            .or_else(|| self.default_device())
            .ok_or(EngineError::NoDevice)?;
        let desc_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "output".into());
        let id = device.id().map(|i| i.to_string()).unwrap_or_default();

        // `rate` here is the measured hardware clock, which is exactly what Android gets wrong
        // when it advertises a range it cannot run. Keep it; do not replace it with the device's
        // advertised default.

        // Prefer a supported configuration that can carry the pinned rate with the source's channel
        // count. Rank formats as well as channels: taking the first range used to pick F64 on a
        // Windows endpoint that also offered F32, and the deck then refused to arm the stream.
        let mut pick: Option<(u64, SupportedStreamConfig)> = None;
        let mut any: Option<(u64, SupportedStreamConfig)> = None;
        let ranges: Vec<SupportedStreamConfigRange> =
            Self::output_configs(&device).unwrap_or_default();
        for c in ranges.iter() {
            if !is_supported_output_format(c.sample_format()) {
                continue;
            }
            let ranked = |c2: SupportedStreamConfig| {
                let ch = if c2.channels() == source_channels {
                    0
                } else {
                    1000
                };
                ch + prefer_format(c2.sample_format()) as u64
            };
            if let Some(c2) = c.try_with_sample_rate(rate) {
                let score = ranked(c2);
                if pick.as_ref().is_none_or(|(best, _)| score < *best) {
                    pick = Some((score, c2));
                }
            } else if let Some(c2) = c.try_with_sample_rate(c.min_sample_rate()) {
                let score = ranked(c2);
                if any.as_ref().is_none_or(|(best, _)| score < *best) {
                    any = Some((score, c2));
                }
            }
        }
        let chosen = match pick.or(any) {
            Some((_, c)) => c,
            None => usable_default_config(&device, &ranges, source_channels)?,
        };
        let mut plan = make_plan(&device, id, desc_name, &chosen, source_rate, bits);
        plan.config.sample_rate = rate;
        plan.rate = rate;
        plan.needs_resample = rate != source_rate;
        Ok(plan)
    }
}

/// A plan for the exclusive AAudio path: the source rate, carried natively, no resampler. The
/// cpal `config` here is a formality - the exclusive stream is built by [`crate::aaudio`], not
/// by cpal - but it must describe the same reality for anything that reads the plan.
#[cfg(target_os = "android")]
fn exclusive_plan(
    device_id: String,
    device_name: String,
    rate: Hertz,
    channels: u16,
    bits: BitDepth,
) -> Plan {
    // M0's finding: on the devices that grant MMAP, a FLOAT stream is still processed as
    // PCM16 inside the MMAP path, so an S16 source must be carried natively as Int16 to stay
    // bit-identical. Anything wider rides F32, which carries 16/20/24-bit integers exactly.
    let sample_format = match bits {
        BitDepth::S16 => SampleFormat::I16,
        _ => SampleFormat::F32,
    };
    Plan {
        device_id,
        device_name,
        config: StreamConfig {
            channels: channels.max(1),
            sample_rate: rate,
            buffer_size: cpal::BufferSize::Fixed(DEVICE_PERIOD_FRAMES),
        },
        sample_format,
        rate,
        channels: channels.max(1),
        source_rate: rate,
        needs_resample: false,
        bits,
        exclusive: true,
    }
}

/// Assemble a plan from the configuration that won. Lives in one place so a pinned plan and a
/// scored plan cannot drift apart.
fn make_plan(
    device: &cpal::Device,
    device_id: String,
    device_name: String,
    chosen: &SupportedStreamConfig,
    source_rate: Hertz,
    bits: BitDepth,
) -> Plan {
    let _ = device;
    let cfg = chosen.config();
    let rate = chosen.sample_rate();
    Plan {
        device_id,
        device_name,
        config: StreamConfig {
            channels: if chosen.channels() >= 1 {
                cfg.channels
            } else {
                2
            },
            sample_rate: cfg.sample_rate,
            buffer_size: cpal::BufferSize::Fixed(DEVICE_PERIOD_FRAMES),
        },
        sample_format: chosen.sample_format(),
        rate,
        channels: cfg.channels,
        source_rate,
        needs_resample: rate != source_rate,
        bits,
        exclusive: false,
    }
}

/// Sample width the plan can carry without rounding, given a source bit depth.
pub fn carries_losslessly(plan: &Plan, bits: BitDepth) -> bool {
    match plan.sample_format {
        // f32 holds every 16/20/24 bit integer exactly; f64 widens that f32 exactly.
        SampleFormat::F32 | SampleFormat::F64 => bits.is_f32_exact(),
        SampleFormat::I32 | SampleFormat::I64 => true,
        SampleFormat::I16 => matches!(bits, BitDepth::S16),
        _ => false,
    }
}

impl Devices {
    /// A device set with nothing in it, used when the host refuses to enumerate at all.
    pub fn empty() -> Devices {
        Devices {
            host: cpal::default_host(),
            list: Vec::new(),
            #[allow(dead_code)]
            default_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_enumeration_stays_inside_the_range() {
        let v = rates_in(44100, 96000);
        assert!(
            v.contains(&44100) && v.contains(&48000) && v.contains(&88200) && v.contains(&96000)
        );
        assert!(!v.contains(&192000), "192k is outside 44.1-96k: {v:?}");
        assert_eq!(rates_in(48000, 48000), vec![48000]);
        assert!(rates_in(8000, 768000).contains(&768000));
    }

    #[test]
    fn fallback_never_upsamples_when_it_can_downsample() {
        // Built-in Output measured on this machine: 44.1/48/96 available, source 192 kHz.
        assert_eq!(
            best_fallback_rate(&[44100, 48000, 96000], 192000),
            Some(96000)
        );
        // 88.2 material on a 44.1/48/96 device: 44.1 kHz is an exact 2:1, 48 kHz is not.
        assert_eq!(
            best_fallback_rate(&[44100, 48000, 96000], 88200),
            Some(44100)
        );
        // a source below everything the device can do must take the lowest, not the default
        assert_eq!(best_fallback_rate(&[48000, 96000], 44100), Some(48000));
        assert_eq!(best_fallback_rate(&[], 44100), None);
    }

    #[test]
    fn exact_ratio_beats_close_ratio() {
        // 176.4 kHz: 96 kHz is the *nearest* rate at or below, but 88.2 kHz is an exact 2:1 and
        // stays in the 44.1 clock family. Ratio quality has to outrank closeness.
        assert_eq!(
            best_fallback_rate(&[44100, 88200, 96000], 176400),
            Some(88200)
        );
        assert_eq!(
            best_fallback_rate(&[44100, 48000, 96000], 192000),
            Some(96000)
        );
        // 96 kHz source on a 44.1-only device: no divisor, no shared family, so take the largest
        // rate that does not require upsampling.
        assert_eq!(best_fallback_rate(&[44100, 88200], 96000), Some(88200));
    }

    #[test]
    fn cross_family_source_still_picks_a_real_rate() {
        assert_eq!(best_fallback_rate(&[32000, 44100], 48000), Some(44100));
        assert_eq!(best_fallback_rate(&[48000], 44100), Some(48000));
    }

    #[test]
    fn f64_is_a_real_endpoint_but_loses_to_f32() {
        // The Windows CI runner reports F64 on its virtual endpoint. It must be planned *and*
        // armed by the player instead of producing "sample format F64 is not supported".
        assert!(is_supported_output_format(SampleFormat::F64));
        assert!(prefer_format(SampleFormat::F32) < prefer_format(SampleFormat::F64));
        assert!(prefer_format(SampleFormat::F64) < 9);
        for bad in [
            SampleFormat::I8,
            SampleFormat::U8,
            SampleFormat::U16,
            SampleFormat::I24,
            SampleFormat::DsdU8,
        ] {
            assert!(
                !is_supported_output_format(bad),
                "{bad:?} must not be planned"
            );
        }
    }

    #[test]
    fn f64_endpoint_keeps_the_bit_perfect_reading() {
        let plan = Plan {
            device_id: String::new(),
            device_name: "virtual".to_string(),
            config: StreamConfig {
                channels: 2,
                sample_rate: 48_000,
                buffer_size: cpal::BufferSize::Fixed(DEVICE_PERIOD_FRAMES),
            },
            sample_format: SampleFormat::F64,
            rate: 48_000,
            channels: 2,
            source_rate: 48_000,
            needs_resample: false,
            bits: BitDepth::S24,
            exclusive: false,
        };
        assert!(carries_losslessly(&plan, BitDepth::S24));
        assert!(carries_losslessly(&plan, BitDepth::S16));
    }
}
