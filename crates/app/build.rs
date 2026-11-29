// The window's HTML/CSS/JS are embedded by `tauri::generate_context!`, i.e. by a proc macro that
// reads `../../ui` while the crate is being compiled. Cargo has no idea those files exist, so a
// UI-only change used to leave the previous copy inside the binary: the deck rebuilt in three
// minutes and looked exactly the same. Stamping the UI's contents into the environment makes the
// crate a build dependency of its own assets.

use std::path::{Path, PathBuf};

fn main() {
    tauri_build::build();

    let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui");
    println!("cargo:rerun-if-changed={}", ui.display());
    println!("cargo:rustc-env=AUDIOFLOW_UI_STAMP={:016x}", stamp(&ui));
}

/// Cheap content stamp: paths, lengths and modification times. Good enough to notice an edit, and
/// stable while nothing moves, so an unchanged UI does not force a relink.
fn stamp(dir: &Path) -> u64 {
    let mut files: Vec<PathBuf> = Vec::new();
    collect(dir, &mut files);
    files.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in &files {
        for byte in p.to_string_lossy().as_bytes() {
            h = (h ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        if let Ok(m) = std::fs::metadata(p) {
            h = (h ^ m.len()).wrapping_mul(0x0000_0100_0000_01b3);
            if let Ok(t) = m.modified() {
                if let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) {
                    h = (h ^ d.as_nanos() as u64).wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
    }
    h
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(&p, out);
        } else {
            out.push(p);
        }
    }
}
