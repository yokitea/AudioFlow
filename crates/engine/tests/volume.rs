//! The volume knob is a gain stage, so it gets the same treatment as the trim and the guard: what
//! the device receives is compared against a single-pass reference, sample for sample.
//!
//! Two claims are checked here. At 0 dB the knob is a wire (the output is the decode, untouched).
//! Below it, every sample is scaled by exactly `db_to_lin`, and the deck stops claiming BIT PERFECT
//! because the samples leaving it are no longer the ones on the file.

use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;

use audioflow_engine::decoder::Source;
use audioflow_engine::model::{
    db_to_lin, volume_db_clamped, BitDepth, Codec, EngineConfig, FramePos, Hertz, TrackInfo,
    Transport,
};
use audioflow_engine::pipeline::{self, Cmd, FeedStatus, Feeder, RingHandles};

const CH: usize = 2;
const RATE: Hertz = 96_000;
const SECS: u64 = 1;

fn write_wav(path: &std::path::Path, frames: FramePos) {
    let n = frames as usize;
    let mut body = Vec::with_capacity(n * 6);
    for i in 0..n {
        let v = 0.1 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / RATE as f64).sin() as f32;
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
    hdr.extend_from_slice(&RATE.to_le_bytes());
    hdr.extend_from_slice(&(RATE * CH as u32 * 3).to_le_bytes());
    hdr.extend_from_slice(&((CH * 3) as u16).to_le_bytes());
    hdr.extend_from_slice(&24u16.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&(body.len() as u32).to_le_bytes());
    std::fs::write(path, [&hdr[..], &body[..]].concat()).expect("write wav");
}

fn track(path: &std::path::Path) -> TrackInfo {
    TrackInfo {
        path: path.to_string_lossy().into_owned(),
        index: 0,
        title: "volume".into(),
        album: "volume".into(),
        codec: Codec::Pcm,
        bit_depth: BitDepth::S24,
        sample_rate: RATE,
        channels: CH as u16,
        duration_secs: SECS as f64,
        duration_frames: RATE as u64 * SECS,
        frame_count_exact: true,
        ..Default::default()
    }
}

/// One pass with no ring, no thread and no guard: what the file actually says.
fn reference(t: &TrackInfo) -> Vec<f32> {
    let mut src = Source::open(t).expect("open source");
    let mut out = Vec::new();
    let mut buf = Vec::new();
    while src.read_frames(&mut buf, 4096).unwrap_or(0) > 0 {
        out.extend_from_slice(&buf);
        buf.clear();
    }
    out
}

/// Run the real feeder at `volume_db` and return everything the device pulled out of the ring.
fn played_at(volume_db: f32) -> (Vec<f32>, Vec<f32>, Arc<FeedStatus>) {
    let dir = std::env::temp_dir().join(format!(
        "audioflow-vol-{}-{}",
        std::process::id(),
        volume_db as i64
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tone.wav");
    write_wav(&path, RATE as u64 * SECS);
    let t = track(&path);

    let RingHandles {
        tx,
        mut rx,
        capacity_samples,
    } = RingHandles::new(CH, pipeline::ring_capacity(RATE, 120));
    let status = FeedStatus::new();
    status.set_volume_db(volume_db);
    let (ctx, crx) = mpsc::channel::<Cmd>();
    let config = EngineConfig {
        limiter_enabled: false,
        volume_db,
        ..Default::default()
    };
    // Announce the config explicitly: the feeder publishes the facts on a command, and the test
    // needs to read them, not just hear the right samples.
    let _ = ctx.send(Cmd::Config(config));
    let feeder = Feeder {
        reel: vec![t.clone()],
        status: status.clone(),
        producer: tx,
        ring_capacity_samples: capacity_samples,
        rx: crx,
        config,
        device_rate: RATE,
        device_channels: CH as u16,
    };
    let h = std::thread::spawn(move || pipeline::run(feeder));

    let period = 480usize;
    let mut got: Vec<f32> = Vec::new();
    let mut scratch = vec![0.0f32; period * CH];
    let mut seen_playing = false;
    loop {
        let (v, _) = rx.pop_partial_slice(&mut scratch);
        if !v.is_empty() {
            got.extend_from_slice(v);
            status
                .seq_consumed
                .store((got.len() / CH) as u64, Ordering::Relaxed);
        } else {
            std::thread::yield_now();
        }
        let tr = status.transport();
        if tr == Transport::Playing {
            seen_playing = true;
        }
        if seen_playing && (tr == Transport::Eof || tr == Transport::Stopped) {
            loop {
                let (v, _) = rx.pop_partial_slice(&mut scratch);
                if v.is_empty() {
                    break;
                }
                got.extend_from_slice(v);
            }
            break;
        }
    }
    let _ = ctx.send(Cmd::Quit);
    let _ = h.join();
    // The callback applies the listening gain on the frames it hands to the device. This test
    // drains the ring directly, so apply the same atomic gain here to measure what the DAC sees.
    let gain = status.volume_gain();
    if gain != 1.0 {
        for s in &mut got {
            *s *= gain;
        }
    }
    (got, reference(&t), status)
}

#[test]
fn unity_volume_leaves_every_sample_alone() {
    let (got, want, status) = played_at(0.0);
    assert!(!want.is_empty(), "reference decoded nothing");
    assert_eq!(got.len(), want.len(), "frame count changed at unity volume");
    let bad = (0..want.len()).find(|&i| got[i] != want[i]);
    assert!(
        bad.is_none(),
        "sample {bad:?} differs from the decode at 0 dB"
    );
    let facts = *status.facts.lock();
    assert!(!facts.volume_applied, "0 dB reported as volume applied");
    assert!(
        facts.bit_perfect,
        "0 dB with no guard and no resampler must stay bit-perfect"
    );
}

#[test]
fn the_knob_scales_every_sample_by_exactly_its_db() {
    let (got, want, status) = played_at(-12.0);
    let g = db_to_lin(-12.0);
    assert_eq!(got.len(), want.len());
    let mut worst = 0.0f32;
    for i in 0..want.len() {
        worst = worst.max((got[i] - want[i] * g).abs());
    }
    assert!(
        worst < 1e-7,
        "-12 dB was not a clean multiply: worst error {worst:e}"
    );
    let facts = *status.facts.lock();
    assert!(
        facts.volume_applied,
        "volume was not reported as volume applied"
    );
    assert!(!facts.gain_applied, "the volume was blamed on the trim");
    assert!(
        !facts.bit_perfect,
        "the lamp still claimed BIT PERFECT with the knob down"
    );
}

#[test]
fn the_knob_only_attenuates() {
    assert_eq!(volume_db_clamped(3.0), 0.0, "boost must be refused");
    assert_eq!(volume_db_clamped(-12.0), -12.0);
    assert_eq!(volume_db_clamped(-500.0), -60.0, "the floor is -60 dB");
    assert_eq!(volume_db_clamped(f32::NAN), 0.0);
    let down = EngineConfig {
        limiter_enabled: false,
        volume_db: -6.0,
        ..Default::default()
    };
    assert!(!down.is_passive(), "a moved knob is not a passive config");
    let unity = EngineConfig {
        limiter_enabled: false,
        ..Default::default()
    };
    assert!(unity.is_passive());
}

/// A preference file is just JSON on disk: every numeric field can arrive as NaN, a boost, a
/// ceiling above full scale, or zero where a duration belongs. `sanitize` is the door that turns
/// those into values the engine can actually honour.
#[test]
fn a_hand_edited_config_is_sanitised() {
    use audioflow_engine::model::{BUFFER_MIN_MS, CEILING_MIN_DBTP, TRIM_MAX_DB};
    let raw = EngineConfig {
        trim_db: f32::NAN,
        volume_db: 6.0,
        ceiling_dbtp: 3.0,
        lookahead_ms: 0.0,
        release_ms: -5.0,
        vu_reference_db: f32::INFINITY,
        buffer_ms: 0,
        ..Default::default()
    };
    let c = raw.sanitize();
    assert_eq!(c.trim_db, 0.0, "NaN trim falls back to the default");
    assert_eq!(
        c.volume_db, 0.0,
        "a boost is refused at the config door too"
    );
    assert_eq!(c.ceiling_dbtp, 0.0, "a ceiling above full scale is clamped");
    assert_eq!(c.lookahead_ms, 0.5);
    assert_eq!(c.release_ms, 1.0);
    assert_eq!(c.vu_reference_db, -18.0, "an infinite reference falls back");
    assert_eq!(c.buffer_ms, BUFFER_MIN_MS);
    assert!(c.ceiling_dbtp >= CEILING_MIN_DBTP);
    assert!(c.trim_db <= TRIM_MAX_DB);
}
