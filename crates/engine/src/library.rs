//! Turn album folders into reels: tags, geometry, exact frame counts.
//!
//! The unit here is a folder, not a collection. Line up ten albums for one sitting and the work is
//! ten folder reads; there is no index, no database, no recursive walk of 24 000 files.
//!
//! Frame counts matter: `duration_frames` is what the gapless planner adds up to decide where track
//! 7 starts inside the continuous stream. Anything derived from wall-clock duration (milliseconds,
//! "0:03 remaining") drifts against the sample-accurate position, so the reel carries frames and
//! converts to seconds only at the last step.

use std::path::{Path, PathBuf};

use lofty::file::TaggedFile;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::Tag;

use crate::decoder;
use crate::error::{EngineError, Result};
use crate::model::{BitDepth, Codec, FrameRange, Hertz, TrackInfo};

/// Extensions the engine can actually decode. Case-insensitive.
///
/// `opus`, `wv` and `caf` used to be here even though this build has no Opus feature, no WavPack
/// decoder and no CAF reader. They showed up as playable reels and then failed on the first click —
/// worse than not offering them at all. They now live in `UNDECODABLE` instead, where the shelf can
/// explain why a folder did not turn into an album.
pub const ACCEPTED: &[&str] = &[
    "flac", "wav", "wave", "aif", "aiff", "aifc", "alac", "m4a", "mp4", "mp3", "mp2", "aac", "ogg",
    "oga", "dsf", "dff", "dif",
];

/// Audio extensions that look familiar but cannot be decoded here. The reason strings are shown
/// to the listener by `unplayable_note`, not just written to a log.
const UNDECODABLE: &[(&str, &str)] = &[
    ("wv", "WavPack has no decoder in this build"),
    ("ape", "Monkey's Audio has no decoder in this build"),
    ("opus", "Opus is not compiled into this build of symphonia"),
    ("caf", "CAF is not compiled into this build of symphonia"),
];

/// Distinct undecodable extensions found next to playable files, so a mixed folder can say what it
/// left out instead of silently dropping a few tracks from the shelf.
pub fn undecodable_note(dir: &Path) -> Option<String> {
    let found = undecodable_in(dir);
    if found.is_empty() {
        return None;
    }
    let parts: Vec<String> = found
        .iter()
        .map(|ext| {
            let why = UNDECODABLE
                .iter()
                .find(|(x, _)| *x == ext)
                .map(|(_, w)| *w)
                .unwrap_or("unsupported here");
            format!(".{ext} ({why})")
        })
        .collect();
    Some(format!("skipped {}", parts.join(", ")))
}

fn undecodable_in(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let Some(ext) = e
                .path()
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.to_ascii_lowercase())
            else {
                continue;
            };
            if UNDECODABLE.iter().any(|(x, _)| *x == ext) && !found.contains(&ext) {
                found.push(ext);
            }
        }
    }
    found
}

fn accepted(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| ACCEPTED.iter().any(|a| e.eq_ignore_ascii_case(a)))
        .unwrap_or(false)
}

/// Image files that can stand in for a cover when the audio carries none.
fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            ["jpg", "jpeg", "png", "webp", "gif", "bmp"]
                .iter()
                .any(|a| e.eq_ignore_ascii_case(a))
        })
        .unwrap_or(false)
}

fn str_of(tag: &Tag, key: ItemKey) -> String {
    tag.get_string(key).unwrap_or("").to_string()
}

/// Read tags + geometry for one file.
pub fn inspect(path: &Path, index: u32) -> Result<TrackInfo> {
    if crate::dsd::looks_like_dsd(path) {
        return inspect_dsd(path, index);
    }
    // Geometry from the decoder: exact, and the same source the audio will come from.
    let src = decoder::inspect(path)?;
    let mut info = TrackInfo {
        range: None,
        dsd_rate: None,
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
        if let Some(tf) = read_tags(path) {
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
    if let Some(tf) = read_tags(path) {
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
    // reads on a real archive. A `content://` document URI is not a directory path: its parent
    // segment is literally "document", which would become a fake album name. Leave the album
    // empty there and let the caller supply the SAF folder name.
    if info.album.is_empty() && !path.to_string_lossy().contains("://") {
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

/// Tags read through the same opener the audio uses. Returns `None` rather than an error: a file
/// whose tags cannot be parsed is still playable, and its title falls back to the file name below.
fn read_tags(path: &Path) -> Option<TaggedFile> {
    use std::io::BufReader;
    let reader = crate::source::open(&path.to_string_lossy()).ok()?;
    Probe::new(BufReader::new(reader))
        .guess_file_type()
        .ok()?
        .read()
        .ok()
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
        Some("wav") | Some("wave") | Some("aif") | Some("aiff") | Some("aifc") => Codec::Pcm,
        Some("m4a") | Some("mp4") | Some("aac") => Codec::Aac,
        Some("mp3") | Some("mp2") => Codec::Mp3,
        Some("ogg") | Some("oga") => Codec::Vorbis,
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

/// One album as it will be fed to the deck: ordered tracks, geometry, and the reel total.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Reel {
    pub album: String,
    pub artist: String,
    pub year: Option<u32>,
    pub genre: String,
    /// The shelf folder this reel was read from. The deck uses it as the reel's identity — to keep
    /// the selection across a rescan and to remove the right entry.
    pub dir: String,
    pub tracks: Vec<TrackInfo>,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub bits: String,
    pub codec: String,
    pub continuous: bool,
}

/// Build the reel(s) contained in one folder.
///
/// This is deliberately *not* a library scanner. The deck's job is to line up a handful of albums
/// for one sitting, so the unit of work is a folder, and the cost is proportional to the tracks on
/// the album rather than to the size of the archive: about 15 file opens for an album, a couple of
/// seconds for a shelf of ten.
///
/// An earlier revision walked the whole tree recursively, grouped 24 000 files by tag, and took
/// 845 seconds on a real archive — and the result was worse than slow. Tag-based grouping across a
/// whole collection invents albums out of single files ("Let It Be" with one track), promotes
/// catalogue numbers to album titles, and returns an arbitrary `max_albums` slice of them. Folder
/// grouping is what people actually mean when they say "this album".
///
/// Returns one reel when the folder holds audio files, or one reel per audio-bearing subfolder for
/// box sets (`CD 1`, `Disc 2`, or a discography folder of individual albums).
pub fn album(dir: &Path) -> Result<Vec<Reel>> {
    let mut direct: Vec<PathBuf> = Vec::new();
    let mut subs: Vec<PathBuf> = Vec::new();
    let mut sheets: Vec<PathBuf> = Vec::new();
    let rd =
        std::fs::read_dir(dir).map_err(|e| EngineError::Io(format!("{}: {e}", dir.display())))?;
    for e in rd.flatten() {
        let p = e.path();
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            subs.push(p);
        } else if ext_is(&p, "cue") {
            sheets.push(p);
        } else if accepted(&p) {
            direct.push(p);
        }
    }

    if !sheets.is_empty() {
        sheets.sort();
        match reel_from_cue(dir, &sheets[0]) {
            // The sheet wins outright: the image file it points at must not also show up as a
            // one-track album, which is the bug this branch exists to prevent.
            Ok(reel) => return Ok(vec![reel]),
            // A sheet we cannot honour is worth complaining about, but an empty shelf is worse than
            // an approximate one, so fall through to the files.
            Err(e) => log::warn!("{}: ignoring cue sheet: {e}", sheets[0].display()),
        }
    }

    if !direct.is_empty() {
        direct.sort();
        let mut v = Vec::with_capacity(1);
        push_reel(dir, &mut direct, &mut v)?;
        return Ok(v);
    }
    if subs.is_empty() {
        if let Some(note) = unplayable_note(dir) {
            return Err(EngineError::Unsupported(note));
        }
    }

    // no files here: treat each subfolder that has audio as its own album
    subs.sort();
    let mut out: Vec<Reel> = Vec::new();
    for sub in subs {
        let mut files: Vec<PathBuf> = Vec::new();
        let mut sub_sheets: Vec<PathBuf> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&sub) {
            for e in rd.flatten() {
                let p = e.path();
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                if ext_is(&p, "cue") {
                    sub_sheets.push(p);
                } else if accepted(&p) {
                    files.push(p);
                }
            }
        }
        if let Some(sheet) = sub_sheets.first() {
            match reel_from_cue(&sub, sheet) {
                Ok(reel) => {
                    out.push(reel);
                    continue;
                }
                Err(e) => log::warn!("{}: ignoring cue sheet: {e}", sheet.display()),
            }
        }
        if !files.is_empty() {
            files.sort();
            push_reel(&sub, &mut files, &mut out)?;
        }
    }
    Ok(out)
}

/// A folder that holds something recognisable but undecodable deserves a sentence, not a shrug.
fn unplayable_note(dir: &Path) -> Option<String> {
    let names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.to_ascii_lowercase())
        })
        .collect();
    if names.iter().any(|e| e == "iso" || e == "img") {
        Some("SACD image found, and the DSD on a SACD is usually DST-compressed, which this engine cannot decode. Extract to .dsf with sacd_extract and add that folder.".into())
    } else if names.iter().any(|e| e == "dff" || e == "dif") {
        Some(
            "DSDIFF found but its payload is DST-compressed, which this engine cannot decode"
                .into(),
        )
    } else if names.iter().any(|e| e == "mps" || e == "vob" || e == "aob") {
        Some("DVD-Audio MLP is not a supported codec here".into())
    } else if names.iter().any(|e| e == "dsf") {
        Some("DSF files present but their headers could not be read".into())
    } else {
        undecodable_note(dir).map(|n| format!("{n}; convert to FLAC to add this folder"))
    }
}

fn ext_is(path: &Path, want: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(want))
        .unwrap_or(false)
}

/// One CUE FILE entry: an audio file plus the tracks that live in it.
struct CueFile {
    path: PathBuf,
    frames: u64,
    rate: Hertz,
    channels: u16,
    bits: BitDepth,
    codec: Codec,
    title: String,
    performer: String,
}

/// One CUE TRACK entry.
struct CueTrack {
    number: u32,
    file_ix: usize,
    start: u64,
    title: String,
    performer: String,
    isrc: String,
}

/// Turn a cue sheet into a reel.
fn reel_from_cue(dir: &Path, sheet: &Path) -> Result<Reel> {
    let bytes =
        std::fs::read(sheet).map_err(|e| EngineError::Io(format!("{}: {e}", sheet.display())))?;
    let text = decode_cue_text(&bytes);
    let (meta, files, tracks) = parse_cue(&text, dir)?;

    if tracks.is_empty() {
        return Err(EngineError::Unsupported(format!(
            "{}: cue sheet has no tracks",
            sheet.display()
        )));
    }
    let mut out_tracks: Vec<TrackInfo> = Vec::with_capacity(tracks.len());
    for (i, t) in tracks.iter().enumerate() {
        let f = &files[t.file_ix];
        // The sheet counts sectors; the decoder seeks in sample frames at the file's own rate.
        let start = sectors_to_frames(t.start, f.rate);
        // A track runs to the next track in the same file, or to the end of that file.
        let end = tracks[i + 1..]
            .iter()
            .find(|n| n.file_ix == t.file_ix)
            .map(|n| sectors_to_frames(n.start, f.rate))
            .unwrap_or(f.frames)
            .min(f.frames);
        if end <= start {
            return Err(EngineError::Unsupported(format!(
                "{}: track {:02} has an empty or reversed range",
                sheet.display(),
                t.number
            )));
        }
        let range = FrameRange { start, end };
        let ti = TrackInfo {
            path: f.path.to_string_lossy().into_owned(),
            index: i as u32,
            title: if t.title.is_empty() {
                f.title.clone()
            } else {
                t.title.clone()
            },
            artist: first_non_empty([&t.performer, &f.performer, &meta.performer]),
            album: if meta.title.is_empty() {
                dir_name(dir)
            } else {
                meta.title.clone()
            },
            album_artist: first_non_empty([&meta.performer, &f.performer]),
            track_no: Some(t.number),
            track_total: Some(tracks.len() as u32),
            disc_no: None,
            year: meta.year,
            genre: meta.genre.clone(),
            codec: f.codec,
            bit_depth: f.bits,
            sample_rate: f.rate,
            channels: f.channels,
            duration_frames: range.len(),
            duration_secs: range.len() as f64 / f.rate.max(1) as f64,
            encoder_delay: 0,
            encoder_padding: 0,
            frame_count_exact: true,
            range: Some(range),
            dsd_rate: None,
        };
        out_tracks.push(ti);
    }

    let folder_name = dir_name(dir);
    let album = if meta.title.is_empty() {
        folder_name
    } else {
        meta.title.clone()
    };
    let duration_secs: f64 = out_tracks.iter().map(|t| t.duration_secs).sum();
    let (sample_rate, bits, codec, artist, genre) = match out_tracks.first() {
        Some(t) => (
            t.sample_rate,
            t.bit_depth.label().to_string(),
            t.codec.label().to_string(),
            t.artist.clone(),
            t.genre.clone(),
        ),
        None => (
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };
    Ok(Reel {
        album,
        artist: if meta.performer.is_empty() {
            artist
        } else {
            meta.performer.clone()
        },
        year: meta.year,
        genre: if meta.genre.is_empty() {
            genre
        } else {
            meta.genre.clone()
        },
        dir: dir.to_string_lossy().into_owned(),
        // True by construction: one image per file, boundaries that tile it, frame counts from the
        // container. There is no join to be nervous about.
        continuous: true,
        tracks: out_tracks,
        duration_secs,
        sample_rate,
        bits,
        codec,
    })
}

fn first_non_empty<'a, I: IntoIterator<Item = &'a String>>(vals: I) -> String {
    vals.into_iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_default()
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned())
}

/// CUE sheets predate UTF-8 and are often cp1252/Latin-1. UTF-8 first keeps the common case exact;
/// the fallback maps the high bytes through Latin-1, which is what an accented title in a rip from
/// 2004 actually is, instead of turning it into U+FFFD.
fn decode_cue_text(bytes: &[u8]) -> String {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(body) {
        return s.to_string();
    }
    body.iter()
        .map(|&b| {
            if b < 0x80 {
                b as char
            } else if b < 0xA0 {
                // Latin-1 control block; cp1252 has printables here, of which the common few matter
                match b {
                    0x80 => '\u{20AC}',
                    0x85 => '\u{2026}',
                    0x91 => '\u{2018}',
                    0x92 => '\u{2019}',
                    0x93 => '\u{201C}',
                    0x94 => '\u{201D}',
                    0x96 => '\u{2013}',
                    0x97 => '\u{2014}',
                    _ => '\u{FFFD}',
                }
            } else {
                b as char
            }
        })
        .collect()
}

struct CueMeta {
    title: String,
    performer: String,
    genre: String,
    year: Option<u32>,
}

/// Parse the lines we care about. Unknown keywords are ignored rather than fatal: sheets from
/// EAC, dBpoweramp, XLD and CUEWriter differ in their REM bookkeeping, and none of it changes what
/// plays.
fn parse_cue(text: &str, dir: &Path) -> Result<(CueMeta, Vec<CueFile>, Vec<CueTrack>)> {
    let mut meta = CueMeta {
        title: String::new(),
        performer: String::new(),
        genre: String::new(),
        year: None,
    };
    let mut files: Vec<CueFile> = Vec::new();
    let mut tracks: Vec<CueTrack> = Vec::new();
    let mut cur_file: Option<usize> = None;
    let mut cur_track: Option<usize> = None;
    // The last track declared but not yet given an INDEX 01. EAC writes one-file-per-track
    // sheets as TRACK / INDEX 00 / FILE / INDEX 01, so the file switch clears `cur_track` before
    // the line that actually says where the track starts.
    let mut pending: Option<usize> = None;
    // INDEX times are relative to the start of their FILE entry.
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut it = split_tokens(line);
        let key = it.next().unwrap_or("").to_ascii_uppercase();
        match key.as_str() {
            "FILE" => {
                let name = it.next().unwrap_or_default();
                let path = dir.join(name);
                let info = decoder::inspect(&path).map_err(|e| {
                    EngineError::Unsupported(format!("{} referenced by cue: {e}", path.display()))
                })?;
                cur_file = Some(files.len());
                cur_track = None;
                files.push(CueFile {
                    path,
                    frames: info.frames,
                    rate: info.sample_rate,
                    channels: info.channels as u16,
                    bits: info.bit_depth,
                    codec: info.codec,
                    title: String::new(),
                    performer: String::new(),
                });
            }
            "TRACK" => {
                let num = it
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(tracks.len() as u32 + 1);
                cur_track = Some(tracks.len());
                pending = cur_track;
                tracks.push(CueTrack {
                    number: num,
                    file_ix: cur_file.unwrap_or(0),
                    start: 0,
                    title: String::new(),
                    performer: String::new(),
                    isrc: String::new(),
                });
            }
            "INDEX" => {
                let n = it.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(1);
                let at = it.next().and_then(parse_cue_time).unwrap_or_default();
                // After a FILE line `cur_track` is empty on purpose (TITLE/PERFORMER that follow
                // belong to the file), so an INDEX 01 arriving there still belongs to the track
                // that was declared before it.
                let Some(ti) = cur_track.or(pending) else {
                    continue;
                };
                let t = &mut tracks[ti];
                // INDEX 01 is the start of audible audio; INDEX 00 is a hidden pregap, used only
                // when the track has no INDEX 01.
                if n == 1 {
                    // The file a track's audio lives in is the one in force when its INDEX 01 is
                    // read, not the one in force at its TRACK line. EAC writes one-file-per-track
                    // sheets as TRACK / INDEX 00 (end of the previous file) / FILE / INDEX 01, so
                    // the TRACK line is one file too early and every range lands in the wrong
                    // place.
                    if let Some(fi) = cur_file {
                        t.file_ix = fi;
                    }
                    t.start = at;
                    pending = None;
                } else if n == 0 && t.start == 0 && at != 0 {
                    t.start = at;
                }
            }
            "TITLE" => {
                let v = unquote(it.next().unwrap_or_default());
                match (cur_file, cur_track) {
                    (_, Some(ti)) => tracks[ti].title = v,
                    (Some(fi), None) => files[fi].title = v,
                    (None, None) => meta.title = v,
                }
            }
            "PERFORMER" => {
                let v = unquote(it.next().unwrap_or_default());
                match (cur_file, cur_track) {
                    (_, Some(ti)) => tracks[ti].performer = v,
                    (Some(fi), None) => files[fi].performer = v,
                    (None, None) => meta.performer = v,
                }
            }
            "REM" | "COMMENT" => {
                let what = it.next().unwrap_or_default().to_ascii_uppercase();
                let v = it.next().unwrap_or_default();
                match what.as_str() {
                    "DATE" | "YEAR" => {
                        meta.year = v.trim().chars().take(4).collect::<String>().parse().ok()
                    }
                    "GENRE" => meta.genre = unquote(v),
                    "ISRC" => {
                        if let Some(ti) = cur_track {
                            tracks[ti].isrc = unquote(v);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if files.is_empty() {
        return Err(EngineError::Unsupported(
            "cue sheet references no files".into(),
        ));
    }
    // Tracks in a MULTI-file sheet have no FILE between them; file_ix follows the last FILE seen,
    // which the loop already does. Drop tracks that would start past their file's end.
    tracks.retain(|t| {
        let f = &files[t.file_ix];
        sectors_to_frames(t.start, f.rate) < f.frames
    });
    // A single-file sheet lists tracks in order; a multi-file one may interleave. Sort by
    // (file, start) so playback follows the disc, not the sheet's bookkeeping.
    tracks.sort_by_key(|t| (t.file_ix, t.start));
    Ok((meta, files, tracks))
}

/// `MM:SS:FF` -> sectors (75 per second), the unit a CUE sheet actually counts in.
fn parse_cue_time(t: &str) -> Option<u64> {
    let mut p = t.trim().split(':');
    let mm: u64 = p.next()?.parse().ok()?;
    let ss: u64 = p.next()?.parse().ok()?;
    let ff: u64 = p.next()?.parse().ok()?;
    if ss >= 60 || ff >= CUE_SECTORS_PER_SECOND {
        return None;
    }
    Some((mm * 60 + ss) * CUE_SECTORS_PER_SECOND + ff)
}

/// Split on whitespace outside double quotes, keeping quoted text as one token.
fn split_tokens(line: &str) -> impl Iterator<Item = &str> {
    let mut tokens: Vec<&str> = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' {
            // quoted: everything to the closing quote is one token, spaces included — this is why
            // TITLE "Breathe in the Air" must not arrive as four tokens
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            tokens.push(&line[start..i]);
            if i < bytes.len() {
                i += 1; // closing quote
            }
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'"' {
            i += 1;
        }
        tokens.push(&line[start..i]);
    }
    tokens.into_iter()
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

/// DSD metadata comes from the container header, not a tag library: lofty has no DSF reader and
/// the tags DSF does carry are a Sony-defined subset.
fn inspect_dsd(path: &Path, index: u32) -> Result<TrackInfo> {
    let src = crate::dsd::DsdStream::open(path)?;
    let d = src.info();
    if d.channels == 0 || d.rate == 0 {
        return Err(EngineError::Unsupported(format!(
            "{}: DSD header has no rate or channels",
            path.display()
        )));
    }
    let frames = d.bits / crate::dsd::CIC_RATIO as u64;
    Ok(TrackInfo {
        path: path.to_string_lossy().into_owned(),
        index,
        codec: Codec::Dsd,
        bit_depth: BitDepth::Dsd,
        // the rate the decimator outputs, which is what the resampler sees
        sample_rate: d.rate / crate::dsd::CIC_RATIO as u32,
        channels: d.channels as u16,
        duration_frames: frames,
        duration_secs: d.seconds(),
        dsd_rate: Some(d.rate),
        frame_count_exact: true,
        ..Default::default()
    })
}

/// True for folder names that label a disc rather than an album: `CD 1`, `cd2`, `Disc 3`,
/// `LP A`, `Kaset 1`.
fn looks_like_disc(name: &str) -> bool {
    let n = name.trim().to_lowercase();
    let mut parts = n.split(|c: char| !c.is_alphanumeric());
    let head = parts.next().unwrap_or("");
    if !matches!(
        head,
        "cd" | "disc" | "disk" | "lp" | "cassette" | "kaset" | "vinyl" | "sacd" | "dvd" | "blu"
    ) {
        return false;
    }
    // must be short: "CD 5" yes, "CD ROM TOOLS" no
    n.len() <= 12
}

/// The unit a CUE sheet's clock is written in: CD-DA sectors, 75 per second. Not audio frames —
/// a sheet's `INDEX 01 03:59:07` is 3 min 59 s and 7 sectors, which is 17932 sectors and 10 543
/// samples at 44.1 kHz. Reading the sector count as a sample count is how every track of an image
/// ends up with a range that is a fraction of a second long except the last, which swallows the
/// rest of the file.
const CUE_SECTORS_PER_SECOND: u64 = 75;

/// CUE sectors -> sample frames at the rate the referenced file is stored at. 44.1 and 48 kHz
/// divide by 75 exactly (588 and 640 samples per sector); other rates round to the nearest frame,
/// because a sector is a time, not a sample count.
fn sectors_to_frames(sectors: u64, rate: Hertz) -> u64 {
    let rate = rate.max(1) as u64;
    (sectors * rate + CUE_SECTORS_PER_SECOND / 2) / CUE_SECTORS_PER_SECOND
}

/// Read a folder's audio files into one ordered reel.
/// Front cover for one album folder, on demand: the first audio file's embedded picture, else a
/// sidecar image next to the tracks. Covers are megabytes and the shelf holds many albums, so this
/// never rides the reels payload; the deck asks for it when an album is selected.
pub fn cover(dir: &Path) -> Option<(String, Vec<u8>)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| accepted(p))
        .collect();
    files.sort();
    for f in files {
        let Some(tf) = read_tags(&f) else { continue };
        for tag in tf.tags() {
            let Some(pic) = tag.pictures().first() else {
                continue;
            };
            let data = pic.data();
            if data.is_empty() {
                continue;
            }
            let mime = pic
                .mime_type()
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| "image/jpeg".to_string());
            return Some((mime, data.to_vec()));
        }
    }
    // No embedded art: a rip usually drops a cover scan next to the tracks. The name is free-form
    // ("Artist - Album.jpg"), so any image counts; a cover/front/folder name wins, then the largest
    // file, since a cover scan dwarfs a booklet thumbnail.
    let mut images: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_image(p))
        .collect();
    images.sort_by_key(|p| {
        let n = p
            .file_name()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let named = if n.contains("cover") {
            0
        } else if n.contains("front") {
            1
        } else if n.contains("folder") {
            2
        } else if n.contains("album") {
            3
        } else {
            4
        };
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        (named, std::cmp::Reverse(size))
    });
    for p in images {
        let Ok(data) = std::fs::read(&p) else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        let mime = match ext.as_str() {
            "png" => "image/png",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            _ => "image/jpeg",
        };
        return Some((mime.to_string(), data));
    }
    None
}

fn push_reel(dir: &Path, files: &mut [PathBuf], out: &mut Vec<Reel>) -> Result<()> {
    let label = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned());
    build_reel(label, dir.to_string_lossy().into_owned(), files, out)
}

/// Same reel assembly as `push_reel`, but the label and identity come as strings.
///
/// Android's SAF hands us `content://` URIs rather than walkable directories. The app walker
/// decides which URIs belong to one album; the engine still owns tag reading, geometry and the
/// gapless frame plan. Nothing here touches the filesystem.
pub fn album_from_paths(paths: Vec<String>, folder_name: String) -> Result<Vec<Reel>> {
    let mut files: Vec<PathBuf> = paths
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| accepted(p))
        .collect();
    let mut out = Vec::new();
    build_reel(folder_name.clone(), folder_name, &mut files, &mut out)?;
    Ok(out)
}

fn build_reel(
    folder_name: String,
    dir: String,
    files: &mut [PathBuf],
    out: &mut Vec<Reel>,
) -> Result<()> {
    files.sort();
    let mut ts: Vec<TrackInfo> = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        match inspect(f, i as u32) {
            Ok(t) => ts.push(t),
            Err(e) => {
                log::debug!("skip {}: {e}", f.display());
            }
        }
    }
    if ts.is_empty() {
        return Ok(());
    }

    sort_tracks(&mut ts);
    out.push(reel_from_tracks(folder_name, dir, ts));
    Ok(())
}

/// Embedded cover art from already-read bytes, for providers that cannot be walked as a path.
pub fn cover_from_bytes(bytes: &[u8]) -> Option<(String, Vec<u8>)> {
    let tagged = Probe::new(std::io::Cursor::new(bytes))
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    for tag in tagged.tags() {
        let Some(pic) = tag.pictures().first() else {
            continue;
        };
        let data = pic.data();
        if data.is_empty() {
            continue;
        }
        let mime = pic
            .mime_type()
            .map(|m| m.as_str().to_string())
            .unwrap_or_else(|| "image/jpeg".to_string());
        return Some((mime, data.to_vec()));
    }
    None
}

/// Order by disc, then track number, then address. Filenames in a real rip start 01..10, which is
/// the fallback that makes an untagged album come out right without a tag database.
fn sort_tracks(ts: &mut [TrackInfo]) {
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
}

/// Assemble the reel the deck shows: album label, artist, geometry and the gapless claim.
fn reel_from_tracks(folder_name: String, dir: String, ts: Vec<TrackInfo>) -> Reel {
    // Album name: the tag if the files agree on one, otherwise the folder name. Requiring agreement
    // is what stops a single stray "Let It Be" tag from becoming a one-track album.
    let tag_album = ts[0].album.clone();
    let all_agree = !tag_album.is_empty() && ts.iter().all(|t| t.album == tag_album);
    let mut album_name = if all_agree {
        tag_album
    } else {
        folder_name.clone()
    };
    // Box sets put every disc under the same album tag, so six reels would arrive with one name and
    // the shelf would be unreadable. When the folder itself says which disc it is, that belongs in
    // the label.
    if all_agree && looks_like_disc(&folder_name) {
        album_name.push_str(" · ");
        album_name.push_str(&folder_name);
    }

    // Album artist when tagged, otherwise the first track's artist. Not a vote: on a various-artists
    // folder a majority choice would silently rename the record, and the folder name is already
    // being used for the album in that case.
    let artist = if !ts[0].album_artist.is_empty() {
        ts[0].album_artist.clone()
    } else {
        ts.iter()
            .map(|t| t.artist.clone())
            .find(|a| !a.is_empty())
            .unwrap_or_default()
    };
    let year = ts.iter().filter_map(|t| t.year).min();
    let duration_secs = ts.iter().map(|t| t.duration_secs).sum();
    let sample_rate = ts[0].sample_rate;
    let bits = if let Some(rate) = ts[0].dsd_rate {
        // "DSD64" beats "176400/DSD": the family is the thing a person recognises
        crate::dsd::dsd_family(rate)
    } else {
        ts[0].bit_depth.label().to_string()
    };
    let codec = ts[0].codec.label().to_string();
    // "continuous" is a claim about the join, so every part of it has to be checkable: one
    // directory (true by construction here), one sample rate (no resample between tracks), and
    // container-exact frame counts (so the sum is the real tape length).
    //
    // An earlier draft tested "all one rate" with `v.iter().map(rate).collect::<Vec<_>>().len() == 1`
    // — the *track* count, not the number of distinct rates — which was false for every album with
    // more than one track, so the deck's CONTINUOUS lamp could never light on a real library.
    let same_rate = ts.iter().all(|t| t.sample_rate == sample_rate);
    let continuous = same_rate && ts.iter().all(|t| t.frame_count_exact);

    Reel {
        album: album_name,
        artist,
        year,
        genre: ts[0].genre.clone(),
        dir,
        tracks: ts,
        duration_secs,
        sample_rate,
        bits,
        codec,
        continuous,
    }
}

#[cfg(test)]
mod cover_tests {
    use super::cover;

    /// A folder scan with a free-form name still becomes the album cover: rips rarely call it
    /// "cover.jpg", and a missing embedded picture must not leave the sleeve empty.
    #[test]
    fn cover_falls_back_to_any_folder_image() {
        let dir = std::env::temp_dir().join(format!("audioflow-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Artist - Album.jpg"), b"jpeg-bytes").unwrap();
        let got = cover(&dir).expect("folder image");
        assert_eq!(got.0, "image/jpeg");
        assert_eq!(got.1, b"jpeg-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A named cover wins over an unrelated, larger picture (a booklet scan).
    #[test]
    fn cover_prefers_a_named_cover() {
        let dir =
            std::env::temp_dir().join(format!("audioflow-cover-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("booklet.png"), vec![0u8; 4096]).unwrap();
        std::fs::write(dir.join("cover.jpg"), b"tiny-cover").unwrap();
        let got = cover(&dir).expect("cover");
        assert_eq!(got.0, "image/jpeg");
        assert_eq!(got.1, b"tiny-cover");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
