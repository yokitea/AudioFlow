//! The shelf must never offer a file the decoder cannot open.
//!
//! `wv`, `opus` and `caf` used to sit in `ACCEPTED` while this build has no WavPack decoder, no Opus
//! feature and no CAF reader. They appeared as playable reels and failed on the first click. Now
//! they are kept out of the shelf and named in the scan note instead.

use std::path::{Path, PathBuf};

use audioflow_engine::library::{album, undecodable_note, ACCEPTED};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("audioflow-formats-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn has(ext: &str) -> bool {
    ACCEPTED.iter().any(|a| a.eq_ignore_ascii_case(ext))
}

#[test]
fn accepted_lists_only_formats_this_build_can_decode() {
    for ext in ["wv", "opus", "caf", "ape"] {
        assert!(
            !has(ext),
            "`.{ext}` is not decodable here but the shelf offers it"
        );
    }
    for ext in ["flac", "wav", "wave", "aif", "aiff", "m4a", "ogg", "dsf"] {
        assert!(has(ext), "`.{ext}` is decodable but the shelf skips it");
    }
}

#[test]
fn a_folder_of_only_unsupported_audio_explains_itself() {
    let d = dir("only");
    std::fs::write(d.join("track.wv"), b"not really wavpack").unwrap();
    let err = album(&d).unwrap_err().to_string();
    assert!(
        err.contains("WavPack"),
        "the shelf said nothing useful: {err}"
    );
    assert!(undecodable_note(&d).unwrap().contains(".wv"));
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn a_mixed_folder_keeps_the_playable_track_and_names_the_skipped_one() {
    let d = dir("mixed");
    // A one-frame 44.1 kHz stereo PCM WAV is enough for `inspect` to build a reel.
    let frame = [0i16, 0];
    let body: Vec<u8> = frame.iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + body.len()) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&44100u32.to_le_bytes());
    wav.extend_from_slice(&(44100u32 * 2 * 2).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wav.extend_from_slice(&body);
    std::fs::write(d.join("01 playable.wav"), &wav).unwrap();
    std::fs::write(d.join("02 skipped.wv"), b"not really wavpack").unwrap();

    let reels = album(&d).unwrap();
    let tracks: usize = reels.iter().map(|r| r.tracks.len()).sum();
    assert_eq!(
        tracks, 1,
        "the WavPack file must not appear as a playable track"
    );
    let note = undecodable_note(Path::new(&d)).unwrap();
    assert!(
        note.contains(".wv"),
        "the skipped file must be named: {note}"
    );
    std::fs::remove_dir_all(&d).ok();
}
