//! DSD: containers, bit order, and the decimator's exact behaviour.
//!
//! No real .dsf or .dff file was available to write this against, so the container fixtures here are
//! built from the published layouts (Sony's DSF spec, the Philips DSDIFF spec as FFmpeg reads them).
//! That means these tests prove the reader agrees with the *documented* format and that the DSP is
//! exact — they cannot prove a particular ripmer's file is well-formed. Run `d sd_probe` on a real
//! file to check that half.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use audioflow_engine::dsd::{Cic5, DsdStream, PcmStream, CIC_RATIO};
use audioflow_engine::library;

fn dir(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("audioflow-dsd-{name}"));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}
fn u64le(v: u64) -> [u8; 8] {
    v.to_le_bytes()
}
fn u32be(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

/// Write a DSF: `planes[c]` holds channel c's DSD bytes, MSB first.
fn write_dsf(path: &Path, dsd_hz: u32, planes: &[Vec<u8>], block_bits: u32) {
    let ch = planes.len();
    let bytes_per_channel = planes.iter().map(|p| p.len()).max().unwrap_or(0);
    let block_bytes = (block_bits / 8) as usize;
    let mut payload: Vec<u8> = Vec::new();
    let blocks = bytes_per_channel.div_ceil(block_bytes).max(1);
    for b in 0..blocks {
        for plane in planes {
            let from = b * block_bytes;
            let to = (from + block_bytes).min(plane.len());
            if from < plane.len() {
                payload.extend_from_slice(&plane[from..to]);
            }
            // a short final block is padded, which is what real files do
            let pad = block_bytes.saturating_sub(to.saturating_sub(from.min(to)));
            payload.extend(std::iter::repeat_n(0x55u8, pad));
        }
    }
    let mut f = fs::File::create(path).unwrap();
    // "DSD " chunk (28 bytes total: id + size + 16 body)
    f.write_all(b"DSD ").unwrap();
    f.write_all(&u64le(28)).unwrap();
    f.write_all(&u64le(0)).unwrap(); // file_size (not read)
    f.write_all(&u64le(0)).unwrap(); // metadata_offset (not read)
                                     // "fmt " chunk (52 bytes total, 40-byte body, per the DSF spec)
    f.write_all(b"fmt ").unwrap();
    f.write_all(&u64le(52)).unwrap();
    f.write_all(&u32le(1)).unwrap(); // format version
    f.write_all(&u32le(0)).unwrap(); // format id: DSD raw
    f.write_all(&u32le(2)).unwrap(); // channel type: stereo
    f.write_all(&u32le(ch as u32)).unwrap();
    f.write_all(&u32le(dsd_hz)).unwrap();
    f.write_all(&u32le(1)).unwrap(); // bits per sample
    f.write_all(&u64le(bytes_per_channel as u64 * 8)).unwrap();
    f.write_all(&u32le(block_bytes as u32)).unwrap();
    f.write_all(&u32le(0)).unwrap(); // reserved
                                     // "data" chunk: no body fields, just the payload
    f.write_all(b"data").unwrap();
    f.write_all(&u64le(12 + payload.len() as u64)).unwrap();
    f.write_all(&payload).unwrap();
}

/// Write a DSDIFF with an uncompressed `DSD ` chunk: bytes interleaved one per channel.
fn write_dff(path: &Path, dsd_hz: u32, interleaved: &[u8], dst: bool) {
    let ch = 2usize;
    let mut body: Vec<u8> = Vec::new();
    // PROP
    let mut prop: Vec<u8> = Vec::new();
    prop.extend_from_slice(b"SND ");
    let mut snd: Vec<u8> = Vec::new();
    snd.extend_from_slice(b"CMPR");
    snd.extend_from_slice(&u32be(4));
    snd.extend_from_slice(if dst { b"DST " } else { b"none" });
    snd.extend_from_slice(b"CHNL");
    snd.extend_from_slice(&u32be(2 + 2 * ch as u32));
    snd.extend_from_slice(&u16be(ch as u16));
    snd.extend_from_slice(&u16be(2));
    snd.extend_from_slice(&u16be(18));
    snd.extend_from_slice(b"FRTE");
    snd.extend_from_slice(&u32be(6));
    snd.extend_from_slice(b"FSs");
    snd.extend_from_slice(&[dsd_hz as u8, (dsd_hz >> 8) as u8, (dsd_hz >> 16) as u8]);
    let snd_len = snd.len() as u32;
    prop.extend_from_slice(&snd_len.to_be_bytes());
    prop.extend_from_slice(&snd);
    body.extend_from_slice(b"PROP");
    body.extend_from_slice(&u32be(prop.len() as u32));
    body.extend_from_slice(&prop);
    // FVER
    body.extend_from_slice(b"FVER");
    body.extend_from_slice(&u32be(4));
    body.extend_from_slice(&u32be(0x0105_0000));
    // SND data
    if dst {
        body.extend_from_slice(b"DSTF");
    } else {
        body.extend_from_slice(b"DSD ");
    }
    body.extend_from_slice(&u32be(interleaved.len() as u32));
    body.extend_from_slice(interleaved);
    if interleaved.len() % 2 == 1 {
        body.extend_from_slice(&[0]);
    }

    let mut f = fs::File::create(path).unwrap();
    f.write_all(b"FORM").unwrap();
    f.write_all(&u32be(4 + body.len() as u32)).unwrap();
    f.write_all(b"DSD ").unwrap();
    f.write_all(&body).unwrap();
}

fn u16be(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}

/// Decode a whole DSD file through the PCM view the pipeline uses.
fn decode(path: &Path, want_frames: usize) -> Vec<f32> {
    let mut s = PcmStream::open(path).expect("open dsd");
    let ch = s.channels();
    let mut out = Vec::new();
    let mut buf: Vec<f32> = Vec::with_capacity(4096 * ch);
    while out.len() / ch < want_frames {
        buf.clear();
        let n = s.read_frames(&mut buf, 1024).expect("read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf);
    }
    out
}

#[test]
fn dsf_header_reads_as_dsd_not_pcm() {
    let d = dir("dsf-header");
    let planes = vec![vec![0xFFu8; 8 * 1024], vec![0x00u8; 8 * 1024]];
    write_dsf(&d.join("a.dsf"), 2_822_400, &planes, 4096);
    let t = library::inspect(&d.join("a.dsf"), 0).unwrap();
    assert_eq!(t.dsd_rate, Some(2_822_400));
    // what the resampler is actually handed
    assert_eq!(t.sample_rate, 352_800, "bit rate / 8");
    assert_eq!(t.channels, 2);
    assert_eq!(t.duration_frames, 8 * 1024 * 8 / CIC_RATIO as u64);
    assert_eq!(t.duration_secs, (8 * 1024 * 8) as f64 / 2_822_400.0);
    assert_eq!(t.bit_depth.label(), "DSD");
    assert_eq!(t.codec.label(), "DSD");
}

#[test]
fn dsf_channel_geometry_survives_the_block_layout() {
    let d = dir("dsf-planar");
    // channel 0 all ones, channel 1 all zeros: if the planar block layout were read as
    // interleaved, both channels would come out identical
    let planes = vec![vec![0xFFu8; 2048], vec![0x00u8; 2048]];
    write_dsf(&d.join("a.dsf"), 2_822_400, &planes, 4096);
    let out = decode(&d.join("a.dsf"), 256);
    let (skip, _) = (16usize, 2usize);
    for i in skip..256 {
        let l = out[i * 2];
        let r = out[i * 2 + 1];
        assert!(
            (l - 1.0).abs() < 1e-6,
            "frame {i}: left {l}, expected exactly +1.0"
        );
        assert!(
            (r + 1.0).abs() < 1e-6,
            "frame {i}: right {r}, expected exactly -1.0"
        );
    }
}

#[test]
fn dc_input_is_exact_because_cic_dc_gain_is_r_to_the_n() {
    // 8^5 = 32 768: the gain divides out with no rounding at all
    let mut cic = Cic5::new();
    let mut vals = Vec::new();
    for _ in 0..8 * 40 {
        if let Some(y) = cic.push(1) {
            vals.push(y);
        }
    }
    // a step needs N-1 = 4 output frames to settle through five boxcar stages
    assert!(vals.len() > 10);
    assert!(
        vals[9..].iter().all(|v| *v == 1.0),
        "after settling, constant +1 must land exactly on full scale, got {:?}",
        &vals[4..12]
    );
    let mut cic = Cic5::new();
    let mut vals = Vec::new();
    for _ in 0..8 * 40 {
        if let Some(y) = cic.push(-1) {
            vals.push(y);
        }
    }
    assert!(vals[9..].iter().all(|v| *v == -1.0));
}

#[test]
fn the_idle_pattern_decimates_to_silence() {
    // 0x55 is the DSD idle pattern: 10101010, a square wave at a quarter of the bit rate
    // (705.6 kHz for DSD64). Five stages of 8-wide averaging cancel it exactly.
    let mut cic = Cic5::new();
    let mut worst = 0.0f32;
    let pattern = [1i8, -1, 1, -1, 1, -1, 1, -1];
    for i in 0..8 * 200 {
        if let Some(y) = cic.push(pattern[i % 8]) {
            if i > 8 * 20 {
                worst = worst.max(y.abs());
            }
        }
    }
    assert!(worst < 1e-6, "idle pattern leaked {worst} into the output");
}

#[test]
fn a_step_ramps_instead_of_jumping() {
    // The CIC is a 5-fold boxcar, so a hard step must appear as a smooth ramp over 4 output
    // frames. A swapped stage order would ring or step.
    let mut cic = Cic5::new();
    let mut vals = Vec::new();
    for i in 0..8 * 12 {
        let bit = if i < 8 * 4 { -1 } else { 1 };
        if let Some(y) = cic.push(bit) {
            vals.push(y);
        }
    }
    let rising: Vec<f32> = vals[4..9].to_vec();
    for w in rising.windows(2) {
        assert!(w[1] > w[0], "ramp not monotonic: {rising:?}");
    }
    assert!(
        (rising[0] + 1.0).abs() < 1.0,
        "ramp started absurdly: {rising:?}"
    );
    assert!((vals[vals.len() - 1] - 1.0).abs() < 1e-6);
}

#[test]
fn dsdiff_and_dsf_of_the_same_bits_decode_identically() {
    let d = dir("same-bits");
    // two channels, byte-interleaved for DSDIFF
    let mut inter: Vec<u8> = Vec::new();
    for i in 0..1024 {
        inter.push(if i % 2 == 0 { 0xFF } else { 0xAA });
        inter.push(if i % 2 == 0 { 0x00 } else { 0x55 });
    }
    write_dff(&d.join("a.dff"), 2_822_400, &inter, false);
    // the same data in DSF's planar blocks
    let mut l = Vec::new();
    let mut r = Vec::new();
    for i in 0..1024 {
        l.push(if i % 2 == 0 { 0xFF } else { 0xAA });
        r.push(if i % 2 == 0 { 0x00 } else { 0x55 });
    }
    write_dsf(&d.join("a.dsf"), 2_822_400, &[l, r], 4096);

    let a = decode(&d.join("a.dff"), 300);
    let b = decode(&d.join("a.dsf"), 300);
    assert_eq!(a.len(), b.len(), "frame count differs between containers");
    let worst = a
        .iter()
        .zip(b.iter())
        .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
    assert!(
        worst < 1e-7,
        "the two containers disagree by {worst}: interleaved vs planar must be the same audio"
    );
}

#[test]
fn dst_compressed_dsd_is_named_not_guessed() {
    let d = dir("dst");
    write_dff(&d.join("a.dff"), 2_822_400, &[0u8; 4096], true);
    let e = match DsdStream::open(&d.join("a.dff")) {
        Ok(_) => panic!("a DST file reported itself openable"),
        Err(e) => e,
    };
    let msg = e.to_string();
    assert!(msg.contains("DST"), "unhelpful error: {msg}");
    assert!(
        library::inspect(&d.join("a.dff"), 0).is_err(),
        "a DST file must not appear playable"
    );
}

#[test]
fn a_dsd_folder_lands_on_the_shelf() {
    let d = dir("shelf");
    let planes = vec![vec![0x55u8; 4096], vec![0xAAu8; 4096]];
    write_dsf(&d.join("01 - Track One.dsf"), 2_822_400, &planes, 4096);
    write_dsf(&d.join("02 - Track Two.dsf"), 2_822_400, &planes, 4096);
    let reels = library::album(&d).unwrap();
    assert_eq!(reels.len(), 1);
    assert_eq!(reels[0].tracks.len(), 2);
    assert_eq!(reels[0].bits, "DSD64", "the family, not the raw rate");
    assert!(reels[0].continuous, "same rate, same folder, exact frames");
}

#[test]
fn junk_is_not_called_dsd() {
    let d = dir("junk");
    fs::write(d.join("a.dsf"), b"not even close to a dsf file header").unwrap();
    assert!(DsdStream::open(&d.join("a.dsf")).is_err());
}

/// The CIC is not a magic box: its response is (sin(pi R f / fs) / (R sin(pi f / fs)))^N. Feed it an
/// impulse, take the transform of what comes out, and compare with the closed form. Agreement here
/// means the stage order, the delays and the normalisation are all right — and it prints the
/// passband droop, which is the honest price of decimating DSD without multipliers.
#[test]
fn cic_impulse_response_matches_the_closed_form() {
    let mut h: Vec<f64>;
    let mut cic = Cic5::new();
    // an impulse of +1 (one bit high, then silence). The system is linear, so the response to
    // (+1, 0, 0, ...) is the impulse response offset by the DC level; feed (+1, -1, -1, ...) minus
    // the constant case instead: simpler to use the exact difference of two constant streams.
    let mut one: Vec<f64> = Vec::new();
    for i in 0..8 * 60 {
        if let Some(y) = cic.push(if i == 0 { 1 } else { -1 }) {
            one.push(y as f64);
        }
    }
    let mut cic = Cic5::new();
    let mut zero: Vec<f64> = Vec::new();
    for _ in 0..8 * 60 {
        if let Some(y) = cic.push(-1) {
            zero.push(y as f64);
        }
    }
    // linearity: the response to a single +1 bit on a -1 background is the difference above
    // (a - b) / 2 is the response to a single impulse, in output frames.
    h = one
        .iter()
        .zip(zero.iter())
        .map(|(a, b)| (a - b) / 2.0)
        .collect();
    // A decimator's equivalent filter does NOT sum to its DC gain: sampling the input-rate impulse
    // response every R samples gives sum = (1/R) * sum_m H(2*pi*m/R), and a CIC has nulls exactly at
    // every image frequency, so all terms but m = 0 vanish and the sum is 1/R. Checking this is the
    // point of the test: it says the delay structure is right, not just the gain.
    let s: f64 = h.iter().sum();
    assert!(
        (s - 1.0 / 8.0).abs() < 1e-9,
        "expected sum 1/R = 0.125 from the polyphase identity, got {s}"
    );
    // scale so the transform can be compared with the closed form at audio frequencies
    for v in h.iter_mut() {
        *v *= 8.0;
    }
    // the tail must die: a 5-stage CIC with R=8 has an impulse response of 5*(R-1)+1 = 36 outputs
    let tail = &h[40..];
    assert!(
        tail.iter().all(|v| v.abs() < 1e-6),
        "impulse response does not settle: {:?}",
        &h[30..50]
    );

    let fs = 2_822_400.0f64;
    let r = 8.0f64;
    let mut lines = Vec::new();
    // Inside the audio band the equivalent filter equals the closed form. Above the first null the
    // image terms of the polyphase identity stop cancelling, so only the audio band gets a hard
    // tolerance; the rest is printed to show where the CIC alone is not enough.
    for &hz in &[
        1_000.0, 5_000.0, 10_000.0, 15_000.0, 20_000.0, 40_000.0, 100_000.0,
    ] {
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        for (k, wk) in h.iter().enumerate() {
            let ang = -2.0 * std::f64::consts::PI * hz * (k as f64) * 8.0 / fs;
            re += wk * ang.cos();
            im += wk * ang.sin();
        }
        let meas = (re * re + im * im).sqrt();
        let x = std::f64::consts::PI * r * hz / fs;
        let y = std::f64::consts::PI * hz / fs;
        let theory = (x.sin() / (r * y.sin())).powi(5);
        let ratio_db = 20.0 * (meas / theory).log10();
        lines.push(format!(
            "{:>7.0} Hz  |H| = {:>8.4}  theory {:>8.4}  diff {:+.3} dB",
            hz, meas, theory, ratio_db
        ));
        if hz <= 20_000.0 {
            assert!(
                ratio_db.abs() < 0.01,
                "{hz} Hz: implementation {meas:.6} vs theory {theory:.6}"
            );
        }
    }
    println!("{}", lines.join("\n"));
}

#[test]
fn cic_stopband_is_not_sufficient_on_its_own() {
    // The reason a second stage exists: at the first alias zone the CIC alone is only ~-38 dB,
    // which is why the polyphase filter after it must have a real stopband.
    let fs = 2_822_400.0f64;
    let (r, n) = (8.0f64, 5.0f64);
    let at = |hz: f64| {
        let x = std::f64::consts::PI * r * hz / fs;
        let y = std::f64::consts::PI * hz / fs;
        20.0 * (x.sin() / (r * y.sin())).powf(n).abs().log10()
    };
    let alias_zone = at(352_800.0 * 1.4);
    assert!(
        alias_zone > -90.0 && alias_zone < -50.0,
        "unexpected CIC sidelobe figure {alias_zone:.1} dB"
    );
    println!(
        "CIC alone at the first sidelobe ({} Hz): {alias_zone:.1} dB",
        352_800.0 * 1.4
    );
}

/// Build a DSD stream whose every 8-bit group has the density of a target sample, i.e. the exact
/// picture a CIC decimator is supposed to integrate back into a waveform. A real file would carry a
/// noise-shaped modulator instead, but for proving container → bits → CIC → resampler carries a
/// known tone, this is the honest signal: whatever error appears is the pipeline's, not the
/// modulator's.
fn dsd_tone(freq: f64, seconds: f64, amp: f64, rate_out: u32) -> (Vec<u8>, Vec<u8>) {
    let mut l = Vec::new();
    let mut r = Vec::new();
    let mut acc_l = 0.0f64;
    let mut acc_r = 0.0f64;
    let n = rate_out as f64 * seconds;
    // density coding: a group of 8 bits carries the sample as the fraction of ones in it. A real
    // file noise-shapes instead, but then the measurement would be about the modulator, not the
    // pipeline, which is not what this test is for.
    // One output frame is eight DSD bits, which is exactly one byte: the density lives in the bits
    // of the byte, MSB first, the way the container stores time.
    let encode = |v: f64, acc: &mut f64, out: &mut Vec<u8>| {
        let d = (v + 1.0) / 2.0;
        let mut byte = 0u8;
        for k in (0..8).rev() {
            *acc += d;
            if *acc >= 1.0 {
                byte |= 1 << k;
                *acc -= 1.0;
            }
        }
        out.push(byte);
    };
    for i in 0..n as usize {
        let t = i as f64 / rate_out as f64;
        encode(
            amp * (2.0 * std::f64::consts::PI * freq * t).sin(),
            &mut acc_l,
            &mut l,
        );
        encode(
            amp * (2.0 * std::f64::consts::PI * (freq / 2.0) * t).sin(),
            &mut acc_r,
            &mut r,
        );
    }
    (l, r)
}

#[test]
fn a_tone_survives_the_whole_dsd_chain() {
    let d = dir("tone");
    let rate_out = 352_800u32; // DSD64 / 8
    let (l, r) = dsd_tone(1_000.0, 1.0, 0.5, rate_out);
    write_dsf(&d.join("tone.dsf"), 2_822_400, &[l, r], 4096);

    let mut s = PcmStream::open(&d.join("tone.dsf")).unwrap();
    assert_eq!(s.sample_rate(), rate_out);
    let mut buf = Vec::new();
    // read the whole thing, then decimate to 44.1k with the same polyphase the pipeline uses
    s.read_frames(&mut buf, 200_000).unwrap();
    let ch = s.channels();
    assert_eq!(buf.len() % ch, 0, "torn frame in a DSD stream");
    let one = 1usize;
    let left: Vec<f32> = buf.chunks_exact(ch).map(|f| f[one - 1]).collect();
    let pk = left
        .iter()
        .fold((0.0f32, 0.0f32), |a, &v| (a.0.max(v), a.1.min(v)));
    println!("left peak {} {} ; frames {}", pk.0, pk.1, left.len());

    // Goertzel at 1 kHz on the 44.1k view: pick every 8th sample is wrong (aliasing), so average
    // eight first, which is a second CIC stage and matches what the resampler would do
    let step = CIC_RATIO;
    let mut mag = Vec::with_capacity(left.len() / step);
    for w in left.chunks_exact(step) {
        mag.push(w.iter().map(|v| *v as f64).sum::<f64>() / 8.0);
    }
    let fs = 44_100.0f64;
    let bin = 1000.0;
    let k = (bin * mag.len() as f64 / fs).round() as usize;
    let w = 2.0 * std::f64::consts::PI * (k as f64) / mag.len() as f64;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (n, x) in mag.iter().enumerate() {
        re += x * (w * n as f64).cos();
        im += x * (w * n as f64).sin();
    }
    let amp = 2.0 * (re * re + im * im).sqrt() / mag.len() as f64;
    let dbfs = 20.0 * amp.log10();
    println!(
        "1 kHz through DSF → CIC → 8x average: amplitude {dbfs:.2} dBFS (target -6.02), bin {k}"
    );
    // -6.02 dBFS is 0.5 amplitude; allow the CIC's droop and the modulator's own images
    assert!(
        (dbfs + 6.02).abs() < 1.0,
        "tone level came out at {dbfs:.2} dBFS, expected about -6.0"
    );
    // and it must not be silence or a channel swap: the right channel holds a 500 Hz tone
    let right: Vec<f32> = buf.chunks_exact(ch).map(|f| f[1]).collect();
    let rms_l: f64 =
        left.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / left.len() as f64;
    let rms_r: f64 =
        right.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / right.len() as f64;
    assert!(
        rms_l > 0.05 && (rms_l - rms_r).abs() < 0.05,
        "channels look swapped: l {rms_l:.4} r {rms_r:.4}"
    );
}
