//! Streaming, gapless-aware PCM source built on Symphonia.
//!
//! Symphonia's decoder is created with `AudioDecoderOptions { gapless: true }` (the default),
//! which trims encoder delay and encoder padding *inside* the decoder. For lossless formats
//! (FLAC, WAV, AIFF, ALAC) trimming is a no-op because those codecs add no delay, so the frames
//! we emit are bit-for-bit the frames that were stored on disk. That distinction is what lets a
//! continuous album join track 6 into track 7 with no gap, no overlap and no crossfade.

use std::collections::VecDeque;
use std::path::Path;

use symphonia::core::audio::sample::SampleFormat;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{TimeBase, Timestamp};

/// How many consecutive read/decode failures one `read_frames` call tolerates before reporting the
/// file unusable. Long enough to ride out a transient on a spinning USB drive, short enough that a
/// dead source cannot park the feed thread while the deck pretends to be playing.
const STUCK_READ_LIMIT: u32 = 600;

/// The two error kinds symphonia uses for "this source is not giving me data" — as opposed to
/// `ResetRequired`, which is a recoverable codec resync and is handled by resetting.
fn is_stuck_error(e: &Error) -> bool {
    matches!(e, Error::IoError(_) | Error::DecodeError(_))
}

use crate::error::{EngineError, Result};
use crate::model::{BitDepth, Codec, Hertz};

/// Technical description of a decodable file, established without decoding audio.
#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub codec: Codec,
    pub bit_depth: BitDepth,
    pub sample_rate: Hertz,
    pub channels: usize,
    /// Playable frames after delay/padding trimming. 0 when unknown.
    pub frames: u64,
    pub encoder_delay: u32,
    pub encoder_padding: u32,
    pub time_base: TimeBase,
}

fn codec_from_name(name: &str) -> Codec {
    let n = name.to_ascii_lowercase();
    if n.contains("flac") {
        Codec::Flac
    } else if n.contains("alac") {
        Codec::Alac
    } else if n.contains("vorbis") {
        Codec::Vorbis
    } else if n.contains("opus") {
        Codec::Opus
    } else if n.contains("mp1") || n.contains("mp2") || n.contains("mp3") || n.contains("mpa") {
        Codec::Mp3
    } else if n.contains("aac") {
        Codec::Aac
    } else if n.contains("pcm") || n.contains("wav") || n.contains("aiff") || n.contains("riff") {
        Codec::Pcm
    } else {
        Codec::Other
    }
}

fn bit_depth_from(fmt: Option<SampleFormat>, bits: Option<u32>) -> BitDepth {
    use BitDepth::*;
    match fmt {
        Some(SampleFormat::U8) | Some(SampleFormat::S8) => S16,
        Some(SampleFormat::U16) | Some(SampleFormat::S16) => S16,
        Some(SampleFormat::U24) | Some(SampleFormat::S24) => match bits {
            Some(16) => S16,
            Some(20) => S20,
            _ => S24,
        },
        Some(SampleFormat::U32) | Some(SampleFormat::S32) => match bits {
            Some(24) => S24,
            Some(20) => S20,
            Some(16) => S16,
            _ => S32,
        },
        Some(SampleFormat::F32) | Some(SampleFormat::F64) => F32,
        _ => match bits {
            Some(8) | Some(16) => S16,
            Some(20) => S20,
            Some(24) => S24,
            Some(32) => S32,
            _ => Unknown,
        },
    }
}

/// A platform reader dressed as a symphonia `MediaSource`.
///
/// The engine's opener returns `Read + Seek` (a file on desktop, a detached file descriptor on
/// Android). Symphonia additionally wants to know whether the source is seekable and how long it
/// is; both are answered once, at open time, so the probe and the WAV/AIFF readers can use the
/// length instead of guessing from the first packet.
struct OpenedSource {
    inner: Box<dyn crate::source::ReadSeek>,
    len: Option<u64>,
}

impl OpenedSource {
    fn new(path: &str) -> Result<OpenedSource> {
        use std::io::{Seek, SeekFrom};
        let mut inner = crate::source::open(path)?;
        let len = match inner.seek(SeekFrom::End(0)) {
            Ok(n) => {
                inner
                    .seek(SeekFrom::Start(0))
                    .map_err(|e| EngineError::Io(format!("{path}: {e}")))?;
                Some(n)
            }
            // A provider that hands out a pipe is playable from the start but not seekable, and
            // every part of this engine (rewind, CUE windows, track seek) assumes it can seek.
            Err(_) => None,
        };
        Ok(OpenedSource { inner, len })
    }
}

impl std::io::Read for OpenedSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl std::io::Seek for OpenedSource {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl MediaSource for OpenedSource {
    fn is_seekable(&self) -> bool {
        self.len.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

/// A live sequential source of interleaved `f32` frames for exactly one file.
///
/// The type keeps a small carry queue so callers may request any frame count they like while the
/// underlying decoder hands us whole packets. That keeps the pipeline block sizes independent of
/// the codec's block size, which is required for gapless behaviour.
pub struct FileStream {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    info: SourceInfo,
    /// Absolute file frame of the next frame to emit. Track-local positions are derived from this by
    /// subtracting `region_start`, so one number has one meaning and a CUE window cannot drift it.
    pos: u64,
    carry: VecDeque<f32>,
    eof: bool,
    /// Cached file path so the stream can be rewound by reopening.
    path: std::path::PathBuf,
    /// Absolute file frame that this stream calls frame 0. Non-zero only for a track carved out of
    /// a single-file image by a CUE sheet.
    region_start: u64,
    /// Frames in the region; `None` runs to end of file.
    region_len: Option<u64>,
}

impl FileStream {
    /// Open whatever a `TrackInfo` points at: a whole file, or a CUE window inside one.
    pub fn open_track(t: &crate::model::TrackInfo) -> Result<FileStream> {
        let path = std::path::Path::new(&t.path);
        match t.range {
            Some(r) => Self::open_range(path, r.start, Some(r.len())),
            None => Self::open(path),
        }
    }

    pub fn open(path: &Path) -> Result<FileStream> {
        let info_seed = Self::open_parts(path)?;
        Ok(info_seed)
    }

    /// Open a frame window inside a file, as described by a CUE sheet.
    ///
    /// The window is entered by seeking, and the stream refuses to read past it, so the rest of the
    /// engine sees an ordinary track whose `duration_frames` is the window length. Frame-exactness
    /// is checked rather than assumed: a container that cannot land on the requested frame is an
    /// error, because guessing would shift every subsequent track boundary.
    pub fn open_range(path: &Path, start: u64, len: Option<u64>) -> Result<FileStream> {
        let mut s = Self::open_parts(path)?;
        s.region_start = start;
        s.region_len = len;
        if start > 0 {
            let landed = s.goto(start)?;
            if landed != 0 {
                return Err(EngineError::Seek(format!(
                    "{}: cannot reach image offset {start}",
                    path.display()
                )));
            }
        }
        Ok(s)
    }

    fn open_parts(path: &Path) -> Result<FileStream> {
        // A path on desktop, a content:// URI on Android; either way the platform opener hands
        // back something seekable, which is what symphonia and `rewind` both need.
        let file = OpenedSource::new(&path.to_string_lossy())?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let mut format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| EngineError::Unsupported(format!("{}: {e}", path.display())))?;

        let track = format
            .default_track(TrackType::Audio)
            .cloned()
            .ok_or_else(|| {
                EngineError::Unsupported(format!("{}: no audio track", path.display()))
            })?;

        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .cloned()
            .ok_or_else(|| {
                EngineError::Unsupported(format!("{}: no decodable audio codec", path.display()))
            })?;

        let dec_opts = AudioDecoderOptions::default().gapless(true);
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &dec_opts)
            .map_err(|e| EngineError::Unsupported(format!("{}: decoder: {e}", path.display())))?;

        let codec = codec_from_name(decoder.codec_info().short_name);
        let channels = params
            .channels
            .as_ref()
            .map(|c| c.count())
            .filter(|n| *n > 0)
            .unwrap_or(2);
        let sample_rate = params.sample_rate.unwrap_or(44100);
        let bit_depth = bit_depth_from(params.sample_format, params.bits_per_sample);

        let time_base = track
            .time_base
            .or_else(|| {
                let numer = std::num::NonZeroU32::new(1)?;
                let denom = std::num::NonZeroU32::new(sample_rate)?;
                TimeBase::new(numer, denom).into()
            })
            .unwrap_or_else(|| {
                let numer = std::num::NonZeroU32::new(1).unwrap();
                let denom = std::num::NonZeroU32::new(sample_rate.max(1)).unwrap();
                TimeBase::new(numer, denom)
            });

        // `num_frames` already excludes delay/padding, so it is the true playable length.
        let frames = track.num_frames.unwrap_or(0);

        let info = SourceInfo {
            codec,
            bit_depth,
            sample_rate,
            channels,
            frames,
            encoder_delay: track.delay.unwrap_or(0),
            encoder_padding: track.padding.unwrap_or(0),
            time_base,
        };

        let _ = format.metadata(); // consume queued metadata revisions

        #[allow(clippy::needless_update)]
        Ok(FileStream {
            format,
            decoder,
            track_id: track.id,
            info,
            pos: 0,
            carry: VecDeque::new(),
            eof: false,
            path: path.to_path_buf(),
            region_start: 0,
            region_len: None,
        })
    }

    pub fn info(&self) -> &SourceInfo {
        &self.info
    }
    pub fn channels(&self) -> usize {
        self.info.channels
    }
    pub fn sample_rate(&self) -> Hertz {
        self.info.sample_rate
    }
    pub fn position(&self) -> u64 {
        self.pos - self.region_start
    }
    pub fn is_eof(&self) -> bool {
        self.eof
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Rewind to the start of this stream's region by reopening the container.
    pub fn rewind(&mut self) -> Result<()> {
        let path = self.path.clone();
        let (rs, rl) = (self.region_start, self.region_len);
        let mut fresh = Self::open_parts(&path)?;
        fresh.region_start = rs;
        fresh.region_len = rl;
        if rs > 0 {
            fresh.goto(rs)?;
        }
        *self = fresh;
        Ok(())
    }

    /// Append up to `want_frames` interleaved frames (i.e. `want_frames * channels` floats) to
    /// `out`. Returns the number of *frames* written; `0` means the stream is exhausted.
    pub fn read_frames(&mut self, out: &mut Vec<f32>, want_frames: usize) -> Result<usize> {
        let ch = self.info.channels;
        let mut frames_written = 0usize;
        // A CUE region ends at its own length, however much audio the file holds after it.
        let want_frames = match self.region_len {
            Some(len) => {
                let end = self.region_start + len;
                want_frames.min(end.saturating_sub(self.pos) as usize)
            }
            None => want_frames,
        };
        if want_frames == 0 {
            log::warn!(
                "{}: window exhausted at pos {} (start {:?} len {:?})",
                self.path.display(),
                self.pos,
                self.region_start,
                self.region_len
            );
            self.eof = true;
            return Ok(0);
        }

        // 1. Drain the carry queue, frame by frame so alignment is preserved. Frames leaving this
        // way count exactly like frames straight off the decoder: they are output either way, and a
        // position that ignored them would understate how much of a CUE window is left and hand the
        // caller the next track's audio on top.
        while frames_written < want_frames && self.carry.len() >= ch {
            for _ in 0..ch {
                if let Some(v) = self.carry.pop_front() {
                    out.push(v);
                }
            }
            self.pos += 1;
            frames_written += 1;
        }

        // Symphonia reports a stuck or unreadable source as an error on every call rather than by
        // ending the stream. Looping on it without a bound parks this thread inside the decode call
        // forever: the ring drains, the callback pads silence, and the deck plays nothing while every
        // meter looks alive. Failures are counted, logged, and given a hard limit.
        let mut io_fails = 0u32;

        // 2. Pull whole decoded packets until satisfied or out of data.
        while frames_written < want_frames && !self.eof {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => {
                    log::warn!(
                        "{}: packet stream ended at pos {} ({} frames delivered, region {:?})",
                        self.path.display(),
                        self.pos,
                        frames_written,
                        self.region_len
                    );
                    self.eof = true;
                    break;
                }
                Err(Error::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) if is_stuck_error(&e) => {
                    io_fails += 1;
                    if io_fails == 1 || io_fails.is_multiple_of(200) {
                        log::warn!(
                            "{}: {e} reading packets ({io_fails} consecutive)",
                            self.path.display()
                        );
                    }
                    if io_fails >= STUCK_READ_LIMIT {
                        return Err(EngineError::Decode(format!(
                            "{}: {e} after {io_fails} consecutive reads",
                            self.path.display()
                        )));
                    }
                    continue;
                }
                Err(e) => return Err(EngineError::Decode(e.to_string())),
            };
            io_fails = 0;
            if packet.track_id != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(e) if is_stuck_error(&e) => {
                    io_fails += 1;
                    if io_fails == 1 || io_fails.is_multiple_of(200) {
                        log::warn!(
                            "{}: {e} decoding packets ({io_fails} consecutive)",
                            self.path.display()
                        );
                    }
                    if io_fails >= STUCK_READ_LIMIT {
                        return Err(EngineError::Decode(format!(
                            "{}: {e} after {io_fails} consecutive packet decodes",
                            self.path.display()
                        )));
                    }
                    continue;
                }
                Err(Error::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(EngineError::Decode(e.to_string())),
            };

            let nframes = decoded.frames();
            if nframes == 0 || decoded.is_empty() {
                continue;
            }

            let planes = collect_interleaved(&decoded, ch, nframes);
            let got = planes.len() / ch;
            if got == 0 {
                continue;
            }
            let need = want_frames - frames_written;
            let take = need.min(got);
            let take_samples = take * ch;

            if take == got {
                out.extend_from_slice(&planes);
            } else {
                out.extend_from_slice(&planes[..take_samples]);
                self.crinkle(&planes[take_samples..]);
            }
            frames_written += take;
            self.pos += take as u64;
        }

        Ok(frames_written)
    }

    fn crinkle(&mut self, tail: &[f32]) {
        self.carry.extend(tail.iter().copied());
    }

    /// Move to a track-local frame position.
    ///
    /// Strategy: try a container seek (fast on FLAC/MP3/AAC with seek tables). If the container
    /// cannot seek, or lands further back than `tolerance`, finish the job with an exact linear
    /// skip so the position we report is always sample-accurate.
    pub fn seek_frame(&mut self, target: u64) -> Result<u64> {
        if target == 0 {
            self.rewind()?;
            return Ok(0);
        }
        self.eof = false;
        self.goto(self.region_start + target)
    }

    /// Move to an absolute file frame and report the resulting track-local position.
    ///
    /// Separate from `seek_frame` because the region entry point must not go through `rewind`:
    /// `rewind` restores a region, and calling back into the seek path from there recursed until the
    /// stack gave out.
    fn goto(&mut self, abs: u64) -> Result<u64> {
        let landed;
        let seek_ok = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: Timestamp::new(abs as i64),
                    track_id: self.track_id,
                },
            )
            .map(|s| {
                let t = s.actual_ts.get();
                if t < 0 {
                    0u64
                } else {
                    t as u64
                }
            });

        match seek_ok {
            Ok(frames) => {
                landed = frames;
                self.decoder.reset();
                self.carry.clear();
                self.pos = frames;
            }
            Err(_) => {
                // No seek support: reopen and walk forward from the top of the file.
                let path = self.path.clone();
                let (rs, rl) = (self.region_start, self.region_len);
                let mut fresh = Self::open_parts(&path)?;
                fresh.region_start = rs;
                fresh.region_len = rl;
                *self = fresh;
                landed = rs;
            }
        }

        let remaining = abs.saturating_sub(landed);
        if remaining > 0 {
            let skipped = self.skip_frames(remaining)?;
            debug_assert_eq!(skipped, remaining, "short skip during seek");
        }
        Ok(self.pos - self.region_start)
    }

    /// Discard `n` decoded frames. Returns how many were actually consumed.
    pub fn skip_frames(&mut self, n: u64) -> Result<u64> {
        let mut tmp: Vec<f32> = Vec::with_capacity(4096 * self.info.channels);
        let mut left = n;
        while left > 0 {
            tmp.clear();
            let want = left.min(2048) as usize;
            let got = self.read_frames(&mut tmp, want)?;
            if got == 0 {
                break;
            }
            left -= got as u64;
        }
        Ok(n - left)
    }
}

/// What the pipeline reads: a PCM file, or a DSD file converted to PCM as it goes.
///
/// Both arms expose the same handful of methods because the pipeline must not care which it has —
/// gapless accounting and the ring are the same maths either way. The DSD arm reports the rate the
/// CIC leaves behind (`dsd_rate / 8`), so the polyphase resampler sees an ordinary hi-res PCM stream.
pub enum Source {
    Pcm(FileStream),
    Dsd(Box<crate::dsd::PcmStream>),
}

impl Source {
    pub fn open(t: &crate::model::TrackInfo) -> Result<Self> {
        let path = std::path::Path::new(&t.path);
        // A DSD file whose header we cannot read is not retried as PCM: that would hand the pipeline
        // garbage that looks like a decoded file.
        if crate::dsd::looks_like_dsd(path) {
            return Ok(Source::Dsd(Box::new(crate::dsd::PcmStream::open(path)?)));
        }
        FileStream::open_track(t).map(Source::Pcm)
    }

    pub fn read_frames(&mut self, out: &mut Vec<f32>, want: usize) -> Result<usize> {
        match self {
            Source::Pcm(s) => s.read_frames(out, want),
            Source::Dsd(s) => s.read_frames(out, want),
        }
    }
    pub fn position(&self) -> u64 {
        match self {
            Source::Pcm(s) => s.position(),
            Source::Dsd(s) => s.position(),
        }
    }
    pub fn seek_frame(&mut self, f: u64) -> Result<u64> {
        match self {
            Source::Pcm(s) => s.seek_frame(f),
            Source::Dsd(s) => s.seek_frame(f),
        }
    }
    pub fn sample_rate(&self) -> Hertz {
        match self {
            Source::Pcm(s) => s.sample_rate(),
            Source::Dsd(s) => s.sample_rate(),
        }
    }
    pub fn channels(&self) -> usize {
        match self {
            Source::Pcm(s) => s.channels(),
            Source::Dsd(s) => s.channels(),
        }
    }
    pub fn is_eof(&self) -> bool {
        match self {
            Source::Pcm(s) => s.is_eof(),
            Source::Dsd(s) => s.is_eof(),
        }
    }
    pub fn is_dsd(&self) -> bool {
        matches!(self, Source::Dsd(_))
    }
    /// The DSD bit rate, for the display. Zero for PCM.
    pub fn dsd_rate(&self) -> Hertz {
        match self {
            Source::Pcm(_) => 0,
            Source::Dsd(s) => s.dsd_rate(),
        }
    }
}

/// Open a file just far enough to learn its geometry (used by the scanner and the planner).
pub fn inspect(path: &Path) -> Result<SourceInfo> {
    Ok(FileStream::open(path)?.info)
}

/// Copy a decoded packet into an owned interleaved f32 buffer.
///
/// `ConvertibleSample` scales integer samples into [-1.0, 1.0] with full f32 precision, which is
/// exact for every value representable in <= 24 bits.
fn collect_interleaved(
    decoded: &symphonia::core::audio::GenericAudioBufferRef<'_>,
    ch: usize,
    nframes: usize,
) -> Vec<f32> {
    let mut buf: Vec<f32> = Vec::with_capacity(nframes * ch);
    decoded.copy_to_vec_interleaved(&mut buf);
    let exact = nframes * ch;
    if buf.len() > exact {
        // Defensive: a decoder that reports more planes than the container advertised.
        buf.truncate(exact);
    } else if buf.len() < exact {
        buf.resize(exact, 0.0);
    }
    buf
}
