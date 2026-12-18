//! The read-ahead: the feeder has to be seconds ahead of the device, not milliseconds.
//!
//! The bug this guards against is the one the log caught on real hardware: a FLAC read that took
//! 437 ms while the ring held 250 ms of audio. With no reserve, every such read is silence the
//! listener hears, because the ring is not a cache — it is the entire difference between the disc
//! and the DAC. So the feeder decodes ahead into RAM and hands frames to the ring only as the
//! device takes them. This test checks the shape of that: with a device that takes nothing, the
//! feeder must still have decoded many seconds of audio, and it must not have stuffed them into
//! the ring.

#![cfg(feature = "output")]

use std::sync::atomic::Ordering;

use audioflow_engine::model::{BitDepth, Codec, EngineConfig, Hertz, TrackInfo, Transport};
use audioflow_engine::pipeline::{self, Cmd, FeedStatus, Feeder, RingHandles, AHEAD_MS};

const RATE: u32 = 44_100;
const CH: usize = 2;
/// Long enough that the read-ahead cannot swallow the whole track and leave it looking correct.
const SECS: usize = 30;

fn write_wav(path: &std::path::Path) {
    let frames = RATE as usize * SECS;
    let mut body: Vec<u8> = Vec::with_capacity(frames * CH * 2);
    for i in 0..frames {
        let v = ((i as f32 * 0.01).sin() * 8000.0) as i16;
        for _ in 0..CH {
            body.extend_from_slice(&v.to_le_bytes());
        }
    }
    let mut hdr: Vec<u8> = Vec::new();
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&(36 + body.len() as u32).to_le_bytes());
    hdr.extend_from_slice(b"WAVEfmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes());
    hdr.extend_from_slice(&(CH as u16).to_le_bytes());
    hdr.extend_from_slice(&RATE.to_le_bytes());
    hdr.extend_from_slice(&(RATE * CH as u32 * 2).to_le_bytes());
    hdr.extend_from_slice(&((CH * 2) as u16).to_le_bytes());
    hdr.extend_from_slice(&16u16.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&(body.len() as u32).to_le_bytes());
    std::fs::write(path, [&hdr[..], &body[..]].concat()).expect("write wav");
}

fn track(path: &std::path::Path) -> TrackInfo {
    TrackInfo {
        path: path.to_string_lossy().into_owned(),
        index: 0,
        title: "read-ahead".into(),
        album: "read-ahead".into(),
        codec: Codec::Pcm,
        bit_depth: BitDepth::S16,
        sample_rate: RATE as Hertz,
        channels: CH as u16,
        duration_secs: SECS as f64,
        duration_frames: RATE as u64 * SECS as u64,
        frame_count_exact: true,
        ..Default::default()
    }
}
#[test]
fn the_feeder_decodes_ahead_of_a_device_that_takes_nothing() {
    let dir = std::env::temp_dir().join(format!("audioflow-ahead-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("long.wav");
    write_wav(&wav);
    let reel = vec![track(&wav)];

    let RingHandles {
        tx,
        mut rx,
        capacity_samples,
    } = RingHandles::new(CH, pipeline::ring_capacity(RATE, 120));
    let cap_frames = (capacity_samples / CH) as u64;
    let status = FeedStatus::new();
    let (ctx, crx) = std::sync::mpsc::channel::<Cmd>();
    let feeder = Feeder {
        reel,
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: crx,
        config: EngineConfig {
            limiter_enabled: false,
            ..Default::default()
        },
        device_rate: RATE,
        device_channels: CH as u16,
    };
    let h = std::thread::spawn(move || pipeline::run(feeder));

    // A device that is not taking anything: the feeder may fill the ring, and then it must keep
    // decoding into the read-ahead instead of blocking on the ring or dropping the audio.
    let mut ahead_peak = 0u64;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while std::time::Instant::now() < deadline && ahead_peak < RATE as u64 * 10 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        ahead_peak = ahead_peak.max(status.ahead_frames.load(Ordering::Relaxed));
    }
    let written = status.seq_written.load(Ordering::Relaxed);
    assert!(
        ahead_peak >= RATE as u64 * 10,
        "the read-ahead only reached {} frames ({:.1} s) while the device took nothing",
        ahead_peak,
        ahead_peak as f64 / RATE as f64
    );
    // It has to STOP growing, not merely pass through ten seconds on its way to
    // the whole album. Keep sampling until the value settles: the old version
    // stopped watching exactly when it crossed the lower bound, so an unbounded
    // queue still passed the upper bound below.
    let mut stable = 0u32;
    let mut last = ahead_peak;
    let settle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < settle_deadline && stable < 20 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let value = status.ahead_frames.load(Ordering::Relaxed);
        if value == last {
            stable += 1;
        } else {
            stable = 0;
            last = value;
        }
        ahead_peak = ahead_peak.max(value);
    }
    assert!(
        stable >= 20,
        "the read-ahead never settled (last {:.1} s): the throttle is not holding the decoder",
        ahead_peak as f64 / RATE as f64
    );
    // And it has to stop there. Sleeping for a couple of milliseconds after each block instead of
    // waiting for space lets the decoder run twenty-odd times faster than the device: the reserve
    // then grows to the whole album, and the position counter falls minutes behind the sound. The
    // upper bound is what catches that; the lower bound alone passed while it was happening.
    assert!(
        ahead_peak <= RATE as u64 * 14,
        "the read-ahead grew to {:.1} s: it is not a reserve, it is a transcript",
        ahead_peak as f64 / RATE as f64
    );
    assert!(
        written <= cap_frames + 4096,
        "the feeder wrote {written} frames into a {cap_frames}-frame ring: it is not buffering"
    );
    // A local WAV normally has zero reads past the 80 ms counter threshold. A machine running a
    // full workspace test suite in parallel can still stall one read long enough to be counted, so
    // demand "no pattern" rather than exactly zero: the test is about buffering, not CI load.
    let slow = status.read_slow.load(Ordering::Relaxed);
    assert!(
        slow <= 2,
        "{slow} reads past 80 ms on a local WAV: either the machine is saturated or IO is stalling"
    );

    // Now the device starts taking what it was promised, and the whole file must still come out
    // exactly once, in order, with nothing left behind.
    let mut got: Vec<f32> = Vec::new();
    let mut scratch = vec![0.0f32; 441 * CH];
    let mut idle = 0u32;
    let mut seen = false;
    loop {
        let (v, _) = rx.pop_partial_slice(&mut scratch);
        if v.is_empty() {
            idle += 1;
            std::thread::yield_now();
            if idle.is_multiple_of(500) {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        } else {
            idle = 0;
            got.extend_from_slice(v);
            status
                .seq_consumed
                .store((got.len() / CH) as u64, Ordering::Relaxed);
        }
        let t = status.transport();
        if t == Transport::Playing {
            seen = true;
        }
        if seen && (t == Transport::Eof || t == Transport::Stopped) {
            loop {
                let (v, _) = rx.pop_partial_slice(&mut scratch);
                if v.is_empty() {
                    break;
                }
                got.extend_from_slice(v);
            }
            break;
        }
        assert!(
            idle < 2_000_000,
            "the deck stopped delivering: {idle} idle spins"
        );
    }
    let _ = ctx.send(Cmd::Quit);
    let _ = h.join();

    assert_eq!(
        got.len() / CH,
        RATE as usize * SECS,
        "the read-ahead lost or duplicated audio on the way to the device"
    );
    // Twelve seconds of reserve, by construction; assert it is in the right ballpark so a typo in
    // AHEAD_MS cannot quietly turn the buffer back into a rounding error.
    assert!(
        (9_000..=20_000).contains(&AHEAD_MS),
        "AHEAD_MS = {AHEAD_MS} is not the multi-second reserve this test is about"
    );
}

/// The freeze that shipped in v0.1.0: the deck went dead with PLAY still lit.
///
/// The feeder used to wait for ring space in a nested loop that watched the ring and nothing
/// else. Once the device stopped consuming — a stream dropped for a reload, a stopped deck — that
/// loop could never make progress, and it never came back to the top of the pipeline where
/// `Cmd::Quit` is read. `Player::load_reel` then joined a thread that was never going to leave,
/// on the engine thread that also answers every snapshot request, so the window froze on the last
/// picture it had painted: transport Playing, yellow PLAY, no sound, no way back but a kill.
///
/// Nothing in the old suite could see it because every test either kept draining the ring or quit
/// while the feeder was between blocks. This one fills the read-ahead, consumes nothing at all,
/// and then asks the feeder to leave.
#[test]
fn a_full_ring_and_a_dead_device_do_not_trap_the_quit() {
    let dir = std::env::temp_dir().join(format!("audioflow-quit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("long.wav");
    write_wav(&wav);
    let reel = vec![track(&wav)];

    let RingHandles {
        tx,
        rx: _rx,
        capacity_samples,
    } = RingHandles::new(CH, pipeline::ring_capacity(RATE, 250));
    let status = FeedStatus::new();
    status.set_transport(Transport::Playing);
    let (ctx, crx) = std::sync::mpsc::channel::<Cmd>();
    let quit = ctx.clone();
    let feeder = Feeder {
        reel,
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: crx,
        config: EngineConfig {
            limiter_enabled: false,
            ..Default::default()
        },
        device_rate: RATE,
        device_channels: CH as u16,
    };
    let h = std::thread::spawn(move || pipeline::run(feeder));

    // Let it fill the ring and then the reserve, and take nothing back out. The reserve has to be
    // within a second of its limit, not merely past the ring: the feeder only parks in the wait
    // once the read-ahead is full, and a quit sent while it is still decoding is read at the top of
    // the loop like any other, which would not prove anything. The settle sleep covers the block
    // that is still in flight when the threshold is crossed.
    let cap_frames = (capacity_samples / CH) as u64;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline
        && status.seq_written.load(Ordering::Relaxed) < cap_frames
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        status.seq_written.load(Ordering::Relaxed) >= cap_frames,
        "the ring never filled, so the feeder never had to wait for space"
    );
    // Nothing written for a fifth of a second while the ring is full is the only honest way to say
    // the feeder is parked in the wait. The size of the reserve is not a usable signal: it is
    // written at the top of the wait, so it says nothing about whether the loop is spinning.
    let mut last_written = status.seq_written.load(Ordering::Relaxed);
    let mut quiet = 0;
    let quiet_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while quiet < 10 && std::time::Instant::now() < quiet_deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let written = status.seq_written.load(Ordering::Relaxed);
        if written == last_written {
            quiet += 1;
        } else {
            quiet = 0;
            last_written = written;
        }
    }
    assert!(
        quiet >= 10,
        "the feeder kept writing to a full ring, so it was not parked in the wait"
    );
    // The device is dead on purpose: nothing pops from `rx` from here on.
    let _ = quit.send(Cmd::Quit);
    let stop_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !h.is_finished() && std::time::Instant::now() < stop_deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        h.is_finished(),
        "the feeder ignored the quit for three seconds with a full ring: this is the frozen deck"
    );
    assert!(
        h.join().is_ok(),
        "the feeder thread panicked instead of stopping cleanly"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
