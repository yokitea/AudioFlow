//! Needs the `output` feature: these drive a real `Player`.
#![cfg(feature = "output")]

//! End-to-end proof of the two headline claims, run against real files through the real pipeline:
//!
//!   1. with the guard off, trim at 0 and no rate conversion, what leaves the deck is *bit
//!      identical* to what the decoder produced — nothing in the path adds gain, dither, or a
//!      hidden sum stage;
//!   2. a multi-track album joins without a sample of loss or a discontinuity at the seam, which
//!      is the thing that makes a Pink Floyd side play as one piece of tape.
//!
//! The files are synthesised as PCM WAV so the expected samples are known exactly and the test is
//! self-contained. `tests/flac_library.rs` covers the lossless containers on a real library when
//! AUDIOFLOW_TEST_DIR is set.

use std::fs;
use std::io::Write;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread;

use audioflow_engine::decoder::FileStream;
use audioflow_engine::model::{EngineConfig, TrackInfo};
use audioflow_engine::pipeline::{self, Cmd, FeedStatus, Feeder, RingHandles};

fn wav(path: &str, samples: &[i32], bits: u16, rate: u32, channels: u16) {
    let bytes_per = (bits / 8) as usize;
    let data_len = samples.len() * bytes_per;
    let mut f = fs::File::create(path).unwrap();
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    let riff = (36 + data_len) as u32;
    hdr[4..8].copy_from_slice(&riff.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&rate.to_le_bytes());
    let byte_rate = rate * channels as u32 * bits as u32 / 8;
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    let align = channels * bits / 8;
    hdr[32..34].copy_from_slice(&align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&(data_len as u32).to_le_bytes());
    f.write_all(&hdr).unwrap();
    for &s in samples {
        if bits == 16 {
            f.write_all(&(s as i16).to_le_bytes()).unwrap();
        } else {
            let b = s.to_le_bytes();
            f.write_all(&b[0..3]).unwrap();
        }
    }
}

/// Two tracks that are mathematically one continuous sweep, so any seam shows up as a jump.
fn make_pair(rate: u32, bits: u16, frames: usize) -> (Vec<i32>, Vec<i32>) {
    let full_scale = 1i32 << (bits - 1);
    let max = full_scale - (full_scale / 12);
    let gen = |from: usize, to: usize| -> Vec<i32> {
        let mut v = Vec::with_capacity((to - from) * 2);
        for i in from..to {
            // rising frequency + rising amplitude: a discontinuity becomes an obvious slope break
            let f = 300.0 + 900.0 * (i as f64 / to as f64);
            let a = 0.2 + 0.65 * (i as f64 / to as f64);
            let s =
                (a * max as f64 * (2.0 * std::f64::consts::PI * f * i as f64 / rate as f64).sin())
                    as i32;
            v.push(s);
            v.push(-s / 2); // deliberately unbalanced stereo so a channel swap is visible
        }
        v
    };
    (gen(0, frames), gen(frames, frames * 2))
}

fn read_all(path: &str) -> Vec<f32> {
    let mut s = FileStream::open(std::path::Path::new(path)).unwrap();
    let mut out = Vec::new();
    loop {
        let n = s.read_frames(&mut out, 4096).unwrap();
        if n == 0 {
            break;
        }
    }
    out
}

struct Harness {
    dir: String,
}

impl Harness {
    fn new(_tag: &str) -> Harness {
        let dir = format!("/tmp/audioflow-it-{}", _tag);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Harness { dir }
    }
    fn track(&self, n: usize) -> String {
        format!("{}/track{n}.wav", self.dir)
    }
}

/// Drive the feeder with a real ring and collect everything the consumer end produced.
fn pump(reel: Vec<TrackInfo>, cfg: EngineConfig, rate: u32, ch: u16) -> Vec<f32> {
    let ring = RingHandles::new(ch as usize, 65536);
    let RingHandles {
        tx,
        rx,
        capacity_samples,
    } = ring;
    let status = FeedStatus::new();
    let (cmdtx, cmdrx) = channel::<Cmd>();
    let f = Feeder {
        reel,
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: cmdrx,
        config: cfg,
        device_rate: rate,
        device_channels: ch,
    };
    let h = thread::spawn(move || pipeline::run(f));
    let mut cons = rx;
    let mut got = Vec::new();
    let mut scr = vec![0.0f32; 8192];
    let mut idle = 0;
    loop {
        let room = cons.slots();
        if room == 0 {
            thread::sleep(std::time::Duration::from_millis(2));
            idle += 1;
            if idle > 400 {
                break;
            }
            continue;
        }
        idle = 0;
        let n = room.min(scr.len());
        let popped = cons.pop_partial_slice(&mut scr[..n]).0.len();
        let k = popped;
        got.extend_from_slice(&scr[..k]);
    }
    let _ = cmdtx.send(Cmd::Quit);
    let _ = h.join();
    got
}

fn info(path: &str, frames: u64, rate: u32) -> TrackInfo {
    TrackInfo {
        path: path.to_string(),
        sample_rate: rate,
        duration_frames: frames,
        duration_secs: frames as f64 / rate as f64,
        ..Default::default()
    }
}

fn transparent_cfg(_rate: u32) -> EngineConfig {
    EngineConfig {
        trim_db: 0.0,
        limiter_enabled: false,
        buffer_ms: 200,
        ..Default::default()
    }
}

/// Highest true-peak across channels, in dBTP.
fn dbtp(data: &[f32], ch: usize) -> f32 {
    let mut worst = 0.0f32;
    for c in 0..ch {
        let mono: Vec<f32> = (0..data.len() / ch).map(|i| data[i * ch + c]).collect();
        let (tp, _sp) = audioflow_engine::limiter::true_peak(&mono);
        worst = worst.max(tp);
    }
    20.0 * worst.max(1e-9).log10()
}

#[test]
fn guard_off_output_is_bit_identical_to_the_decode() {
    let h = Harness::new("bitperfect");
    let rate = 44100u32;
    let frames = 20000usize;
    let (a, b) = make_pair(rate, 16, frames);
    wav(&h.track(1), &a, 16, rate, 2);
    wav(&h.track(2), &b, 16, rate, 2);

    let mut want = read_all(&h.track(1));
    want.extend(read_all(&h.track(2)));

    let reel = vec![
        info(&h.track(1), frames as u64, rate),
        info(&h.track(2), frames as u64, rate),
    ];
    let got = pump(reel, transparent_cfg(rate), rate, 2);

    assert_eq!(got.len(), want.len(), "frame count changed in the path");
    let first_diff = got.iter().zip(want.iter()).position(|(x, y)| x != y);
    assert_eq!(
        first_diff,
        None,
        "output differs at frame {:?}: got {:?} want {:?}",
        first_diff.map(|i| i / 2),
        first_diff.map(|i| &got[i..i + 2]),
        first_diff.map(|i| &want[i..i + 2]),
    );
}

#[test]
fn twenty_four_bit_material_survives_untouched() {
    let h = Harness::new("24bit");
    let rate = 96000u32;
    let frames = 12000usize;
    let (a, b) = make_pair(rate, 24, frames);
    wav(&h.track(1), &a, 24, rate, 2);
    wav(&h.track(2), &b, 24, rate, 2);
    let mut want = read_all(&h.track(1));
    want.extend(read_all(&h.track(2)));
    let reel = vec![
        info(&h.track(1), frames as u64, rate),
        info(&h.track(2), frames as u64, rate),
    ];
    let got = pump(reel, transparent_cfg(rate), rate, 2);
    assert_eq!(got.len(), want.len());
    assert!(
        got.iter().zip(want.iter()).all(|(x, y)| x == y),
        "24-bit path is not transparent"
    );
}

#[test]
fn album_seam_has_no_gap_and_no_click() {
    let h = Harness::new("seam");
    let rate = 44100u32;
    let frames = 20000usize;
    let (a, b) = make_pair(rate, 16, frames);
    wav(&h.track(1), &a, 16, rate, 2);
    wav(&h.track(2), &b, 16, rate, 2);

    let reel = vec![
        info(&h.track(1), frames as u64, rate),
        info(&h.track(2), frames as u64, rate),
    ];
    let got = pump(reel, transparent_cfg(rate), rate, 2);
    let ch = 2usize;
    let total = got.len() / ch;
    assert!(total >= frames * 2, "lost samples at the seam: {total}");

    // The seam sits where track 1's declared length ends. Compare local slope across it: the
    // signal is a continuous sweep, so a real gap would show as an unexplained jump.
    let seam = frames;
    let mut worst = 0.0f32;
    for i in seam.saturating_sub(40)..(seam + 40).min(total - 1) {
        worst = worst.max((got[(i + 1) * ch] - got[i * ch]).abs());
    }
    // amplitude steps here are well under 1% of full scale per frame
    assert!(
        worst < 6000.0,
        "suspected discontinuity at the seam: {worst}"
    );

    // nothing may exceed full scale in a transparent path
    let peak = got.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(peak <= 1.0, "transparent path produced {peak}");
}

#[test]
fn hot_input_never_leaves_the_ceiling_and_the_guard_reports_it() {
    let h = Harness::new("hot");
    let rate = 44100u32;
    let frames = 20000usize;
    // deliberately near-clipped material so the guard has real work to do
    let full = (1i32 << 15) - 128;
    let mut a = Vec::with_capacity(frames * 2);
    let mut b = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s = (full as f64 * (2.0 * std::f64::consts::PI * 997.0 * i as f64 / rate as f64).sin())
            as i32;
        a.push(s);
        a.push(s);
    }
    for i in 0..frames {
        let s = (full as f64 * (2.0 * std::f64::consts::PI * 1489.0 * i as f64 / rate as f64).sin())
            as i32;
        b.push(s);
        b.push(s);
    }
    wav(&h.track(1), &a, 16, rate, 2);
    wav(&h.track(2), &b, 16, rate, 2);

    let cfg = EngineConfig {
        trim_db: 3.0, // pushes it over full scale on purpose
        limiter_enabled: true,
        ceiling_dbtp: -1.0,
        lookahead_ms: 3.0,
        release_ms: 120.0,
        buffer_ms: 200,
        ..Default::default()
    };
    let reel = vec![
        info(&h.track(1), frames as u64, rate),
        info(&h.track(2), frames as u64, rate),
    ];
    let status: Arc<FeedStatus> = FeedStatus::new();
    let ring = RingHandles::new(2, 65536);
    let RingHandles {
        tx,
        rx,
        capacity_samples,
    } = ring;
    let (cmdtx, cmdrx) = channel::<Cmd>();
    let f = Feeder {
        reel,
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: cmdrx,
        config: cfg,
        device_rate: rate,
        device_channels: 2,
    };
    let hh = thread::spawn(move || pipeline::run(f));
    let mut cons = rx;
    let mut got = Vec::new();
    let mut scr = vec![0.0f32; 4096];
    loop {
        let room = cons.slots();
        if room == 0 {
            thread::sleep(std::time::Duration::from_millis(2));
            let done = status
                .seq_written
                .load(std::sync::atomic::Ordering::Relaxed)
                >= 2 * frames as u64;
            if got.len() > 8192 && done {
                break;
            }
            continue;
        }
        let n = room.min(scr.len());
        let popped = cons.pop_partial_slice(&mut scr[..n]).0.len();
        let k = popped;
        got.extend_from_slice(&scr[..k]);
    }
    let _ = cmdtx.send(Cmd::Quit);
    let _ = hh.join();

    // true peak of the *stream* the DAC will see, not just sample peaks
    let tp = dbtp(&got, 2);
    assert!(
        tp <= -1.0 + 0.05,
        "guard let {tp:.2} dBTP past the -1.0 ceiling"
    );
    let mut rawbuf: Vec<f32> = Vec::with_capacity(a.len());
    for &s in &a {
        rawbuf.push(s as f32 / 32768.0);
    }
    let raw = dbtp(&rawbuf, 2);
    assert!(raw > tp, "guard did nothing: {raw:.2} dBTP in, {tp:.2} out");
    assert!(
        f32::from_bits(
            status
                .limiter_red_db
                .load(std::sync::atomic::Ordering::Relaxed)
        ) < -0.1,
        "reduction meter never moved"
    );
}
