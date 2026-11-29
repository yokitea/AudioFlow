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
    assert_eq!(
        status.read_slow.load(Ordering::Relaxed),
        0,
        "a local WAV should never look like a slow read"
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
