//! Core value types shared across the AudioFlow engine.
//!
//! Design note (fidelity): the engine works in `f32` internally. That is *lossless* for
//! integer PCM up to 24 bit, because every value in `[-2^23, 2^23 - 1]` is exactly
//! representable in an IEEE-754 binary32 significand (24 bits). 32-bit integer sources
//! are handled through the `raw` passthrough path so they never round-trip through `f32`.

use serde::{Deserialize, Serialize};

/// Bucket edges in microseconds, shared by the callback-lateness and IO-duration histograms.
/// Bucket 0 is `<= 2 ms`, the last one is `> 250 ms`.
pub const TIME_BUCKETS_US: [u64; 7] = [2_000, 5_000, 10_000, 20_000, 50_000, 100_000, 250_000];
pub const TIME_BUCKETS: usize = TIME_BUCKETS_US.len() + 1;

/// A sample rate in hertz.
pub type Hertz = u32;
/// A sample-accurate position, counted in frames (1 frame = 1 sample per channel).
pub type FramePos = u64;
/// Number of audio channels.
pub type Channels = u16;

/// Sample format as delivered by the decoder, used to decide whether a bit-exact
/// passthrough to the device is possible.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BitDepth {
    /// 16 bit integer source (CD, most FLAC rips).
    S16,
    /// 20 bit integer source.
    S20,
    /// 24 bit integer source (hi-res FLAC / DXD).
    S24,
    /// 32 bit integer source.
    S32,
    /// 32 bit float source.
    F32,
    /// 1-bit DSD, at the DSD bit rate. Not a PCM word length.
    Dsd,
    /// Could not be determined.
    #[default]
    Unknown,
}

impl BitDepth {
    pub fn label(self) -> &'static str {
        match self {
            BitDepth::S16 => "16",
            BitDepth::S20 => "20",
            BitDepth::S24 => "24",
            BitDepth::S32 => "32",
            BitDepth::F32 => "32f",
            BitDepth::Dsd => "DSD",
            BitDepth::Unknown => "??",
        }
    }

    /// True when this format survives an f32 round-trip without any rounding at all.
    pub fn is_f32_exact(self) -> bool {
        matches!(
            self,
            BitDepth::S16 | BitDepth::S20 | BitDepth::S24 | BitDepth::F32
        )
    }
}

/// A lossless/lossy container the engine knows how to read.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Codec {
    Flac,
    Pcm, // WAV / AIFF / CAF
    Alac,
    #[default]
    Other,
    Mp3,
    Aac,
    Vorbis,
    Opus,
    /// DSD, converted to PCM on the fly. Never bit-transparent: the conversion is filtering.
    Dsd,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Codec::Flac => "FLAC",
            Codec::Pcm => "PCM",
            Codec::Alac => "ALAC",
            Codec::Mp3 => "MP3",
            Codec::Aac => "AAC",
            Codec::Vorbis => "VORBIS",
            Codec::Dsd => "DSD",
            Codec::Opus => "OPUS",
            Codec::Other => "??",
        }
    }

    /// Lossy codecs need encoder-delay trimming for true gapless behaviour.
    pub fn is_lossy(self) -> bool {
        matches!(self, Codec::Mp3 | Codec::Aac | Codec::Vorbis | Codec::Opus)
    }
}

/// A frame window inside a single file. Only ever set for a track carved out of an image by a CUE
/// sheet; `None` means the whole file, with the container's gapless trimming applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRange {
    pub start: u64,
    pub end: u64,
}

impl FrameRange {
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }
}

/// Metadata for one playable file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TrackInfo {
    pub path: String,
    pub index: u32,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u32>,
    pub genre: String,
    pub codec: Codec,
    pub bit_depth: BitDepth,
    pub sample_rate: Hertz,
    pub channels: Channels,
    /// Playable duration after encoder delay/padding has been trimmed, in seconds.
    pub duration_secs: f64,
    /// Playable duration in frames. This is the number that drives gapless accounting.
    pub duration_frames: FramePos,
    /// Encoder delay frames reported by the container (informational).
    pub encoder_delay: u32,
    /// Encoder padding frames reported by the container (informational).
    pub encoder_padding: u32,
    /// Frames to take from the file. `None` reads the whole file.
    pub range: Option<FrameRange>,
    /// For a DSD file, the bit rate (2 822 400 for DSD64). `None` means the file is PCM, and
    /// `sample_rate` is then the file's real rate. For DSD, `sample_rate` is the rate the
    /// decimator leaves behind (bit rate / 8), which is what the rest of the pipeline resamples.
    pub dsd_rate: Option<Hertz>,
    /// True when the container guarantees an exact sample count (FLAC / WAV / AIFF / ALAC).
    pub frame_count_exact: bool,
}

impl TrackInfo {
    /// True when the source is DSD and went through the decimator. The `sample_rate` field is
    /// then the decimator's output rate, not the file's bit rate.
    pub fn is_dsd(&self) -> bool {
        self.dsd_rate.is_some()
    }

    /// Short name for the tape-deck display.
    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            self.title.clone()
        } else {
            std::path::Path::new(&self.path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.clone())
        }
    }
}

/// What the transport is doing right now.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Transport {
    #[default]
    Stopped,
    Playing,
    Paused,
    /// Fast wind toward another position (seek in progress).
    Seeking,
    Eof,
}

/// Everything the UI needs to draw one frame of the deck.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeckState {
    pub transport: Transport,
    pub track_index: usize,
    // Frames come in two clocks, and mixing them is how a seek ends up in the wrong place:
    //   device frames - what the DAC pulls: album_position_frames, album_frames_total,
    //                    track_frames_total, latency_frames, ring_fill_frames;
    //   source frames - what the file holds: track_position_frames, and the per-track totals in
    //                    Reel::tracks (TrackInfo::duration_frames).
    // Convert with `pipeline::frames_at(frames, from_rate, to_rate)`; `device_rate` is the
    // "to" side and `pipeline.source_rate` the "from" side.
    /// Album position on the output clock (device frames).
    pub album_position_frames: FramePos,
    /// Track position on the file clock (source frames).
    pub track_position_frames: FramePos,
    /// Output device rate. Named for what it is: this was `reel_rate`, which read as the file's
    /// rate and produced seeks computed in the wrong clock.
    pub device_rate: Hertz,
    pub channels: Channels,
    /// Album length on the output clock (device frames).
    pub album_frames_total: FramePos,
    /// Track length on the output clock (device frames); the file's own length is
    /// `TrackInfo::duration_frames`.
    pub track_frames_total: FramePos,
    pub elapsed_secs: f64,
    pub track_elapsed_secs: f64,
    pub duration_secs: f64,
    /// Ring buffer fill in frames (a.k.a. how much audio is already queued).
    pub lookahead_frames: u64,
    /// Output latency in frames (delay line + ring + device buffer).
    pub latency_frames: u64,
    pub pipeline: PipelineFacts,
    /// Device frames replaced by silence since playback started, because the ring ran dry.
    pub underrun_frames: FramePos,
    /// The rate the output device's own clock reports, when it will say. Different from the feed
    /// rate means the DAC and the pipeline disagree about time, which is a pitch error.
    pub device_clock_hz: Hertz,
    /// Ring depth at the last callback, in device frames.
    pub ring_fill_frames: u32,
    /// Exclusive access to the output device is actually held - CoreAudio hog mode on macOS,
    /// WASAPI exclusive mode on Windows. The deck lights EXCL from this reading, not from what
    /// the listener asked for: a busy device refuses the request.
    #[serde(default)]
    pub exclusive: bool,
    /// Why exclusive access was requested but refused, if it was. Playback continues in shared
    /// mode; the deck shows this instead of pretending the device is exclusive.
    #[serde(default)]
    pub exclusive_error: Option<String>,
    /// Callbacks that arrived late against their own period: the OS stopped scheduling the audio
    /// thread. Distinct from `underrun_frames`, which counts silence the stream itself wrote.
    pub cb_late: u32,
    pub cb_late_max_us: u64,
    /// File reads that outlasted the ring, i.e. storage that stalled and was heard as silence.
    pub read_slow: u32,
    pub read_slow_max_us: u64,
    /// Callback lateness distribution, bucketed by `TIME_BUCKETS_US`, cumulative for this reel.
    pub cb_hist: [u32; TIME_BUCKETS],
    /// Audio callbacks observed since this reel was loaded. Gives the buckets a denominator.
    pub cb_total: u64,
    /// File IO duration distribution on the same bucket edges.
    pub io_hist: [u32; TIME_BUCKETS],
}

/// Facts about which processing stages the signal actually passed through. This is what
/// lights the "BIT-PERFECT" lamp on the deck.
#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize)]
pub struct PipelineFacts {
    pub resampled: bool,
    /// The trim moved, so samples were multiplied before the guard.
    pub gain_applied: bool,
    /// The listening volume moved. Separate from `gain_applied` because the deck must not blame
    /// the trim for a knob the listener turned.
    #[serde(default)]
    pub volume_applied: bool,
    pub limiter_engaged: bool,
    pub channel_adapted: bool,
    /// Set when the device is running at the source rate with no DSP active.
    pub bit_perfect: bool,
    pub source_rate: Hertz,
    pub device_rate: Hertz,
    pub source_bits: BitDepth,
    /// True when the source is DSD. The decimation is filtering, so `bit_perfect` cannot hold.
    pub dsd: bool,
}

/// Live metering values, one set per channel plus aggregate flags.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Meters {
    /// Slow VU response (approx. 300 ms integration), dBFS relative to alignment level.
    pub vu_l: f32,
    pub vu_r: f32,
    /// Fast programme-meter response, dBFS.
    pub ppm_l: f32,
    pub ppm_r: f32,
    /// Decaying sample-peak hold, dBFS.
    pub peak_l: f32,
    pub peak_r: f32,
    /// Inter-sample ("true") peak estimate, dBTP.
    pub true_peak_l: f32,
    pub true_peak_r: f32,
    /// Instantaneous absolute peak of the most recent block, dBFS.
    pub block_peak_l: f32,
    pub block_peak_r: f32,
    /// Gain reduction of the limiter in dB (<= 0).
    pub gain_reduction_db: f32,
    /// True if any sample in the recent window reached the ceiling.
    pub over: bool,
    /// Total clipped samples avoided since playback started.
    pub caught_peaks: u64,
}

/// User-facing engine configuration.
///
/// `#[serde(default)]` on the container (not per field) keeps a preference file written by an older
/// build readable: any field this build knows and that file does not simply takes its default.
#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    /// Master trim in dB. 0.0 keeps the stream untouched.
    pub trim_db: f32,
    /// Listening volume in dB. 0.0 is unity; the knob only attenuates, so it can never push a
    /// master past the guard's ceiling. Applied with the trim, before the guard, so the ceiling
    /// protects the level that is actually sent.
    pub volume_db: f32,
    /// Enable the true-peak safety limiter.
    pub limiter_enabled: bool,
    /// Limiter ceiling in dBTP (e.g. -1.0).
    pub ceiling_dbtp: f32,
    /// Limiter lookahead in milliseconds (2..10 is the useful range).
    pub lookahead_ms: f32,
    /// Limiter release time in milliseconds.
    pub release_ms: f32,
    /// Meter reference: 0 dB VU alignment level in dBFS (classical +4 or +8 dBu rigs).
    pub vu_reference_db: f32,
    /// Target ring-buffer depth in milliseconds before the producer is throttled.
    pub buffer_ms: u32,
    /// Take exclusive access to the output device: CoreAudio hog mode on macOS, WASAPI
    /// exclusive mode on Windows. The ALSA equivalent is choosing a `hw:` device, which is
    /// a device choice rather than a flag. A refusal never fails playback - the deck falls
    /// back to shared mode and `DeckState.exclusive_error` says why.
    pub exclusive: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            trim_db: 0.0,
            volume_db: 0.0,
            limiter_enabled: true,
            ceiling_dbtp: -1.0,
            lookahead_ms: 3.0,
            release_ms: 120.0,
            vu_reference_db: 0.0,
            buffer_ms: 250,
            exclusive: false,
        }
    }
}

impl EngineConfig {
    /// True when nothing in the config can alter sample values.
    pub fn is_passive(&self) -> bool {
        self.trim_db.abs() < 1e-6 && self.volume_db.abs() < 1e-6 && !self.limiter_enabled
    }

    /// Clamp every numeric field into the range this engine can actually honour.
    ///
    /// Applied at every door — the UI command, the preference file — so a hand-edited or stale
    /// config cannot turn a knob into a boost, a NaN trim into a silent deck, or a ceiling above
    /// full scale. Values that are not finite fall back to the field's default rather than being
    /// clamped to an edge, because `clamp(NaN)` would silently pick one.
    pub fn sanitize(mut self) -> Self {
        let d = EngineConfig::default();
        self.trim_db = clamp_finite(self.trim_db, VOLUME_MIN_DB, TRIM_MAX_DB, d.trim_db);
        self.volume_db = volume_db_clamped(self.volume_db);
        self.ceiling_dbtp = clamp_finite(self.ceiling_dbtp, CEILING_MIN_DBTP, 0.0, d.ceiling_dbtp);
        self.lookahead_ms = clamp_finite(self.lookahead_ms, 0.5, 50.0, d.lookahead_ms);
        self.release_ms = clamp_finite(self.release_ms, 1.0, 5_000.0, d.release_ms);
        self.vu_reference_db = clamp_finite(self.vu_reference_db, -24.0, 24.0, d.vu_reference_db);
        self.buffer_ms = self.buffer_ms.clamp(BUFFER_MIN_MS, BUFFER_MAX_MS);
        self
    }
}

/// Highest master trim the engine honours. Beyond this a "trim" is a boost, and the true-peak
/// guard would be absorbing a mistake instead of catching a peak.
pub const TRIM_MAX_DB: f32 = 24.0;
/// Lowest limiter ceiling accepted. A ceiling near full scale leaves the guard nothing to hold.
pub const CEILING_MIN_DBTP: f32 = -24.0;
/// Ring target bounds. Below the minimum a 192 kHz stream cannot hold one device period; above the
/// maximum the deck adds latency a listener hears as a slow transport button.
pub const BUFFER_MIN_MS: u32 = 20;
pub const BUFFER_MAX_MS: u32 = 2_000;

fn clamp_finite(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// Lowest volume the knob reaches. -60 dB is silence for every practical purpose and keeps the
/// readout a number instead of "-inf".
pub const VOLUME_MIN_DB: f32 = -60.0;

/// Volume as the deck is allowed to set it: attenuation only, floored at `VOLUME_MIN_DB`.
///
/// Boosting is refused on purpose. A knob that can go above unity makes the true-peak guard's
/// ceiling a claim about the stream rather than about the DAC, and the guard already spent its
/// headroom on the source.
pub fn volume_db_clamped(db: f32) -> f32 {
    if db.is_finite() {
        db.clamp(VOLUME_MIN_DB, 0.0)
    } else {
        0.0
    }
}

/// Linear gain from decibels.
#[inline]
pub fn db_to_lin(db: f32) -> f32 {
    db.mul_add(std::f32::consts::LN_10 / 20.0, 0.0).exp()
}

/// The level `lin_to_db` bottoms out at: below the smallest non-zero value an f32-exact 24-bit
/// sample can carry, so a silent block reads as one number instead of "-inf".
pub const FLOOR_DB: f32 = -144.0;

/// Decibels from a linear amplitude (floored at `FLOOR_DB`).
#[inline]
pub fn lin_to_db(lin: f32) -> f32 {
    if lin <= 1.0 / (1u64 << 24) as f32 {
        FLOOR_DB
    } else {
        20.0 * lin.log10()
    }
}
