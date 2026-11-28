//! Streaming, gapless-aware PCM source built on Symphonia.
//!
//! Symphonia's decoder is created with `AudioDecoderOptions { gapless: true }` (the default),
//! which trims encoder delay and encoder padding *inside* the decoder. For lossless formats
//! (FLAC, WAV, AIFF, ALAC) trimming is a no-op because those codecs add no delay, so the frames
//! we emit are bit-for-bit the frames that were stored on disk. That distinction is what lets a
//! continuous album join track 6 into track 7 with no gap, no overlap and no crossfade.

use std::collections::VecDeque;
use std::fs::File;
use std::path::Path;

use symphonia::core::audio::sample::SampleFormat;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{TimeBase, Timestamp};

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
    /// Frames already handed to the caller = the track-local position.
    emitted: u64,
    carry: VecDeque<f32>,
    eof: bool,
    /// Cached file path so the stream can be rewound by reopening.
    path: std::path::PathBuf,
}

impl FileStream {
    pub fn open(path: &Path) -> Result<FileStream> {
        let info_seed = Self::open_parts(path)?;
        Ok(info_seed)
    }

    fn open_parts(path: &Path) -> Result<FileStream> {
        let file =
            File::open(path).map_err(|e| EngineError::Io(format!("{}: {e}", path.display())))?;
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

        Ok(FileStream {
            format,
            decoder,
            track_id: track.id,
            info,
            emitted: 0,
            carry: VecDeque::new(),
            eof: false,
            path: path.to_path_buf(),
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
        self.emitted
    }
    pub fn is_eof(&self) -> bool {
        self.eof
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Rewind to the start of the file by reopening the container.
    pub fn rewind(&mut self) -> Result<()> {
        let fresh = Self::open_parts(&self.path.clone())?;
        *self = fresh;
        Ok(())
    }

    /// Append up to `want_frames` interleaved frames (i.e. `want_frames * channels` floats) to
    /// `out`. Returns the number of *frames* written; `0` means the stream is exhausted.
    pub fn read_frames(&mut self, out: &mut Vec<f32>, want_frames: usize) -> Result<usize> {
        let ch = self.info.channels;
        let mut frames_written = 0usize;

        // 1. Drain the carry queue, frame by frame so alignment is preserved.
        while frames_written < want_frames && self.carry.len() >= ch {
            for _ in 0..ch {
                if let Some(v) = self.carry.pop_front() {
                    out.push(v);
                }
            }
            frames_written += 1;
        }

        // 2. Pull whole decoded packets until satisfied or out of data.
        while frames_written < want_frames && !self.eof {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => {
                    self.eof = true;
                    break;
                }
                Err(Error::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(Error::IoError(_)) | Err(Error::DecodeError(_)) => continue,
                Err(e) => return Err(EngineError::Decode(e.to_string())),
            };
            if packet.track_id != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(Error::IoError(_)) | Err(Error::DecodeError(_)) => continue,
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
            self.emitted += take as u64;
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
        let landed;
        let seek_ok = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: Timestamp::new(target as i64),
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
                self.emitted = frames;
            }
            Err(_) => {
                // No seek support: restart from the top and walk forward.
                self.rewind()?;
                landed = 0;
            }
        }

        let remaining = target.saturating_sub(landed);
        if remaining > 0 {
            let skipped = self.skip_frames(remaining)?;
            debug_assert_eq!(skipped, remaining, "short skip during seek");
        }
        Ok(self.emitted)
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
