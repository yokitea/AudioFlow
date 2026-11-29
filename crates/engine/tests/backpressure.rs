//! Backpressure test: a device that pulls the ring in small pieces must never cost the listener a
//! single frame.
//!
//! The real bug this guards against: the feed loop compared its own frame count against a ring
//! capacity measured in samples, so on a stereo device it kept writing past full. The partial push
//! accepted what fitted and the rest of the block was thrown away. Music came out with holes in it
//! — sped up, shredded, unrecognisable — while every counter in the deck still read exactly right,
//! because the position advanced only by the frames that were accepted.
//!
//! Nothing here needs audio hardware. The consumer drains the ring in device-sized bites and
//! concatenates them; if a frame were dropped, everything after the hole would shift and the
//! comparison would fail.

use std::sync::atomic::Ordering;

use audioflow_engine::decoder::Source;
use audioflow_engine::model::{
    BitDepth, Codec, EngineConfig, FramePos, Hertz, TrackInfo, Transport,
};
use audioflow_engine::pipeline::{self, Cmd, FeedStatus, Feeder, RingHandles};
use audioflow_engine::resampler::Resampler;

fn src_rate() -> Hertz {
    std::env::var("BP_SRC")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(192_000)
}
fn dev_rate() -> Hertz {
    std::env::var("BP_DEV")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(96_000)
}
const CH: usize = 2;
const TRACK_SECS: u64 = 2;

/// A 440 Hz sine at -20 dBFS, phase continuous across the whole reel: a dropped frame shows up as a
/// phase jump, not as a rounding difference.
fn write_wav(path: &std::path::Path, start_frame: FramePos, frames: FramePos) {
    let n = frames as usize;
    let mut body = Vec::with_capacity(n * 6);
    for i in 0..n {
        let f = start_frame as f64 + i as f64;
        let v = 0.1 * (2.0 * std::f64::consts::PI * 440.0 * f / src_rate() as f64).sin() as f32;
        let s = (v * 8_388_607.0).round() as i32;
        let b = s.to_le_bytes();
        for _ in 0..CH {
            body.extend_from_slice(&b[..3]);
        }
    }
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&((36 + body.len()) as u32).to_le_bytes());
    hdr.extend_from_slice(b"WAVEfmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes());
    hdr.extend_from_slice(&(CH as u16).to_le_bytes());
    hdr.extend_from_slice(&(src_rate() as u32).to_le_bytes());
    hdr.extend_from_slice(&((src_rate() as u32) * CH as u32 * 3).to_le_bytes());
    hdr.extend_from_slice(&((CH * 3) as u16).to_le_bytes());
    hdr.extend_from_slice(&24u16.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&(body.len() as u32).to_le_bytes());
    std::fs::write(path, [&hdr[..], &body[..]].concat()).expect("write wav");
}

fn track(index: usize, path: &std::path::Path) -> TrackInfo {
    TrackInfo {
        path: path.to_string_lossy().into_owned(),
        index: index as u32,
        title: format!("bp{index}"),
        album: "backpressure".into(),
        codec: Codec::Pcm,
        bit_depth: BitDepth::S24,
        sample_rate: src_rate(),
        channels: CH as u16,
        duration_secs: (src_rate() as u64 * TRACK_SECS) as f64 / src_rate() as f64,
        duration_frames: src_rate() as u64 * TRACK_SECS,
        frame_count_exact: true,
        ..Default::default()
    }
}

/// What the device should receive: the same material through the same resampler, in one pass, with
/// no ring and no thread in the way.
fn reference(reel: &[TrackInfo]) -> Vec<f32> {
    // The pipeline only builds a resampler when the rates differ, so neither may the reference.
    let mut r = if src_rate() == dev_rate() {
        None
    } else {
        Some(Resampler::new(src_rate(), dev_rate(), CH).expect("resampler"))
    };
    let mut out = Vec::new();
    for t in reel {
        let mut src = Source::open(t).expect("open source");
        let mut buf = Vec::new();
        while src.read_frames(&mut buf, 4096).unwrap_or(0) > 0 {
            let frames = buf.len() / CH;
            match r.as_mut() {
                Some(r) => {
                    let mut o = Vec::new();
                    r.process(&buf[..frames * CH], frames, &mut o);
                    out.extend_from_slice(&o);
                }
                None => out.extend_from_slice(&buf[..frames * CH]),
            }
            buf.clear();
        }
    }
    if let Some(r) = r.as_mut() {
        let mut tail = Vec::new();
        let n = r.flush(&mut tail);
        out.extend_from_slice(&tail[..n * CH]);
    }
    out
}

#[test]
fn a_device_that_pulls_in_bites_costs_no_frames() {
    let dir = std::env::temp_dir().join(format!("audioflow-bp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<_> = (0..2)
        .map(|i| {
            let p = dir.join(format!("bp{i}.wav"));
            let tf = src_rate() as u64 * TRACK_SECS;
            write_wav(&p, (i as u64) * tf, tf);
            p
        })
        .collect();
    let reel: Vec<_> = paths.iter().enumerate().map(|(i, p)| track(i, p)).collect();

    let rings = RingHandles::new(CH, pipeline::ring_capacity(dev_rate(), 120));
    let RingHandles {
        tx,
        mut rx,
        capacity_samples,
    } = rings;
    let status = FeedStatus::new();
    let (ctx, crx) = std::sync::mpsc::channel::<Cmd>();
    let feeder = Feeder {
        reel: reel.clone(),
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: crx,
        config: EngineConfig {
            limiter_enabled: false,
            ..Default::default()
        },
        device_rate: dev_rate(),
        device_channels: CH as u16,
    };
    let h = std::thread::spawn(move || pipeline::run(feeder));

    // Consume like a DAC: one hardware period at a time, and tell the feeder what was taken the way
    // the output callback does. Draining whatever is available each pass means this test cannot be
    // the reason the ring runs dry, so any shortfall belongs to the pipeline.
    let period = 480usize; // 5 ms at 96 kHz
    let mut got: Vec<f32> = Vec::new();
    let mut scratch = vec![0.0f32; period * CH];
    let mut idle_spins = 0u32;
    let mut seen_playing = false;
    loop {
        let (v, _) = rx.pop_partial_slice(&mut scratch);
        if v.is_empty() {
            idle_spins += 1;
            std::thread::yield_now();
            if idle_spins.is_multiple_of(500) {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        } else {
            idle_spins = 0;
            got.extend_from_slice(v);
            status
                .seq_consumed
                .store((got.len() / CH) as u64, Ordering::Relaxed);
        }
        let t = status.transport();
        // A fresh FeedStatus starts out Stopped and the feed thread promotes it to Playing a moment
        // later, so "stopped" only counts as the end once playback was seen to be running.
        if t == Transport::Playing {
            seen_playing = true;
        }
        if seen_playing && (t == Transport::Eof || t == Transport::Stopped) {
            loop {
                let (v, _) = rx.pop_partial_slice(&mut scratch);
                if v.is_empty() {
                    break;
                }
                got.extend_from_slice(v);
                status
                    .seq_consumed
                    .store((got.len() / CH) as u64, Ordering::Relaxed);
            }
            break;
        }
        assert!(
            idle_spins < 2_000_000,
            "no frames arrived for {} spins: {} delivered, feeder wrote {}, transport {:?}, ring {} samples",
            idle_spins,
            got.len() / CH,
            status.seq_written.load(Ordering::Relaxed),
            status.transport(),
            rx.slots()
        );
    }
    // The feed thread lives until it is told to stop, exactly as it does in the deck.
    let _ = ctx.send(Cmd::Quit);
    let _ = h.join();

    let written = status.seq_written.load(Ordering::Relaxed) as usize;
    let want = reference(&reel);
    assert!(
        !want.is_empty(),
        "the reference pass produced nothing — the test is broken"
    );
    assert_eq!(
        got.len() / CH,
        written,
        "the consumer saw {} frames while the feeder wrote {written} — the ring lost data",
        got.len() / CH
    );

    let first_bad = (0..got.len().min(want.len()))
        .find(|&i| (got[i] - want[i]).abs() > 1e-6)
        .unwrap_or(usize::MAX);
    if first_bad != usize::MAX {
        let i = first_bad;
        // A run of near-zero samples at a join means the filter was restarted: the music is still
        // there, it just arrives late and shaped by an impulse nobody asked for.
        let nz = (i..got.len()).find(|&k| got[k].abs() > 1e-4);
        match nz {
            Some(v) if v - i > CH => println!(
                "{} frames of settled-to-zero output after the join at frame {}",
                (v - i) / CH,
                i / CH
            ),
            _ => {}
        }
        for k in (i.saturating_sub(4))..(i + 12).min(got.len()) {
            println!(
                "  [{k:>8}] got {:>12.8}  want {:>12.8}  src {}",
                got[k],
                want[k],
                if k == i { "<-- first diff" } else { "" }
            );
        }
    }
    assert_eq!(
        first_bad,
        usize::MAX,
        "diverges from the reference at device frame {} — {} frames delivered against {} expected, \
         audio was dropped when the ring filled",
        first_bad / CH,
        got.len() / CH,
        want.len() / CH
    );
    assert_eq!(
        got.len(),
        want.len(),
        "delivered {} samples against {} — frames went missing",
        got.len(),
        want.len()
    );
    std::fs::remove_dir_all(&dir).ok();
}
/// A real DAC pulls a few hundred frames every few milliseconds. The feeder is faster than that, so
/// the ring is full most of the time and every push is partial. This is the case the fast-draining
/// test above cannot reach: with a consumer that takes everything at once the ring never fills.
///
/// The regression it guards: the feeder read the next block while the previous block's tail was
/// still waiting for room, and the freshly processed block was then dropped on the floor. A 20 s
/// track was decoded end to end in about three seconds and the deck played a shredded handful of
/// fragments before falling silent at an artificial end-of-file.
#[test]
fn a_slow_device_never_has_a_block_thrown_away() {
    let dir = std::env::temp_dir().join(format!("audioflow-bp-slow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("slow0.wav");
    let tf = src_rate() as u64 * TRACK_SECS;
    write_wav(&path, 0, tf);
    let reel = vec![track(0, &path)];

    let RingHandles {
        tx,
        mut rx,
        capacity_samples,
    } = RingHandles::new(CH, pipeline::ring_capacity(dev_rate(), 120));
    let status = FeedStatus::new();
    let (ctx, crx) = std::sync::mpsc::channel::<Cmd>();
    let feeder = Feeder {
        reel: reel.clone(),
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: crx,
        config: EngineConfig {
            limiter_enabled: false,
            ..Default::default()
        },
        device_rate: dev_rate(),
        device_channels: CH as u16,
    };
    let h = std::thread::spawn(move || pipeline::run(feeder));

    // One small period at a time, slower than the producer so the ring actually fills. The old
    // code dropped a block on almost every pass from then on.
    let period = 64usize;
    let mut got: Vec<f32> = Vec::new();
    let mut scratch = vec![0.0f32; period * CH];
    let mut idle_spins = 0u32;
    let mut seen_playing = false;
    loop {
        let (v, _) = rx.pop_partial_slice(&mut scratch);
        let frames = v.len() / CH;
        if frames == 0 {
            idle_spins += 1;
            std::thread::sleep(std::time::Duration::from_micros(100));
        } else {
            idle_spins = 0;
            got.extend_from_slice(v);
            status
                .seq_consumed
                .store((got.len() / CH) as u64, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_micros(250));
        }
        let t = status.transport();
        if t == Transport::Playing {
            seen_playing = true;
        }
        if seen_playing && matches!(t, Transport::Eof | Transport::Stopped) {
            break;
        }
        assert!(
            idle_spins < 60_000,
            "no frames for {} spins: {} delivered, feeder wrote {}, ring {} samples",
            idle_spins,
            got.len() / CH,
            status.seq_written.load(Ordering::Relaxed),
            rx.slots()
        );
    }
    let _ = ctx.send(Cmd::Quit);
    let _ = h.join();

    let want = reference(&reel);
    assert_eq!(
        got.len(),
        want.len(),
        "delivered {} frames against {} expected — blocks were dropped while the ring was full",
        got.len() / CH,
        want.len() / CH
    );
    let first_bad = (0..got.len())
        .find(|&i| (got[i] - want[i]).abs() > 1e-6)
        .unwrap_or(usize::MAX);
    assert_eq!(
        first_bad,
        usize::MAX,
        "audio diverges from the reference at device frame {} — a block was lost",
        first_bad / CH
    );
    std::fs::remove_dir_all(&dir).ok();
}
