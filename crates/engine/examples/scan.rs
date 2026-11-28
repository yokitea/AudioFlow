//! Read album folders the way the deck does, and time it.
//!
//!     cargo run -p audioflow-engine --release --example scan -- <album folder> [more folders...]
use audioflow_engine::library::album;
use std::time::Instant;

fn main() {
    let roots: Vec<String> = std::env::args().skip(1).collect();
    if roots.is_empty() {
        eprintln!("usage: scan <album folder> [more folders...]");
        std::process::exit(2);
    }
    let t0 = Instant::now();
    let mut reels = Vec::new();
    for r in &roots {
        match album(std::path::Path::new(r)) {
            Ok(mut v) => reels.append(&mut v),
            Err(e) => eprintln!("  {r}: {e}"),
        }
    }
    let tracks: usize = reels.iter().map(|r| r.tracks.len()).sum();
    println!(
        "\n{} reels / {} tracks in {:.2} s",
        reels.len(),
        tracks,
        t0.elapsed().as_secs_f64()
    );
    println!("reels:");
    for r in reels.iter().take(24) {
        println!(
            "  {:<52} {:>2}t  {:>6}Hz {:>2}b {:<6} cont={}  {:>5.1} min",
            r.album.chars().take(52).collect::<String>(),
            r.tracks.len(),
            r.sample_rate,
            r.bits,
            r.codec,
            r.continuous,
            r.duration_secs / 60.0
        );
    }
    let cont = reels.iter().filter(|r| r.continuous).count();
    println!("\ncontinuous: {cont}/{}", reels.len());
}
