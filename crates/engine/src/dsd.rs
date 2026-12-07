//! DSD sources: the two containers that carry it, and the bit stream out of them.
//!
//! DSD is 1-bit audio sampled at 64x the CD rate (2.8224 MHz for DSD64). It is not PCM, so nothing
//! here produces samples the pipeline can use directly — it produces a stream of ±1 values at the
//! DSD rate, and `dsd::Decimator` turns that into PCM. That conversion is real DSP: the
//! BIT-PERFECT lamp goes out, and `PipelineFacts` says so.
//!
//! Containers handled:
//! - **DSF** (Sony/Philips `.dsf`): fixed-size header chunks, DSD data in blocks that are planar by
//!   channel inside each block.
//! - **DSDIFF** (`.dff`, the Philips/SACD interchange form): an IFF chunk walk. Uncompressed `DSD `
//!   payloads are byte-interleaved across channels, which is the opposite of DSF.
//!
//! Not handled, and said out loud rather than guessed at:
//! - **DST** compression (`DSTF`/`DST ` chunks, `CMPR DST `), which is what most SACD rips use. It
//!   needs a lossless DSD entropy decoder; opening such a file returns `Unsupported` naming the
//!   chunk, so the deck shows why instead of playing noise.
//! - **SACD ISO** (`.iso`), which is an ISO-9660 volume wrapping a DSDIFF area, usually DST.
//! - **DVD-Audio** (`AUDIO_TS`, MLP), which needs a Meridian Lossless Packing decoder.

use crate::source::ReadSeek;
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{EngineError, Result};
use crate::model::Hertz;

/// DSD rates, in Hz, indexed by the doubled-rate family (DSD64 = 2.8224 MHz).
pub const DSD64: Hertz = 2_822_400;
pub const DSD128: Hertz = 5_644_800;
pub const DSD256: Hertz = 11_289_600;
pub const DSD512: Hertz = 22_579_200;

/// The name a person recognises: DSD64 is 64 x the CD rate, DSD128 twice that.
pub fn dsd_family(rate: Hertz) -> String {
    if rate == 0 || !rate.is_multiple_of(44_100) {
        format!("DSD {rate} Hz")
    } else {
        format!("DSD{}", rate / 44_100)
    }
}

/// True for an extension that means "probably DSD, probably not PCM".
pub fn looks_like_dsd(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "dsf" | "dff" | "dif" | "dsd"
        )
    })
}

/// Geometry of a DSD file, enough to build a `TrackInfo` without decoding anything.
#[derive(Clone, Copy, Debug)]
pub struct DsdInfo {
    /// DSD bit rate per channel, e.g. 2 822 400 for DSD64.
    pub rate: Hertz,
    pub channels: usize,
    /// DSD bits per channel. This is the "frame" count for a DSD track.
    pub bits: u64,
    /// True when the payload is DST-compressed and therefore not decodable here.
    pub dst: bool,
}

impl DsdInfo {
    /// The marketing name the rest of the app uses: DSD64, DSD128, DSD256.
    pub fn family(&self) -> String {
        dsd_family(self.rate)
    }

    pub fn seconds(&self) -> f64 {
        if self.rate == 0 {
            0.0
        } else {
            self.bits as f64 / self.rate as f64
        }
    }
}

/// A sequential DSD bit source, channel-interleaved as `Vec<i8>` (+1/-1).
pub struct DsdStream {
    file: Box<dyn ReadSeek>,
    info: DsdInfo,
    /// Where the payload starts.
    data: u64,
    /// Bytes of payload already consumed.
    consumed: u64,
    /// DSF: bytes of payload per channel inside one block. 0 for DSDIFF (no blocking).
    block_bytes: usize,
    /// DSF: bytes per full block, including all channels.
    block_stride: usize,
    /// Scratch for the next block.
    buf: Vec<u8>,
    /// Unpacked ±1 values still to hand out, interleaved by channel.
    carry: VecDeque<i8>,
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

impl DsdStream {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = crate::source::open(&path.to_string_lossy())?;
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)
            .map_err(|e| EngineError::Io(format!("{}: {e}", path.display())))?;
        // The DSF header check needs the file length. Measure it here, through the same reader;
        // a stream that cannot seek reports 0, and the check below simply has nothing to compare
        // against.
        let file_len = match f.seek(SeekFrom::End(0)) {
            Ok(n) => {
                f.seek(SeekFrom::Start(0))
                    .map_err(|e| EngineError::Io(format!("{}: {e}", path.display())))?;
                n
            }
            Err(_) => 0,
        };
        if &magic == b"DSD " {
            Self::open_dsf(f, path, file_len)
        } else if &magic == b"FORM" {
            Self::open_dff(f, path)
        } else {
            Err(EngineError::Unsupported(format!(
                "{}: not a DSF or DSDIFF file",
                path.display()
            )))
        }
    }

    /// DSF layout, all little-endian (Sony's DSF spec):
    ///
    /// ```text
    ///  0  "DSD "  size=28  file_size(8) metadata_offset(8)
    /// 28  "fmt "  size=52  version(4) format_id(4) channel_type(4) channels(4)
    ///                      sample_freq(4) bits_per_sample(4) sample_count(8)
    ///                      block_size(4) reserved(4)
    /// ... "data"  size     <payload>
    /// ```
    ///
    /// `sample_freq` is the DSD bit rate itself (2 822 400 for DSD64).
    /// `block_size` is in bytes per channel per block. `sample_count` is bits
    /// per channel; the data chunk's payload size is the exact authority.
    fn open_dsf(mut f: Box<dyn ReadSeek>, path: &Path, file_len: u64) -> Result<Self> {
        let mut head = [0u8; 32];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut head)
            .map_err(|e| EngineError::Io(format!("{}: {e}", path.display())))?;
        if &head[0..4] != b"DSD " {
            return Err(EngineError::Unsupported(format!(
                "{}: not a DSF file",
                path.display()
            )));
        }
        let top_size = le64(&head[4..12]);
        // DSF chunk sizes include the id and size fields themselves.
        let mut pos = top_size;
        let mut hdr = [0u8; 12];
        let mut rate = 0u32;
        let mut channels = 0usize;
        let mut block_bytes = 0usize;
        let mut data = 0u64;
        let mut data_size = 0u64;
        let mut sample_bits = 0u64;
        for _ in 0..24 {
            f.seek(SeekFrom::Start(pos))?;
            if f.read(&mut hdr).unwrap_or(0) < 8 {
                break;
            }
            let size = le64(&hdr[4..12]);
            match &hdr[0..4] {
                b"fmt " => {
                    // The chunk size includes its own id and size fields.
                    let body = size.saturating_sub(12).min(40);
                    if body < 36 {
                        return Err(EngineError::Unsupported(format!(
                            "{}: DSF fmt chunk is only {body} bytes",
                            path.display()
                        )));
                    }
                    let mut b = [0u8; 40];
                    f.read_exact(&mut b[..body as usize])?;
                    let sf = le32(&b[16..20]);
                    if sf == 0 {
                        return Err(EngineError::Unsupported(format!(
                            "{}: DSF sample frequency field is zero",
                            path.display()
                        )));
                    }
                    rate = sf;
                    channels = le32(&b[12..16]) as usize;
                    // Bytes per channel per block, not bits.
                    block_bytes = le32(&b[32..36]) as usize;
                    sample_bits = le64(&b[24..32]);
                }
                b"data" => {
                    // The data chunk has no body fields: payload starts right after id+size.
                    data_size = size.saturating_sub(12);
                    data = pos + 12;
                }
                _ => {}
            }
            if data != 0 {
                break;
            }
            if !(8..=(1u64 << 48)).contains(&size) {
                break;
            }
            pos += size;
        }
        let bytes_per_channel = data_size / channels.max(1) as u64;
        let bits = if bytes_per_channel > 0 {
            bytes_per_channel * 8
        } else {
            sample_bits
        };
        // A field that exceeds the file is a sign the chunk ids were misaligned - e.g. a writer
        // that emitted "data " with its padding space, which shifts everything by a byte.
        if file_len > 0 && data_size > file_len {
            return Err(EngineError::Unsupported(format!(
                "{}: DSF data chunk claims {data_size} bytes in a {file_len} byte file",
                path.display()
            )));
        }
        if !matches!(rate, DSD64 | DSD128 | DSD256 | DSD512) {
            return Err(EngineError::Unsupported(format!(
                "{}: unrecognised or absent DSD rate {rate} Hz",
                path.display()
            )));
        }
        if !(1..=8).contains(&channels) || block_bytes == 0 || data == 0 {
            return Err(EngineError::Unsupported(format!(
                "{}: implausible DSF geometry ({channels} ch, block {block_bytes} B)",
                path.display()
            )));
        }
        Ok(Self {
            file: f,
            info: DsdInfo {
                rate,
                channels,
                bits,
                dst: false,
            },
            data,
            consumed: 0,
            block_bytes,
            block_stride: block_bytes * channels,
            buf: Vec::new(),
            carry: VecDeque::new(),
        })
    }

    /// DSDIFF is IFF: `id(4) size(4 BE) body`, `FORM`/`DSD ` wrapping `FVER`, `PROP` and the audio
    /// chunk. Sizes do not include their own field, and odd-sized chunks are pad-byte aligned.
    fn open_dff(mut f: Box<dyn ReadSeek>, path: &Path) -> Result<Self> {
        let mut h = [0u8; 12];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut h)
            .map_err(|e| EngineError::Io(format!("{}: {e}", path.display())))?;
        if &h[0..4] != b"FORM" || (&h[8..12] != b"DSD " && &h[8..12] != b"SACD") {
            return Err(EngineError::Unsupported(format!(
                "{}: not a DSDIFF FORM",
                path.display()
            )));
        }
        let end = 12 + be32(&h[4..8]) as u64;
        let mut rate = 0u32;
        let mut channels = 0usize;
        let mut dst = false;
        let mut data = 0u64;
        let mut data_len = 0u64;
        let mut pos = 12u64;
        let mut id = [0u8; 4];
        let mut sz = [0u8; 4];
        while pos + 8 <= end {
            f.seek(SeekFrom::Start(pos))?;
            if f.read_exact(&mut id).is_err() || f.read_exact(&mut sz).is_err() {
                break;
            }
            let size = be32(&sz) as u64;
            let body = pos + 8;
            match &id {
                b"PROP" => {
                    let mut typ = [0u8; 4];
                    f.read_exact(&mut typ)?;
                    let mut p = body + 8;
                    let pend = (body + size).min(end);
                    let mut sid = [0u8; 4];
                    let mut ssz = [0u8; 4];
                    while p + 8 <= pend {
                        f.seek(SeekFrom::Start(p))?;
                        if f.read_exact(&mut sid).is_err() || f.read_exact(&mut ssz).is_err() {
                            break;
                        }
                        let ssize = be32(&ssz) as u64;
                        let sbody = p + 8;
                        match &sid {
                            b"CMPR" => {
                                let mut c = [0u8; 4];
                                if f.read_exact(&mut c).is_ok() {
                                    dst = &c == b"DST ";
                                }
                            }
                            b"CHNL" => {
                                let mut n = [0u8; 2];
                                if f.read_exact(&mut n).is_ok() {
                                    channels = u16::from_be_bytes(n) as usize;
                                }
                            }
                            b"FRTE" => {
                                // "FSs" + frames-per-second count as 3 bytes, or "FSn"/"FSO" + a
                                // 1-byte multiplier count
                                let mut t = [0u8; 3];
                                let _ = f.read_exact(&mut t);
                                if &t == b"FSs" {
                                    let mut n = [0u8; 3];
                                    if f.read_exact(&mut n).is_ok() {
                                        let units =
                                            (n[0] as u32) << 16 | (n[1] as u32) << 8 | n[2] as u32;
                                        // FSs counts 44100 Hz carriers: DSD64 = 64 of them
                                        rate = units * 44_100 * 8;
                                    }
                                } else if &t == b"FSn" {
                                    let mut n = [0u8; 3];
                                    if f.read_exact(&mut n).is_ok() {
                                        let units =
                                            (n[0] as u32) << 16 | (n[1] as u32) << 8 | n[2] as u32;
                                        rate = units * 44_100 * 8;
                                    }
                                }
                            }
                            _ => {}
                        }
                        if ssize == 0 {
                            break;
                        }
                        p = sbody + ssize + (ssize % 2);
                    }
                }
                b"DSD " => {
                    data = body;
                    data_len = size;
                }
                b"DST " | b"DSTF" => {
                    dst = true;
                    if data == 0 {
                        data = body;
                        data_len = size;
                    }
                }
                _ => {}
            }
            if size == 0 {
                break;
            }
            pos = body + size + (size % 2);
        }
        if data == 0 {
            return Err(EngineError::Unsupported(format!(
                "{}: DSDIFF has no audio chunk",
                path.display()
            )));
        }
        if dst {
            return Err(EngineError::Unsupported(format!(
                "{}: DST-compressed DSD needs a DST decoder, which this engine does not have",
                path.display()
            )));
        }
        if channels == 0 {
            channels = 2;
        }
        if rate == 0 {
            return Err(EngineError::Unsupported(format!(
                "{}: DSDIFF has no sample rate in PROP",
                path.display()
            )));
        }
        let bits = data_len.saturating_mul(8) / channels as u64;
        Ok(Self {
            file: f,
            info: DsdInfo {
                rate,
                channels,
                bits,
                dst,
            },
            data,
            consumed: 0,
            block_bytes: 0,
            block_stride: 0,
            buf: Vec::new(),
            carry: VecDeque::new(),
        })
    }

    pub fn info(&self) -> DsdInfo {
        self.info
    }

    /// Interleaved ±1 bits, `want` frames (one frame = one bit per channel).
    pub fn read(&mut self, out: &mut Vec<i8>, want: usize) -> Result<usize> {
        let ch = self.info.channels;
        let mut got = 0usize;
        while got < want {
            if self.carry.len() >= ch {
                for _ in 0..ch {
                    out.push(self.carry.pop_front().unwrap());
                }
                got += 1;
                continue;
            }
            self.fill()?;
            if self.carry.is_empty() {
                break;
            }
        }
        Ok(got)
    }

    fn fill(&mut self) -> Result<()> {
        let ch = self.info.channels;
        let bits_left = self
            .info
            .bits
            .saturating_mul(ch as u64)
            .saturating_sub(self.consumed * 8 * ch as u64);
        if bits_left == 0 {
            return Ok(());
        }
        if self.block_bytes == 0 {
            // DSDIFF: byte-interleaved across channels, straight through
            let need = (8 * ch).max(4096 * ch);
            self.buf.clear();
            self.buf.resize(need, 0);
            let n = self
                .file
                .read(&mut self.buf)
                .map_err(|e| EngineError::Io(e.to_string()))?;
            if n < ch {
                return Ok(());
            }
            self.consumed += (n / ch) as u64;
            let end = n / ch * ch;
            let tmp = std::mem::take(&mut self.buf);
            self.unpack(&tmp[..end], false);
            self.buf = tmp;
        } else {
            // DSF: planar per channel inside a block
            let n = self.block_stride;
            self.buf.clear();
            self.buf.resize(n, 0);
            let got = self
                .file
                .read(&mut self.buf)
                .map_err(|e| EngineError::Io(e.to_string()))?;
            if got < n {
                return Ok(());
            }
            self.consumed += self.block_bytes as u64;
            let tmp = std::mem::take(&mut self.buf);
            self.unpack(&tmp, true);
            self.buf = tmp;
        }
        Ok(())
    }

    /// Turn payload bytes into a time-ordered stream of ±1 values, interleaved by channel.
    ///
    /// Bit order inside a byte is MSB first — that is the order in which the modulator wrote them
    /// and the order the DAC reads them, so getting it backwards turns the audio to noise. The two
    /// containers differ in *byte* order: DSF stores a block as all of channel 0 then all of
    /// channel 1, DSDIFF interleaves one byte per channel.
    fn unpack(&mut self, raw: &[u8], planar: bool) {
        let ch = self.info.channels;
        let per = if planar {
            self.block_bytes.min(raw.len() / ch.max(1))
        } else {
            raw.len() / ch.max(1)
        };
        if per == 0 {
            return;
        }
        self.carry.reserve(per * 8 * ch);
        // time is the outer loop and the channel the inner one: `carry` is consumed as one value
        // per channel per bit-time, and nesting it the other way round would make channel 1's
        // bits look like channel 0's next samples
        for i in 0..per {
            for k in (0..8).rev() {
                for c in 0..ch {
                    let byte_pos = if planar { c * per + i } else { c + i * ch };
                    if byte_pos >= raw.len() {
                        break;
                    }
                    let b = raw[byte_pos];
                    self.carry.push_back(if b & (1 << k) != 0 { 1 } else { -1 });
                }
            }
        }
    }

    pub fn seek_bit(&mut self, target: u64) -> Result<u64> {
        let mut byte = self.data + (target / 8);
        if self.block_stride > 0 {
            let blocks = target / (self.block_bytes as u64 * 8);
            byte = self.data + blocks * self.block_stride as u64;
            self.carry.clear();
            self.consumed = blocks * self.block_bytes as u64;
            self.file.seek(SeekFrom::Start(byte))?;
            // bits inside the block are handled by the caller's bit offset
            let skip = (target % (self.block_bytes as u64 * 8)) as usize;
            self.fill()?;
            for _ in 0..skip {
                if self.carry.is_empty() {
                    self.fill()?;
                }
                if self.carry.is_empty() {
                    break;
                }
                self.carry.pop_front();
            }
            return Ok(target);
        }
        self.carry.clear();
        self.consumed = target / 8;
        byte = byte.max(self.data);
        let _ = byte;
        self.file.seek(SeekFrom::Start(byte))?;
        let mut drop = (target % 8) as usize;
        while drop > 0 {
            if self.carry.is_empty() {
                self.fill()?;
            }
            let n = self.carry.len().min(drop);
            for _ in 0..n {
                self.carry.pop_front();
            }
            drop -= n;
        }
        Ok(target)
    }
}

/// Five-stage cascaded integrator-comb decimator with a fixed rate change of 8.
///
/// Why this exists instead of feeding DSD straight into the polyphase resampler: at 2.8224 MHz a
/// 29.4:1 decimation would need a filter whose transition band fits between 48 kHz and 1.411 MHz,
/// which at -110 dB stopband means thousands of taps per phase. A CIC does the first 8:1 with five
/// adds per input sample and no multipliers at all, and its passband is flat enough (-0.25 dB at
/// 20 kHz, measured) that the existing 192-tap polyphase can finish the job in a band where its
/// design is already verified.
///
/// Arithmetic is `wrapping` on purpose: the integrator chain would overflow on a DC-ish input, and
/// hardware CICs solve that by letting it wrap and relying on the comb cascade to recover the
/// difference. With a 64-bit word the output range (±8^5 = ±32 768) is nowhere near the wrap point,
/// so the recovered value is exact.
#[derive(Clone, Debug)]
pub struct Cic5 {
    integ: [i64; 5],
    comb: [i64; 5],
    phase: u8,
}

/// Rate change and the DC gain that goes with it.
pub const CIC_RATIO: usize = 8;
const CIC_GAIN: f64 = 8i64.pow(5) as f64; // 32 768

impl Default for Cic5 {
    fn default() -> Self {
        Self::new()
    }
}

impl Cic5 {
    pub fn new() -> Self {
        Cic5 {
            integ: [0; 5],
            comb: [0; 5],
            phase: 0,
        }
    }

    /// Feed one ±1 bit of one channel. Returns `Some(sample)` once every 8 input bits.
    ///
    /// One instance per channel: the integrator and comb state are per-channel by definition, and
    /// sharing them would cross-modulate the stereo pair.
    #[inline]
    pub fn push(&mut self, x: i8) -> Option<f32> {
        let mut v = x as i64;
        for st in self.integ.iter_mut() {
            *st = st.wrapping_add(v);
            v = *st;
        }
        self.phase += 1;
        if self.phase < CIC_RATIO as u8 {
            return None;
        }
        self.phase = 0;
        let mut z = v;
        for st in self.comb.iter_mut() {
            let d = z.wrapping_sub(*st);
            *st = z;
            z = d;
        }
        Some((z as f64 / CIC_GAIN) as f32)
    }
}

/// A DSD file, presented to the pipeline as an ordinary PCM source at `rate / 8`.
///
/// The pipeline never learns that DSD is involved except through `is_dsd()` and the rate, so
/// gapless accounting, the resampler and the ring all work exactly as they do for FLAC.
pub struct PcmStream {
    src: DsdStream,
    cic: Vec<Cic5>,
    ch: usize,
    /// PCM-rate frame counter, for `position()`.
    pos: u64,
    region_end: u64,
}

impl PcmStream {
    pub fn open(path: &Path) -> Result<Self> {
        let src = DsdStream::open(path)?;
        let info = src.info();
        if info.channels == 0 {
            return Err(EngineError::Unsupported(format!(
                "{}: DSD file has no channels",
                path.display()
            )));
        }
        Ok(PcmStream {
            src,
            cic: (0..info.channels).map(|_| Cic5::new()).collect(),
            ch: info.channels,
            pos: 0,
            // A DSD file is one continuous region; a CUE sheet over DSD is not a thing that exists.
            region_end: info.bits / CIC_RATIO as u64,
        })
    }

    /// The PCM rate this source produces: the DSD bit rate divided by the CIC ratio.
    pub fn sample_rate(&self) -> Hertz {
        self.src.info().rate / CIC_RATIO as u32
    }
    pub fn dsd_rate(&self) -> Hertz {
        self.src.info().rate
    }
    pub fn channels(&self) -> usize {
        self.ch
    }
    pub fn position(&self) -> u64 {
        self.pos
    }
    pub fn is_eof(&self) -> bool {
        self.pos >= self.region_end
    }

    /// Interleaved f32 PCM frames, `want` of them.
    pub fn read_frames(&mut self, out: &mut Vec<f32>, want: usize) -> Result<usize> {
        let limit = (self.region_end - self.pos).min(want as u64) as usize;
        let mut made = 0usize;
        let mut vals: Vec<f32> = vec![0.0; self.ch];
        let mut bits: Vec<i8> = Vec::with_capacity(4096 * self.ch);
        while made < limit {
            let batch = (limit - made).min(512);
            bits.clear();
            // one source "frame" is one bit per channel; 8 of them make one PCM frame
            let got = self.src.read(&mut bits, batch * CIC_RATIO)?;
            if got == 0 {
                break;
            }
            let mut pass = 0usize;
            for k in 0..got {
                let mut emit = false;
                for c in 0..self.ch {
                    if let Some(y) = self.cic[c].push(bits[k * self.ch + c]) {
                        vals[c] = y;
                        emit = true;
                    }
                }
                // every channel's CIC shares the same phase, so one Some is a whole PCM frame
                if emit {
                    out.extend_from_slice(&vals);
                    pass += 1;
                }
            }
            made += pass;
            self.pos += pass as u64;
            if got < batch * CIC_RATIO {
                break;
            }
        }
        Ok(made)
    }

    pub fn seek_frame(&mut self, target: u64) -> Result<u64> {
        let t = target.min(self.region_end);
        self.src.seek_bit(t * CIC_RATIO as u64)?;
        for c in &mut self.cic {
            *c = Cic5::new();
        }
        self.pos = t;
        Ok(t)
    }
}
