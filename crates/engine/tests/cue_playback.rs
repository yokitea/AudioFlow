//! Playback across a CUE-carved reel: a one-file album must walk its tracks in order.
//!
//! `tests/cue.rs` owns the arithmetic (a sector is 588 samples at 44.1 kHz, not one frame). This one
//! owns what the deck does with the result: it has to open each window in turn and play the image
//! exactly once, instead of sitting on one track and replaying it.

#![cfg(feature = "output")]

use std::sync::atomic::Ordering;

use audioflow_engine::library::album;
use audioflow_engine::model::{EngineConfig, Transport};
use audioflow_engine::pipeline::{self, Cmd, FeedStatus, Feeder, RingHandles};

const RATE: u32 = 44_100;
const CH: usize = 2;
const SECS: usize = 3;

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

#[test]
fn a_cue_reel_plays_each_window_in_order() {
    let dir = std::env::temp_dir().join(format!("audioflow-cueplay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    write_wav(&dir.join("image.wav"));
    std::fs::write(
        dir.join("album.cue"),
        r#"TITLE "Carved"
FILE "image.wav" WAVE
  TRACK 01 AUDIO
    TITLE "One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Two"
    INDEX 01 00:01:00
  TRACK 03 AUDIO
    TITLE "Three"
    INDEX 01 00:02:00
"#,
    )
    .unwrap();

    let reels = album(&dir).unwrap();
    assert_eq!(reels.len(), 1);
    let reel = reels[0].tracks.clone();
    assert_eq!(reel.len(), 3);
    assert_eq!(reel[0].range.unwrap().start, 0);
    assert_eq!(reel[1].range.unwrap().start, 44_100);
    assert_eq!(reel[2].range.unwrap().start, 88_200);
    // three one-second windows, not three slivers and a whole file
    assert_eq!(reel[0].duration_frames, 44_100);
    assert_eq!(reel[1].duration_frames, 44_100);
    assert_eq!(reel[2].duration_frames, 44_100);

    let RingHandles {
        tx,
        mut rx,
        capacity_samples,
    } = RingHandles::new(CH, pipeline::ring_capacity(RATE, 120));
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

    let period = 441usize;
    let mut got: Vec<f32> = Vec::new();
    let mut scratch = vec![0.0f32; period * CH];
    let mut order: Vec<u32> = Vec::new();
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
        if t == Transport::Playing || t == Transport::Eof {
            seen = true;
            // The audible track, not the feeder's decode cursor: the read-ahead reaches the next
            // cue window seconds before the DAC does, and this test is about what is heard. The
            // deck's album position comes from the output callback, which this harness replaces,
            // so the frames taken off the ring are the position.
            let heard = (got.len() / CH) as u64;
            let starts = status.starts.lock().clone();
            let cur = starts.iter().rposition(|&s| s <= heard).unwrap_or(0) as u32;
            if order.last().copied() != Some(cur) {
                order.push(cur);
            }
        }
        if seen && (t == Transport::Eof || t == Transport::Stopped) {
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
            idle < 2_000_000,
            "no frames for {idle} spins: {} delivered, feeder wrote {}, transport {:?}",
            got.len() / CH,
            status.seq_written.load(Ordering::Relaxed),
            status.transport()
        );
    }
    let _ = ctx.send(Cmd::Quit);
    let _ = h.join();

    assert_eq!(
        order,
        vec![0u32, 1, 2],
        "the deck must step through the cue windows in order"
    );
    assert_eq!(
        got.len() / CH,
        RATE as usize * SECS,
        "the whole image must play exactly once"
    );
}
