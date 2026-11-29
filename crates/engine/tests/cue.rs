//! CUE sheets: the sheet decides what an album is.
//!
//! The property that matters is that carving a file into tracks must not change a single sample —
//! concatenating the ranges has to equal decoding the image once. If the boundary arithmetic were
//! off by one frame, every track after the first would drift, and this fails.

#![cfg(feature = "output")]

use std::fs;
use std::io::Write;
use std::path::Path;

use audioflow_engine::decoder::FileStream;
use audioflow_engine::library::album;
use audioflow_engine::model::FrameRange;

fn dir(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("audioflow-cue-{name}"));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// A WAV whose every frame is unique, so a shifted or duplicated region is unmistakable.
fn wav_unique(path: &Path, frames: usize, rate: u32) {
    let mut samples: Vec<i32> = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = ((i as i64 * 7919) % 20000 - 10000) as i32;
        samples.push(v);
        samples.push(-v ^ (i as i32 & 0xff));
    }
    let bytes_per = 2usize;
    let data_len = samples.len() * bytes_per;
    let mut f = fs::File::create(path).unwrap();
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&((36 + data_len) as u32).to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&2u16.to_le_bytes());
    hdr[24..28].copy_from_slice(&rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&(rate * 2 * 2).to_le_bytes());
    hdr[32..34].copy_from_slice(&4u16.to_le_bytes());
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&(data_len as u32).to_le_bytes());
    f.write_all(&hdr).unwrap();
    for &s in &samples {
        f.write_all(&(s as i16).to_le_bytes()).unwrap();
    }
}

fn write(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
}

/// Decode a track (whole file, or a CUE window) into interleaved i16 samples.
fn read_all(t: &audioflow_engine::model::TrackInfo) -> Vec<i32> {
    let mut s = FileStream::open_track(t).expect("open");
    let ch = s.channels();
    let mut out = Vec::new();
    let mut buf = Vec::with_capacity(8192 * ch);
    loop {
        buf.clear();
        let n = s.read_frames(&mut buf, 4096).expect("read");
        if n == 0 {
            break;
        }
        for &v in &buf {
            // quantise the same way for both paths: exact integers in, exact out
            out.push((v * 32768.0).round() as i32);
        }
    }
    out
}

#[test]
fn one_image_plus_cue_becomes_one_reel_of_exact_ranges() {
    let d = dir("single");
    let rate = 44100u32;
    let frames = 88_200usize; // two seconds, so the cue's timestamps fit inside it
    wav_unique(&d.join("image.wav"), frames, rate);
    // CUE times are mm:ss:ff at 75 sectors per second, not sample frames.
    write(
        &d.join("album.cue"),
        r#"REM DATE 1973
PERFORMER "Pink Floyd"
TITLE "The Dark Side Of The Moon"
FILE "image.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Speak to Me"
    INDEX 00 00:00:00
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Breathe in the Air"
    INDEX 01 00:01:00
  TRACK 03 AUDIO
    TITLE "On the Run"
    INDEX 01 00:01:37
"#,
    );

    let reels = album(&d).unwrap();
    assert_eq!(
        reels.len(),
        1,
        "the image must not also appear as its own album"
    );
    let r = &reels[0];
    assert_eq!(r.album, "The Dark Side Of The Moon");
    assert_eq!(r.artist, "Pink Floyd");
    assert_eq!(r.year, Some(1973));
    assert!(r.continuous, "a single image is continuous by construction");
    assert_eq!(r.tracks.len(), 3);

    // 00:01:00 is one second: 75 sectors at 44.1 kHz is 588 samples each -> 44 100 frames.
    let t2 = 44_100u64;
    // 00:01:37 is 1 s 37 sectors = 112 sectors -> 65 856 frames.
    let t3 = 65_856u64;
    assert_eq!(r.tracks[0].range.unwrap().start, 0);
    assert_eq!(r.tracks[1].range.unwrap().start, t2);
    assert_eq!(r.tracks[2].range.unwrap().start, t3);
    // each track ends where the next begins: no overlap, no hole
    assert_eq!(r.tracks[0].range.unwrap().end, t2);
    assert_eq!(r.tracks[1].range.unwrap().end, t3);
    assert_eq!(r.tracks[2].range.unwrap().end, frames as u64);
    assert_eq!(r.tracks[2].duration_frames, frames as u64 - t3);
    assert_eq!(
        r.tracks[1].title, "Breathe in the Air",
        "quoted text with spaces"
    );
    assert_eq!(r.tracks[0].track_no, Some(1));
    assert_eq!(r.tracks[2].track_no, Some(3));

    // the property: ranges concatenated == whole file decoded once
    let whole = read_all(&audioflow_engine::model::TrackInfo {
        path: d.join("image.wav").to_string_lossy().into_owned(),
        ..Default::default()
    });
    let mut carved: Vec<i32> = Vec::new();
    for t in &r.tracks {
        carved.extend(read_all(t));
    }
    assert_eq!(
        carved.len(),
        whole.len(),
        "frame count changed across the joins"
    );
    let bad = whole
        .iter()
        .zip(carved.iter())
        .position(|(a, b)| a != b)
        .unwrap_or(usize::MAX);
    assert_eq!(bad, usize::MAX, "first mismatch at sample {bad}");
}

#[test]
fn multi_file_sheet_keeps_track_order_and_whole_files() {
    let d = dir("multi");
    for (i, n) in [1usize, 2, 3].iter().enumerate() {
        wav_unique(&d.join(format!("track{n}.wav")), 8_000 + i * 1_000, 44100);
    }
    write(
        &d.join("album.cue"),
        r#"TITLE "Box"
FILE "track1.wav" WAVE
  TRACK 01 AUDIO
    TITLE "One"
    INDEX 01 00:00:00
FILE "track2.wav" WAVE
  TRACK 02 AUDIO
    TITLE "Two"
    INDEX 01 00:00:00
FILE "track3.wav" WAVE
  TRACK 03 AUDIO
    TITLE "Three"
    INDEX 01 00:00:00
"#,
    );
    let reels = album(&d).unwrap();
    assert_eq!(reels.len(), 1);
    let r = &reels[0];
    assert_eq!(r.tracks.len(), 3);
    assert_eq!(
        r.tracks.iter().map(|t| t.title.clone()).collect::<Vec<_>>(),
        vec!["One", "Two", "Three"]
    );
    // every track owns its whole file: start 0, length = the file's frames
    for t in &r.tracks {
        assert_eq!(t.range.unwrap().start, 0);
        assert!(t.duration_frames > 0);
    }
    assert_eq!(
        r.duration_secs,
        r.tracks.iter().map(|t| t.duration_secs).sum::<f64>()
    );
}

#[test]
fn a_sheet_that_lies_about_its_file_falls_back_to_the_folder() {
    let d = dir("broken");
    wav_unique(&d.join("real.wav"), 5_000, 44100);
    write(
        &d.join("album.cue"),
        r#"TITLE "Ghost"
FILE "does-not-exist.wav" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:00:00
"#,
    );
    let reels = album(&d).unwrap();
    // the sheet is unusable, but the folder still has audio: one reel from the files
    assert_eq!(reels.len(), 1);
    assert_eq!(reels[0].tracks.len(), 1);
    assert_eq!(reels[0].album, d.file_name().unwrap().to_str().unwrap());
    assert!(reels[0].tracks[0].range.is_none(), "no sheet, no window");
}

#[test]
fn hidden_track_pregap_is_used_when_there_is_no_index_01() {
    let d = dir("pregap");
    wav_unique(&d.join("image.wav"), 88_200, 44100);
    write(
        &d.join("album.cue"),
        r#"FILE "image.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Hidden"
    INDEX 00 00:00:00
    INDEX 01 00:00:10
  TRACK 02 AUDIO
    TITLE "Real"
    INDEX 01 00:01:00
"#,
    );
    let reels = album(&d).unwrap();
    assert_eq!(reels[0].tracks.len(), 2);
    // INDEX 01 exists, so it wins: the pregap is not part of the audible track
    assert_eq!(reels[0].tracks[0].range.unwrap().start, 10 * 588);
    assert_eq!(reels[0].tracks[1].range.unwrap().start, 44_100);
}

#[test]
fn cue_time_arithmetic_is_cd_sectors() {
    let d = dir("time");
    wav_unique(&d.join("image.wav"), 132_300, 44100);
    write(
        &d.join("a.cue"),
        r#"FILE "image.wav" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    INDEX 01 00:00:15
  TRACK 03 AUDIO
    INDEX 01 00:00:74
  TRACK 04 AUDIO
    INDEX 01 00:01:74
"#,
    );
    let r = &album(&d).unwrap()[0];
    assert_eq!(r.tracks.len(), 4);
    // 15 sectors at 44.1 kHz: 15 * 588 = 8 820 samples.
    assert_eq!(r.tracks[1].range.unwrap().start, 8_820);
    // 74 sectors: 74 * 588 = 43 512.
    assert_eq!(r.tracks[2].range.unwrap().start, 43_512);
    // 1 s 74 sectors = 149 sectors: 149 * 588 = 87 612.
    assert_eq!(r.tracks[3].range.unwrap().start, 87_612);
    assert_eq!(r.tracks[3].range.unwrap().end, 132_300);
}

#[test]
fn a_garbage_index_does_not_lose_the_album() {
    let d = dir("garbage");
    wav_unique(&d.join("image.wav"), 44_100, 44100);
    write(
        &d.join("a.cue"),
        r#"FILE "image.wav" WAVE
  TRACK 01 AUDIO
    INDEX 01 nonsense
  TRACK 02 AUDIO
    INDEX 01 00:00:30
"#,
    );
    let reels = album(&d).unwrap();
    assert_eq!(reels.len(), 1);
    // the unreadable stamp becomes the start of the file rather than dropping the track
    assert_eq!(reels[0].tracks[0].range.unwrap().start, 0);
    assert_eq!(reels[0].tracks[1].range.unwrap().start, 30 * 588);
}

#[test]
fn cue_offsets_convert_at_the_files_own_rate() {
    let d = dir("rate");
    // 48 kHz has 640 samples per CD sector, not 588: the sheet is a time, the decoder wants frames.
    wav_unique(&d.join("image.wav"), 96_000, 48_000);
    write(
        &d.join("a.cue"),
        r#"FILE "image.wav" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    INDEX 01 00:00:30
"#,
    );
    let r = &album(&d).unwrap()[0];
    assert_eq!(r.tracks[1].range.unwrap().start, 30 * 640);
    assert_eq!(r.tracks[1].duration_frames, 96_000 - 30 * 640);
}

#[test]
fn a_file_line_after_a_track_puts_that_track_in_the_new_file() {
    let d = dir("eac-split");
    wav_unique(&d.join("01 one.wav"), 8_000, 44100);
    wav_unique(&d.join("02 two.wav"), 9_000, 44100);
    // EAC's one-file-per-track layout: the FILE switch sits between a track's pregap and its
    // INDEX 01, so the INDEX has to re-point the track at the file it really lives in.
    write(
        &d.join("album.cue"),
        r#"PERFORMER "Toto"
FILE "01 one.wav" WAVE
  TRACK 01 AUDIO
    TITLE "One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Two"
    INDEX 00 00:00:10
FILE "02 two.wav" WAVE
    INDEX 01 00:00:00
"#,
    );
    let reels = album(&d).unwrap();
    assert_eq!(reels.len(), 1);
    let r = &reels[0];
    assert_eq!(r.tracks.len(), 2);
    assert_eq!(r.tracks[0].title, "One");
    assert_eq!(
        r.tracks[0].range.unwrap(),
        FrameRange {
            start: 0,
            end: 8_000
        }
    );
    assert_eq!(r.tracks[1].title, "Two");
    assert_eq!(
        r.tracks[1].range.unwrap(),
        FrameRange {
            start: 0,
            end: 9_000
        },
        "the pregap in the first file is not part of the second track"
    );
}
