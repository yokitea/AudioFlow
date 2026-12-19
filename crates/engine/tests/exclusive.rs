//! The EXCL button's promise on Windows, checked against a real device: either the deck really
//! holds WASAPI exclusive access, or it says why it does not - never a lamp that lies and never a
//! load that fails because a mode was refused.
//!
//! `#[ignore]`: it opens a real output device (and takes it exclusively when the device allows
//! it), so it is run by hand:
//!
//!     cargo test -p audioflow-engine --test exclusive -- --ignored --nocapture
//!
//! Two copies racing for the same device is a different story, and a correct one: while a
//! process holds the endpoint exclusively, Windows refuses *shared* mode too, so the loser has
//! nothing to fall back to and `load_reel` reports both facts - the same bargain the macOS hog
//! makes when a hogged device refuses the shared stream as well.
#![cfg(all(feature = "output", windows))]

use std::fs;
use std::io::Write;
use std::time::{Duration, Instant};

use audioflow_engine::model::{EngineConfig, Transport};
use audioflow_engine::Player;

/// A second of stereo PCM, written by hand so the test has no fixture to keep in sync.
fn write_wav(path: &std::path::Path, rate: u32, frames: usize) {
    let samples: Vec<i32> = (0..frames * 2)
        .map(|i| {
            let t = i as f64 / 2.0 / rate as f64;
            ((0.25 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) * 8_388_607.0) as i32
        })
        .collect();
    let data_len = samples.len() * 2;
    let mut f = fs::File::create(path).unwrap();
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&((36 + data_len) as u32).to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    hdr[22..24].copy_from_slice(&2u16.to_le_bytes());
    hdr[24..28].copy_from_slice(&rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&(rate * 4).to_le_bytes());
    hdr[32..34].copy_from_slice(&4u16.to_le_bytes());
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&(data_len as u32).to_le_bytes());
    f.write_all(&hdr).unwrap();
    for s in samples {
        f.write_all(&(s as i16).to_le_bytes()).unwrap();
    }
}

#[test]
#[ignore = "takes exclusive access of a real output device; run with --ignored"]
fn windows_exclusive_stream_opens_or_says_why() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // Per-process, so two runs racing for the same device do not write over each other's tone.
    let dir = std::env::temp_dir().join(format!("audioflow-exclusive-it-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tone.wav");
    // 44.1 kHz by default; AUDIOFLOW_RATE reproduces the rate a specific endpoint struggles
    // with (a 96 kHz plan on an onboard codec, for instance).
    let rate: u32 = std::env::var("AUDIOFLOW_RATE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(44_100);
    let frames = rate as usize; // one second
    write_wav(&path, rate, frames);

    let reel = vec![audioflow_engine::library::inspect(&path, 1).expect("inspect the tone")];
    let mut p = Player::new();
    // Pin the device when testing a specific DAC; otherwise the default endpoint answers.
    if let Ok(id) = std::env::var("AUDIOFLOW_DEVICE") {
        p.set_device(&id).ok();
    }
    p.set_config(EngineConfig {
        exclusive: true,
        ..Default::default()
    })
    .expect("storing the preference must not need a stream");

    // The load itself is part of the contract: a refused exclusive mode falls back to shared
    // playback instead of failing the album.
    p.load_reel(&reel)
        .expect("exclusive mode must not fail the load");
    let st = p.deck_state();
    assert!(
        st.exclusive || st.exclusive_error.is_some(),
        "the deck must either hold exclusive access or say why it does not"
    );
    match &st.exclusive_error {
        Some(e) => assert!(!e.trim().is_empty(), "a refusal must carry a reason"),
        None => assert!(st.exclusive, "no refusal means the device is held"),
    }
    println!(
        "exclusive: {}, error: {:?}",
        st.exclusive, st.exclusive_error
    );

    // Whichever branch was taken, the stream must actually render: the exclusive render thread
    // (new code) and the shared cpal path both have to move the tape.
    p.play().expect("play");
    let start = Instant::now();
    let mut pos = 0u64;
    while start.elapsed() < Duration::from_millis(1500) {
        std::thread::sleep(Duration::from_millis(100));
        pos = p.deck_state().album_position_frames;
        if pos > 0 {
            break;
        }
    }
    assert!(
        pos > 0,
        "no frames consumed in {:?} - the stream is not rendering",
        start.elapsed()
    );
    let st = p.deck_state();
    assert_ne!(
        st.transport,
        Transport::Stopped,
        "the deck stopped by itself"
    );
    p.stop().ok();
}
