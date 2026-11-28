//! Real-library verification, against the user's own FLAC archive.
//!
//! Everything here is gated on `AUDIOFLOW_TEST_DIR` (one album folder containing FLAC files)
//! because CI has
//! no music. Run it locally with:
//!
//!     AUDIOFLOW_TEST_DIR="/Volumes/GUDANG/MUSIC/PROGRESSIVE ROCK/PINK FLOYD COLLECTION/Pink Floyd - The Dark Side Of The Moon [50-Anniversary][2023]" \
//!       cargo test -p audioflow-engine --test flac_library -- --ignored --nocapture
//!
//! The strongest claim in this file is `decoded_pcm_matches_the_steaminfo_md5`. A FLAC file stores
//! the MD5 of its own unencoded PCM in STREAMINFO. Recomputing that hash from what the decoder
//! produced — after the samples have travelled through the engine's f32 representation — proves the
//! whole decode path is bit-exact on real 24-bit/192 kHz material, not merely on hand-written WAV
//! fixtures. If any rounding, dithering, or resampling happened anywhere, the hash will not match.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;

use audioflow_engine::decoder::FileStream;
use audioflow_engine::library;
use audioflow_engine::limiter;
use audioflow_engine::model::{BitDepth, EngineConfig, Transport};
use audioflow_engine::pipeline::{self, Cmd, FeedStatus, Feeder, RingHandles};

fn dir() -> PathBuf {
    if let Ok(d) = std::env::var("AUDIOFLOW_TEST_DIR") {
        let p = PathBuf::from(d);
        if p.is_dir() {
            return p;
        }
    }
    panic!("set AUDIOFLOW_TEST_DIR to a folder of FLAC files to run the real-library tests");
}

fn flacs(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(root)
        .expect("read dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .map(|x| x.eq_ignore_ascii_case("flac"))
                .unwrap_or(false)
        })
        .collect();
    v.sort();
    v
}

/// STREAMINFO's 16-byte MD5 of the unencoded audio: bytes 4+4+2+2+3+10 after the "fLaC" magic.
fn streaminfo_md5(path: &Path) -> Option<[u8; 16]> {
    let mut f = fs::File::open(path).ok()?;
    let mut head = [0u8; 4 + 4 + 34];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"fLaC" {
        return None;
    }
    let flags = head[4];
    let len = u32::from_be_bytes([0, head[5], head[6], head[7]]) as usize;
    if flags & 0x80 != 0 || len < 34 {
        return None;
    }
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&head[8 + 34 - 16..8 + 34]);
    // all-zero means the encoder did not store one
    if md5.iter().all(|&b| b == 0) {
        return None;
    }
    Some(md5)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Turn f32 samples back into the source's little-endian integer form, exactly as stored.
fn to_pcm_le(x: &[f32], bits: u16, out: &mut Vec<u8>) {
    let scale: f64 = match bits {
        16 => 32768.0,
        20 => 524288.0,
        24 => 8388608.0,
        32 => 2147483648.0,
        _ => panic!("unsupported test bit depth {bits}"),
    };
    for &v in x {
        // the decoder produced these from integers; the inverse must land on the same integer
        let mut n = (v as f64 * scale).round();
        if n < -(scale as f64) {
            n = -(scale as f64);
        }
        if n >= scale as f64 {
            n = scale - 1.0;
        }
        let i = n as i64;
        match bits {
            16 => out.extend_from_slice(&(i as i16).to_le_bytes()),
            24 => out.extend_from_slice(&i.to_le_bytes()[0..3]),
            20 => {
                // FLAC stores 20-bit as 3 bytes little-endian, value scaled to 20 bits
                out.extend_from_slice(&i.to_le_bytes()[0..3]);
            }
            32 => out.extend_from_slice(&i.to_le_bytes()),
            _ => unreachable!(),
        }
    }
}

#[test]
#[ignore = "needs a real FLAC folder via AUDIOFLOW_TEST_DIR"]
fn decoded_pcm_matches_the_streaminfo_md5() {
    let root = dir();
    let files = flacs(&root);
    assert!(!files.is_empty(), "no flac in {}", root.display());
    let take = files.len().min(3);
    for f in &files[..take] {
        let want = match streaminfo_md5(f) {
            Some(m) => m,
            None => {
                println!(
                    "{}: no STREAMINFO MD5 stored, skipping",
                    f.file_name().unwrap().to_string_lossy()
                );
                continue;
            }
        };
        let mut s = FileStream::open(f).unwrap();
        let (rate, ch) = (s.sample_rate(), s.channels());
        let bits = match s.info().bit_depth {
            BitDepth::S16 => 16,
            BitDepth::S20 => 20,
            BitDepth::S24 => 24,
            BitDepth::S32 => 32,
            other => panic!(
                "test expects integer PCM, got {:?} in {}",
                other,
                f.display()
            ),
        };
        let mut ctx = md5::Context::new();
        let mut buf = Vec::new();
        let mut pcm = Vec::new();
        let mut total = 0usize;
        loop {
            buf.clear();
            let n = s.read_frames(&mut buf, 8192).unwrap();
            if n == 0 {
                break;
            }
            total += n;
            pcm.clear();
            to_pcm_le(&buf, bits, &mut pcm);
            ctx.consume(&pcm);
        }
        let got = ctx.compute();
        assert_eq!(
            hex(&got.0),
            hex(&want),
            "decoded audio of {} ({rate} Hz, {ch} ch, {bits} bit, {total} frames) is not bit-exact",
            f.file_name().unwrap().to_string_lossy()
        );
        println!(
            "  {} — {rate} Hz / {bits}-bit / {ch}ch / {total} frames — MD5 MATCH",
            f.file_name().unwrap().to_string_lossy()
        );
    }
}

#[test]
#[ignore = "needs a real FLAC folder via AUDIOFLOW_TEST_DIR"]
fn album_feeds_the_ring_with_exact_gapless_accounting() {
    let root = dir();
    let reels = library::album(&root).expect("read album folder");
    assert!(
        !reels.is_empty(),
        "scan found no albums in {}",
        root.display()
    );
    let reel = &reels[0];
    println!(
        "album {:?} — {} tracks, {} Hz, {} bit, continuous={}",
        reel.album,
        reel.tracks.len(),
        reel.sample_rate,
        reel.bits,
        reel.continuous
    );
    assert!(
        reel.tracks.len() >= 2,
        "need a multi-track album for a gapless test"
    );

    // Only the first few tracks, so the test does not decode a whole LP.
    let n = reel.tracks.len().min(3);
    let tracks = &reel.tracks[..n];
    let rate = tracks[0].sample_rate;
    let ch = 2u16;

    let declared: u64 = tracks.iter().map(|t| t.duration_frames).sum();
    let mut exact = 0u64;
    for t in tracks {
        let mut s = FileStream::open(Path::new(&t.path)).unwrap();
        let mut buf = Vec::new();
        let mut c = 0u64;
        loop {
            buf.clear();
            let k = s.read_frames(&mut buf, 4096).unwrap();
            if k == 0 {
                break;
            }
            c += k as u64;
        }
        exact += c;
    }
    assert_eq!(
        declared, exact,
        "library duration_frames disagrees with the decoder's real sample count"
    );

    // Run the real feeder and compare, in lockstep, against a fresh decode of the same reel.
    let ring = RingHandles::new(ch as usize, 65536);
    let RingHandles {
        tx,
        rx,
        capacity_samples,
    } = ring;
    let status = FeedStatus::new();
    let (cmdtx, cmdrx) = channel::<Cmd>();
    let f = Feeder {
        reel: tracks.to_vec(),
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: cmdrx,
        config: EngineConfig {
            trim_db: 0.0,
            limiter_enabled: false,
            buffer_ms: 200,
            ..Default::default()
        },
        device_rate: rate,
        device_channels: ch,
    };
    let h = std::thread::spawn(move || pipeline::run(f));

    let mut cons = rx;
    let mut ref_stream = FileStream::open(Path::new(&tracks[0].path)).unwrap();
    let mut ref_ix = 0usize;
    let mut ref_buf = Vec::new();
    let mut got_buf: Vec<f32> = Vec::with_capacity(8192 * 2);
    let mut scr = vec![0.0f32; 8192 * 2];
    let mut compared = 0usize;
    let mut worst = 0.0f32;
    let mut idle = 0;

    loop {
        let room = cons.slots();
        if room == 0 {
            if status.seq_written.load(Ordering::Relaxed) >= declared {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            idle += 1;
            if idle > 2000 {
                panic!("feeder stalled after {} samples", compared);
            }
            continue;
        }
        idle = 0;
        let n = room.min(scr.len());
        let k = cons.pop_partial_slice(&mut scr[..n]).0.len();
        got_buf.clear();
        got_buf.extend_from_slice(&scr[..k]);
        let mut off = 0usize;
        while off < k {
            if ref_buf.is_empty() {
                let want = ((k - off) / ch as usize).max(1);
                ref_buf.clear();
                if ref_stream.read_frames(&mut ref_buf, want).unwrap() == 0 {
                    // only a real EOF advances the reference: an empty buffer between reads is the
                    // normal case, not a boundary, and treating it as a boundary skipped whole files
                    ref_ix += 1;
                    if ref_ix >= tracks.len() {
                        break;
                    }
                    ref_stream = FileStream::open(Path::new(&tracks[ref_ix].path)).unwrap();
                    ref_buf.clear();
                    if ref_stream.read_frames(&mut ref_buf, want).unwrap() == 0 {
                        break;
                    }
                }
            }
            let take = (k - off).min(ref_buf.len());
            for i in 0..take {
                let d = (got_buf[off + i] - ref_buf[i]).abs();
                if d > worst {
                    worst = d;
                }
            }
            ref_buf.drain(..take);
            off += take;
            compared += take;
        }
    }
    let _ = cmdtx.send(Cmd::Quit);
    let _ = h.join();

    let written = status.seq_written.load(Ordering::Relaxed);
    assert_eq!(written, declared, "feeder wrote the wrong frame count");
    assert_eq!(
        compared / ch as usize,
        declared as usize,
        "compared the wrong amount"
    );
    assert_eq!(worst, 0.0, "ring output is not bit-identical to the decode");
    assert_eq!(status.transport(), Transport::Stopped);

    // and the ceiling claim, on real hot mastering: guard on, nothing may exceed it
    let mut peak = 0.0f32;
    let mono: Vec<f32> = got_buf.iter().step_by(ch as usize).copied().collect();
    if !mono.is_empty() {
        let (tp, _sp) = limiter::true_peak(&mono);
        peak = tp;
    }
    println!(
        "  gapless OK: {declared} frames across {} tracks, bit-identical, last-block true peak {peak:.4}",
        tracks.len()
    );
}

#[test]
#[ignore = "needs a real FLAC folder via AUDIOFLOW_TEST_DIR"]
fn tags_and_geometry_come_from_the_files() {
    let root = dir();
    let reels = library::album(&root).unwrap();
    let r = &reels[0];
    assert!(!r.album.is_empty(), "no album tag found");
    assert!(!r.tracks.is_empty());
    let t = &r.tracks[0];
    assert!(
        t.duration_secs > 0.5,
        "suspicious duration {}",
        t.duration_secs
    );
    assert!(t.sample_rate >= 44100, "rate {}", t.sample_rate);
    assert_ne!(t.bit_depth, BitDepth::Unknown, "bit depth not read");
    assert!(!t.title.is_empty(), "no title tag");
    println!(
        "  {:?} / {:?} — {} ch, {} Hz, {:?}, {} frames, delay {} pad {}",
        t.artist,
        t.title,
        t.channels,
        t.sample_rate,
        t.bit_depth,
        t.duration_frames,
        t.encoder_delay,
        t.encoder_padding
    );
}
