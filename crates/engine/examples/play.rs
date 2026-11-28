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
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| {
        eprintln!("usage: play <audio file> [seconds]");
        std::process::exit(2);
    });
    let secs: f64 = args.next().map(|s| s.parse().unwrap_or(3.0)).unwrap_or(3.0);

    let info = match inspect(Path::new(&path), 1) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("cannot inspect {path}: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "{} — {} Hz, {} ch, {:?}, {} frames ({:.2} s)",
        info.title,
        info.sample_rate,
        info.channels,
        info.bit_depth,
        info.duration_frames,
        info.duration_secs
    );

    let mut p = Player::new();
    println!(
        "device: {:?}",
        p.devices()
            .iter()
            .find(|d| d.is_default)
            .map(|d| d.name.clone())
    );
    if let Err(e) = p.load_reel(&[info]) {
        eprintln!("load failed: {e}");
        std::process::exit(1);
    }
    p.set_config(EngineConfig {
        buffer_ms: 120,
        ..Default::default()
    })
    .ok();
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
        "  ran {:.2} s of wall clock, {} frames consumed, device {} Hz, source {} Hz, resampled={}, channel_adapted={}, caught_peaks={}",
        st.elapsed_secs, st.album_position_frames, f.device_rate, f.source_rate, f.resampled,
        f.channel_adapted, p.meters().caught_peaks
    );
    p.stop().ok();
}
