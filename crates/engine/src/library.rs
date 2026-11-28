//! Scan a music folder into reels (albums) with tags, geometry and exact frame counts.
//!
//! Frame counts matter here: `duration_frames` is what the gapless planner adds up to decide where
//! track 7 starts inside the continuous stream. Anything derived from wall-clock duration
//! (milliseconds, "0:03 remaining") will drift against the sample-accurate position, so the reel
//! carries frames and converts to seconds only at the last step.

use std::path::{Path, PathBuf};

use lofty::prelude::*;
use lofty::probe::read_from_path;
use lofty::tag::Tag;

use crate::decoder;
use crate::error::{EngineError, Result};
use crate::model::{BitDepth, Codec, TrackInfo};

/// Extensions the engine can decode. Case-insensitive.
pub const ACCEPTED: &[&str] = &[
    "flac", "wav", "wave", "aif", "aiff", "aifc", "caf", "alac", "m4a", "mp4", "mp3", "mp2", "aac",
    "ogg", "oga", "opus", "wv",
];

fn accepted(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| ACCEPTED.iter().any(|a| e.eq_ignore_ascii_case(a)))
        .unwrap_or(false)
}

fn str_of(tag: &Tag, key: ItemKey) -> String {
    tag.get_string(key).unwrap_or("").to_string()
}

/// Read tags + geometry for one file.
pub fn inspect(path: &Path, index: u32) -> Result<TrackInfo> {
    // Geometry from the decoder: exact, and the same source the audio will come from.
    let src = decoder::inspect(path)?;
    let mut info = TrackInfo {
        path: path.to_string_lossy().into_owned(),
        index,
        artist: String::new(),
        title: String::new(),
        album: String::new(),
        album_artist: String::new(),
        track_no: None,
        track_total: None,
        disc_no: None,
        year: None,
        genre: String::new(),
        codec: match src.codec {
            Codec::Other => guess_codec(path),
            c => c,
        },
        bit_depth: match src.bit_depth {
            BitDepth::Unknown => unknown_bits(path),
            b => b,
        },
        sample_rate: src.sample_rate,
        channels: src.channels as u16,
        duration_secs: 0.0,
        duration_frames: src.frames,
        encoder_delay: src.encoder_delay,
        encoder_padding: src.encoder_padding,
        frame_count_exact: matches!(src.codec, Codec::Flac | Codec::Pcm | Codec::Alac),
    };
    if info.duration_frames == 0 {
        // fall back to lofty's duration estimate
        if let Ok(tf) = read_from_path(path) {
            let d = tf.properties().duration();
            let secs = d.as_secs_f64() + d.subsec_micros() as f64 / 1e6;
            info.duration_secs = secs;
            info.duration_frames = (secs * info.sample_rate as f64) as u64;
            if info.bit_depth == BitDepth::Unknown {
                if let Some(b) = tf.properties().bit_depth() {
                    info.bit_depth = match b {
                        0..=16 => BitDepth::S16,
                        17..=20 => BitDepth::S20,
                        21..=24 => BitDepth::S24,
                        _ => BitDepth::S32,
                    };
                }
            }
        }
    } else {
        info.duration_secs = info.duration_frames as f64 / info.sample_rate.max(1) as f64;
    }

    // Tags from lofty: broader format coverage than the decoder's metadata queue.
    if let Ok(tf) = read_from_path(path) {
        for tag in tf.tags() {
            let g = |k: ItemKey| str_of(tag, k);
            if info.title.is_empty() {
                info.title = g(ItemKey::TrackTitle);
            }
            if info.artist.is_empty() {
                info.artist = g(ItemKey::TrackArtist);
            }
            if info.album.is_empty() {
                info.album = g(ItemKey::AlbumTitle);
            }
            if info.album_artist.is_empty() {
                info.album_artist = g(ItemKey::AlbumArtist);
            }
            if info.genre.is_empty() {
                info.genre = g(ItemKey::Genre);
            }
            if info.track_no.is_none() {
                info.track_no = num_field(tag, ItemKey::TrackNumber);
            }
            if info.track_total.is_none() {
                info.track_total = num_field(tag, ItemKey::TrackTotal);
            }
            if info.disc_no.is_none() {
                info.disc_no = num_field(tag, ItemKey::DiscNumber);
            }
            if info.year.is_none() {
                info.year = num_field(tag, ItemKey::Year);
            }
        }
    }

    if info.title.is_empty() {
        info.title = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }

    if info.title.is_empty() {
        info.title = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    // Directory name as a last-resort album, which is how a folder of untagged FLACs usually
    // reads on a real archive.
    if info.album.is_empty() {
        info.album = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Unknown album".into());
    }
    if info.artist.is_empty() {
        info.artist = info.album_artist.clone();
    }
    Ok(info)
}

fn num_field(tag: &Tag, key: ItemKey) -> Option<u32> {
    let s = str_of(tag, key);
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    s.split('/').next()?.trim().parse().ok()
}

fn guess_codec(path: &Path) -> Codec {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("flac") => Codec::Flac,
        Some("wav") | Some("wave") | Some("aif") | Some("aiff") | Some("aifc") | Some("caf") => {
            Codec::Pcm
        }
        Some("m4a") | Some("mp4") | Some("aac") => Codec::Aac,
        Some("mp3") | Some("mp2") => Codec::Mp3,
        Some("ogg") | Some("oga") => Codec::Vorbis,
        Some("opus") => Codec::Opus,
        _ => Codec::Other,
    }
}

/// Fallback when the decoder could not report a sample width.
///
/// Deliberately not a guess. Bit depth feeds the BIT-PERFECT lamp (a width that cannot survive an
/// f32 round trip must not claim transparency), and inferring it from a filename or from the
/// container's usual practice would light that lamp on faith. `Unknown` leaves it dark, which is
/// the correct answer for "we do not know".
fn unknown_bits(path: &Path) -> BitDepth {
    let _ = path;
    BitDepth::Unknown
}

/// One album as it will be fed to the deck: ordered, continuous, with the reel total.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Reel {
    pub album: String,
    pub artist: String,
    pub year: Option<u32>,
    pub genre: String,
    pub dir: String,
    pub tracks: Vec<TrackInfo>,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub bits: String,
    pub codec: String,
    pub continuous: bool,
}

/// Walk a folder (recursively) and build one `Reel` per album.
///
/// Grouping prefers the tag album name and falls back to the containing directory, which matches
/// how people actually store FLAC archives. Tracks are ordered by disc then number; files whose
/// tag has no number keep filename order, which for a Pink Floyd rip is exactly right because the
/// filenames are prefixed 01..10.
pub fn scan(root: &Path, max_albums: usize) -> Result<Vec<Reel>> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            let p = e.path();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                if stack.len() < 4096 {
                    stack.push(p);
                }
            } else if accepted(&p) {
                files.push(p);
            }
        }
    }
    files.sort();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    log::info!("scanning {} candidate files", files.len());

    let mut tracks: Vec<TrackInfo> = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        match inspect(f, i as u32) {
            Ok(t) => tracks.push(t),
            Err(e) => {
                log::debug!("skip {}: {e}", f.display());
            }
        }
        if i > 8000 && tracks.len() > max_albums * 40 {
            break;
        }
    }

    let mut by_key: std::collections::BTreeMap<(String, String), Vec<TrackInfo>> =
        Default::default();
    for t in tracks {
        let key = (
            t.album_artist.clone().to_lowercase(),
            t.album.clone().to_lowercase(),
        );
        by_key.entry(key).or_default().push(t);
    }

    let mut reels: Vec<Reel> = Vec::new();
    for ((artist, _album_key), mut ts) in by_key.into_iter() {
        ts.sort_by(|a, b| {
            (a.disc_no.unwrap_or(1), a.track_no.unwrap_or(9999), &a.path).cmp(&(
                b.disc_no.unwrap_or(1),
                b.track_no.unwrap_or(9999),
                &b.path,
            ))
        });
        for (i, t) in ts.iter_mut().enumerate() {
            t.index = i as u32;
        }
        let album = ts[0].album.clone();
        let duration_secs = ts.iter().map(|t| t.duration_secs).sum();
        let sample_rate = ts[0].sample_rate;
        let bits = ts[0].bit_depth.label().to_string();
        let codec = ts[0].codec.label().to_string();
        // A reel is "continuous" when the files sit in one directory and their declared lengths
        // are exact: the join is then sample-true. Mixed rates still play; they just get resampled.
        let dir = ts
            .first()
            .and_then(|t| Path::new(&t.path).parent())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let same_dir = ts.iter().all(|t| {
            Path::new(&t.path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .as_deref()
                == Some(dir.as_str())
        });
        // "continuous" is a claim about the join, so every part of it has to be checkable:
        // one directory (no interleaved singles), one sample rate (no resample between tracks),
        // and container-exact frame counts (so the sum is the real tape length).
        //
        // An earlier draft here tested "all one rate" with
        // `v.iter().map(rate).collect::<Vec<_>>().len() == 1`, which is the *track* count, not the
        // number of distinct rates — it was false for every album with more than one track, so the
        // deck's CONTINUOUS lamp could never light on a real library.
        let same_rate = ts.iter().all(|t| t.sample_rate == sample_rate);
        let continuous = same_dir && same_rate && ts.iter().all(|t| t.frame_count_exact);
        reels.push(Reel {
            album,
            artist: if ts[0].album_artist.is_empty() {
                artist
            } else {
                ts[0].album_artist.clone()
            },
            year: ts[0].year,
            genre: ts[0].genre.clone(),
            dir,
            tracks: ts,
            duration_secs,
            sample_rate,
            bits,
            codec,
            continuous,
        });
    }
    reels.sort_by(|a, b| {
        (
            a.artist.to_lowercase(),
            a.year.unwrap_or(0),
            a.album.to_lowercase(),
        )
            .cmp(&(
                b.artist.to_lowercase(),
                b.year.unwrap_or(0),
                b.album.to_lowercase(),
            ))
    });
    reels.truncate(max_albums.max(1));
    Ok(reels)
}

/// Build a reel directly from an ordered list of files (playlist / drag-drop).
pub fn from_paths(paths: &[PathBuf]) -> Result<Reel> {
    let mut ts = Vec::with_capacity(paths.len());
    for (i, p) in paths.iter().enumerate() {
        match inspect(p, i as u32) {
            Ok(t) => ts.push(t),
            Err(e) => log::debug!("skip {}: {e}", p.display()),
        }
    }
    if ts.is_empty() {
        return Err(EngineError::Unsupported("no playable files".into()));
    }
    let duration_secs = ts.iter().map(|t| t.duration_secs).sum();
    Ok(Reel {
        album: ts[0].album.clone(),
        artist: ts[0].album_artist.clone(),
        year: ts[0].year,
        genre: ts[0].genre.clone(),
        dir: ts[0]
            .path
            .rsplit_once('/')
            .map(|(a, _)| a.to_string())
            .unwrap_or_default(),
        tracks: ts,
        duration_secs,
        sample_rate: 0,
        bits: String::new(),
        codec: String::new(),
        continuous: true,
    })
}
