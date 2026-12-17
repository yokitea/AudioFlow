//! Headless playback smoke test: open a real file, play it to the default device, and report what
//! the engine says it did. Useful for CI-less machines and for answering "is it actually making
//! sound" without a UI.
//!
//!     cargo run -p audioflow-engine --release --example play -- <file.flac> [seconds]
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use audioflow_engine::library::inspect;
use audioflow_engine::model::EngineConfig;
use audioflow_engine::Player;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| {
        eprintln!("usage: play <audio file | album folder> [seconds]");
        std::process::exit(2);
    });
    let secs: f64 = args.next().map(|s| s.parse().unwrap_or(3.0)).unwrap_or(3.0);

    // A folder becomes a reel, so this can show what happens at the joins between tracks — the
    // place where a restarted filter or a dropped block turns up as a click or a hole.
    let reel: Vec<audioflow_engine::TrackInfo> = if Path::new(&path).is_dir() {
        match audioflow_engine::library::album(Path::new(&path)) {
            Ok(r) => r
                .into_iter()
                .next()
                .map(|reel| reel.tracks)
                .unwrap_or_default(),
            Err(e) => {
                eprintln!("cannot read album {path}: {e}");
                std::process::exit(1);
            }
        }
    } else {
        match inspect(Path::new(&path), 1) {
            Ok(i) => vec![i],
            Err(e) => {
                eprintln!("cannot inspect {path}: {e}");
                std::process::exit(1);
            }
        }
    };
    let info = reel[0].clone();
    println!(
        "{} — {} Hz, {} ch, {:?}, {} frames ({:.2} s)",
        if reel.len() > 1 {
            format!("{} tracks, first: {}", reel.len(), info.title)
        } else {
            info.title.clone()
        },
        info.sample_rate,
        info.channels,
        info.bit_depth,
        info.duration_frames,
        info.duration_secs
    );

    let mut p = Player::new();
    // Pin the output when testing a device mode: taking hog on the default makes macOS move
    // the default elsewhere, which would silently test a different device.
    if let Ok(id) = std::env::var("AUDIOFLOW_DEVICE") {
        p.set_device(&id).ok();
    }
    println!(
        "device: {:?}",
        p.devices()
            .iter()
            .find(|d| d.is_default)
            .map(|d| d.name.clone())
    );
    // Config first, so AUDIOFLOW_EXCL exercises the load path's exclusive fallback too
    // (the device may already be hogged by another instance).
    p.set_config(EngineConfig {
        buffer_ms: 120,
        // Headless check of the exclusive path: AUDIOFLOW_EXCL=1 takes hog mode on the output
        // device, logs the device period actually running, and releases it on exit.
        exclusive: std::env::var_os("AUDIOFLOW_EXCL").is_some(),
        ..Default::default()
    })
    .ok();
    if let Err(e) = p.load_reel(&reel) {
        eprintln!("load failed: {e}");
        std::process::exit(1);
    }
    if let Err(e) = p.play() {
        eprintln!("play failed: {e}");
        std::process::exit(1);
    }

    let start = std::time::Instant::now();
    let mut last = 0u64;
    let mut stalled = 0;
    while start.elapsed().as_secs_f64() < secs {
        std::thread::sleep(Duration::from_millis(100));
        let st = p.deck_state();
        let m = p.meters();
        let pos = st.album_position_frames;
        if pos == last {
            stalled += 1;
        } else {
            stalled = 0;
        }
        last = pos;
        if stalled > 30 {
            eprintln!("position stopped advancing at {pos} frames");
            break;
        }
        print!(
            "\r  pos {:>10} frames  {:>6.2} s   VU {:>6.1}/{:>6.1} dBFS   TP {:>6.1}/{:>6.1}   GR {:>5.2} dB   {}",
            pos,
            st.elapsed_secs,
            m.vu_l,
            m.vu_r,
            m.true_peak_l,
            m.true_peak_r,
            m.gain_reduction_db,
            if p.facts().bit_perfect { "BIT-PERFECT" } else { "processed" }
        );
        std::io::stdout().flush().ok();
    }
    println!();
    let st = p.deck_state();
    let f = p.facts();
    println!(
        "  ran {:.2} s of wall clock, {} frames consumed, device {} Hz, source {} Hz, resampled={}, channel_adapted={}, caught_peaks={}, UNDERRUN_FRAMES={}, ring_fill={} frames",
        st.elapsed_secs,
        st.album_position_frames,
        f.device_rate,
        f.source_rate,
        f.resampled,
        f.channel_adapted,
        p.meters().caught_peaks,
        st.underrun_frames,
        st.ring_fill_frames
    );
    p.stop().ok();
}
