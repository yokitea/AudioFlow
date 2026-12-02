//! The engine thread.
//!
//! `cpal::Stream` is `!Send` on macOS (it wraps an AudioUnit pointer CoreAudio expects to be
//! created, stopped and released on one thread) and `!Sync` everywhere. That rules out handing a
//! `Player` to Tauri's state manager: commands run on arbitrary threads from the async pool, so two
//! commands could touch the stream from two different threads at once.
//!
//! So exactly one thread owns the player and everything else talks to it through a request/reply
//! channel. The cost is one context switch per command — tens of microseconds against a ~30 Hz UI
//! poll. What it buys:
//!
//!   * no `unsafe impl Send` wrapper and no lock-ordering questions;
//!   * a transport command can never interleave with another one's device teardown;
//!   * a multi-second library scan cannot stall playback, because scans run on their own thread and
//!     deliver their result back through the same channel.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;

use tauri::Emitter;

use audioflow_engine::device::DeviceInfo;
#[cfg(not(target_os = "android"))]
use audioflow_engine::library::album;
use audioflow_engine::library::Reel;
use audioflow_engine::model::{DeckState, EngineConfig, Meters, TrackInfo, TIME_BUCKETS};
use audioflow_engine::Player;

pub enum Req {
    /// Reels delivered by the shelf reader, replaced wholesale after every folder.
    SetReels(Vec<Reel>),
    ListDevices,
    SetDevice(String),
    /// Load reel `index` and start playing it.
    Load(usize),
    Play,
    Pause,
    Stop,
    Next,
    Prev,
    SeekTrack {
        track: usize,
        frame: u64,
    },
    SetConfig(EngineConfig),
    /// Listening volume in dB, attenuation only.
    SetVolume(f32),
    Snapshot,
    Shutdown,
}

pub enum Resp {
    Ok,
    /// The device list plus the id the engine is actually using, so the UI can preselect it
    /// instead of guessing from "is_default" (which is the OS default, not this app's choice).
    Devices(Vec<DeviceInfo>, String),
    State(Box<DeckState>, Box<Meters>),
    Err(String),
}

struct Packet {
    req: Req,
    reply: Option<Sender<Resp>>,
}

/// Cheap-to-clone view of the engine channel, so Tauri commands can hand a copy to a blocking
/// thread without locking the whole app state.
#[derive(Clone)]
pub struct EngineProxy {
    tx: Sender<Packet>,
}

impl EngineProxy {
    fn new(tx: Sender<Packet>) -> EngineProxy {
        EngineProxy { tx }
    }

    pub fn call(&self, req: Req) -> Resp {
        let (rtx, rrx) = channel::<Resp>();
        if self
            .tx
            .send(Packet {
                req,
                reply: Some(rtx),
            })
            .is_err()
        {
            return Resp::Err("engine thread is not running".into());
        }
        match rrx.recv() {
            Ok(r) => r,
            Err(_) => Resp::Err("engine thread closed the reply channel".into()),
        }
    }

    pub fn notify(&self, req: Req) {
        let _ = self.tx.send(Packet { req, reply: None });
    }
}

pub struct EngineHandle {
    proxy: EngineProxy,
    join: Option<JoinHandle<()>>,
}

impl EngineHandle {
    pub fn spawn(app: tauri::AppHandle) -> EngineHandle {
        let (tx, rx) = channel::<Packet>();
        let join = std::thread::Builder::new()
            .name("af-engine".into())
            // decoding a 192 kHz / 8-channel FLAC block plus a 192-tap FIR wants more than the
            // default 2 MB headroom when the stack also holds the scratch buffers.
            .stack_size(4 * 1024 * 1024)
            .spawn(move || engine_main(app, rx))
            .expect("spawn engine thread");
        EngineHandle {
            proxy: EngineProxy::new(tx),
            join: Some(join),
        }
    }

    pub fn proxy(&self) -> EngineProxy {
        self.proxy.clone()
    }

    /// Read `dirs` on a worker thread. Never runs on the engine thread: the first folder may be on
    /// a spindle that has to spin up, and transport controls must not wait for it.
    pub fn scan(&self, app: tauri::AppHandle, dirs: Vec<String>) {
        start_shelf(app, self.proxy.tx.clone(), dirs);
    }

    pub fn shutdown(&self) {
        self.proxy.notify(Req::Shutdown);
    }

    pub fn join(&mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for EngineHandle {
    /// Stop the stream before the process tears down. Letting a live AudioUnit go with the process
    /// is what produces the truncated last block and, on some devices, a click on quit.
    fn drop(&mut self) {
        self.shutdown();
        self.join();
    }
}

fn engine_main(app: tauri::AppHandle, rx: Receiver<Packet>) {
    let mut player = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(Player::new)) {
        Ok(p) => p,
        Err(_) => {
            let _ = app.emit("audioflow://fatal", "could not open an audio output device");
            return;
        }
    };
    let mut reels: Vec<Reel> = Vec::new();
    let mut reported = Stalls::default();

    while let Ok(pkt) = rx.recv() {
        // Shutdown is checked before dispatch so the answer can still be delivered to whoever asked
        // (the window-close handler fires it without a reply slot, which is why replies are Option).
        let last = matches!(pkt.req, Req::Shutdown);
        // Counters live in the FeedStatus, which a new reel rebuilds from zero. The logger's
        // high-water marks must follow, or a quiet album loaded after a bad one can never warn
        // about its own stalls again.
        if matches!(pkt.req, Req::Load(_)) {
            reported.reset();
        }
        let resp = handle(pkt.req, &mut player, &mut reels);
        if let Resp::State(state, _) = &resp {
            reported.report(state);
        }
        if let Some(r) = pkt.reply {
            let _ = r.send(resp);
        }
        if last {
            break;
        }
    }
    player.shutdown();
}

/// Timing faults the engine can measure but cannot fix: the OS not waking the audio thread, and
/// storage answering slower than the ring lasts. Both are heard as "the deck glitched", so the log
/// names whichever one actually happened. The single thresholds still name the gross faults; the
/// histograms catch the deck that is a few milliseconds late on every callback, or has a cluster
/// of moderate reads, which used to look perfectly healthy in every counter.
#[derive(Default)]
struct Stalls {
    late: u32,
    slow: u32,
    cb_hist: [u32; TIME_BUCKETS],
    io_hist: [u32; TIME_BUCKETS],
    last_log: Option<std::time::Instant>,
}

impl Stalls {
    fn reset(&mut self) {
        *self = Stalls::default();
    }

    fn report(&mut self, d: &DeckState) {
        if d.cb_late > self.late {
            self.late = d.cb_late;
            log::warn!(
                "device: {} late callback(s), worst {} ms past its buffer",
                d.cb_late,
                d.cb_late_max_us / 1000
            );
        }
        if d.read_slow > self.slow {
            self.slow = d.read_slow;
            log::warn!(
                "storage: {} slow read(s), worst {} ms",
                d.read_slow,
                d.read_slow_max_us / 1000
            );
        }

        // The snapshot poll runs ~30 Hz. Logging on every bucket change would flood the file,
        // so publish a distribution at most once a second and only when a bucket above normal
        // jitter moved. Bucket 0 grows on every healthy callback and says nothing.
        let now = std::time::Instant::now();
        if self
            .last_log
            .map(|t| t.elapsed() < std::time::Duration::from_secs(1))
            .unwrap_or(false)
        {
            return;
        }
        let moved = |cur: &[u32; TIME_BUCKETS], old: &[u32; TIME_BUCKETS]| {
            cur.iter()
                .skip(1)
                .zip(old.iter().skip(1))
                .any(|(c, o)| c > o)
        };
        if moved(&d.cb_hist, &self.cb_hist) || moved(&d.io_hist, &self.io_hist) {
            log::warn!(
                "timing over {} callbacks: lateness {:?}, IO {:?} (buckets <=2, 2-5, 5-10, \
                 10-20, 20-50, 50-100, 100-250, >250 ms)",
                d.cb_total,
                d.cb_hist,
                d.io_hist
            );
        }
        self.cb_hist = d.cb_hist;
        self.io_hist = d.io_hist;
        self.last_log = Some(now);
    }
}

fn handle(req: Req, p: &mut Player, reels: &mut Vec<Reel>) -> Resp {
    let fail = |e: audioflow_engine::EngineError| Resp::Err(e.to_string());
    match req {
        Req::SetReels(r) => {
            // Emptying the shelf empties the deck. Leaving the old tracks loaded would let PLAY
            // start an album that no longer appears anywhere in the window.
            if r.is_empty() {
                p.unload();
            }
            *reels = r;
            Resp::Ok
        }
        Req::ListDevices => Resp::Devices(p.devices().to_vec(), p.device_id().to_string()),
        Req::SetDevice(id) => match p.set_device(&id) {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::Load(i) => {
            let tracks: Vec<TrackInfo> = match reels.get(i) {
                Some(r) => r.tracks.clone(),
                None => return Resp::Err("album is not in the scanned library".into()),
            };
            if tracks.is_empty() {
                return Resp::Err("album has no playable tracks".into());
            }
            if let Err(e) = p.load_reel(&tracks) {
                return fail(e);
            }
            match p.play() {
                Ok(()) => Resp::Ok,
                Err(e) => fail(e),
            }
        }
        Req::Play => match p.play() {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::Pause => match p.pause() {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::Stop => match p.stop() {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::Next => match p.next_track() {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::Prev => match p.prev_track() {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::SeekTrack { track, frame } => match p.seek_track(track, frame) {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::SetConfig(cfg) => match p.set_config(cfg) {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::SetVolume(db) => match p.set_volume(db) {
            Ok(()) => Resp::Ok,
            Err(e) => fail(e),
        },
        Req::Snapshot => Resp::State(Box::new(p.deck_state()), Box::new(p.meters())),
        Req::Shutdown => {
            p.stop().ok();
            p.shutdown();
            Resp::Ok
        }
    }
}

/// Read a shelf on a worker thread.
///
/// Desktop: one folder at a time, delivering the reels it found before moving on — an album is a
/// dozen file reads, so the first record is on screen in well under a second even if the shelf has
/// ten and the drive is spinning up. There is no recursive walk anywhere in this app on purpose —
/// see `library::album`.
///
/// Android: the shelf holds one opaque entry per picker selection (a JSON array of document URIs,
/// see `pick_album_folders`). SAF has no folders to walk, so the selection *is* the album, and the
/// scan resolves each URI through the platform opener installed in `run()`.
fn start_shelf(app: tauri::AppHandle, tx: Sender<Packet>, dirs: Vec<String>) {
    std::thread::spawn(move || {
        // Clearing the shelf is a scan of zero folders: say so once, or the deck keeps showing the
        // albums that were just removed.
        if dirs.is_empty() {
            let _ = tx.send(Packet {
                req: Req::SetReels(Vec::new()),
                reply: None,
            });
            let _ = app.emit(
                "audioflow://reels",
                serde_json::json!({"albums": 0, "tracks": 0, "seconds": 0.0, "reels": []}),
            );
            return;
        }
        #[cfg(target_os = "android")]
        saf_shelf(&app, &tx, &dirs);
        #[cfg(not(target_os = "android"))]
        desktop_shelf(&app, &tx, &dirs);
    });
}

#[cfg(not(target_os = "android"))]
fn desktop_shelf(app: &tauri::AppHandle, tx: &Sender<Packet>, dirs: &[String]) {
    let t0 = std::time::Instant::now();
    let mut all: Vec<Reel> = Vec::new();
    for d in dirs {
        match album(std::path::Path::new(d)) {
            Ok(mut v) => {
                let n: usize = v.iter().map(|r| r.tracks.len()).sum();
                println!("  {d}: {} reel(s), {n} tracks", v.len());
                all.append(&mut v);
                // A mixed folder is a valid album, so it must not raise an error. But silently
                // dropping its WavPack/APE tracks is still worth one line on the deck: the
                // listener can then convert those files instead of wondering where they went.
                if let Some(note) =
                    audioflow_engine::library::undecodable_note(std::path::Path::new(d))
                {
                    let _ = app.emit(
                        "audioflow://scan",
                        serde_json::json!({"state": "skipped", "folder": d, "note": note}),
                    );
                }
            }
            Err(e) => {
                let _ = app.emit(
                    "audioflow://scan",
                    serde_json::json!({"state": "error", "folder": d, "error": e.to_string()}),
                );
            }
        }
        // progressive: hand what we have to the engine and to the UI after every folder
        let _ = tx.send(Packet {
            req: Req::SetReels(all.clone()),
            reply: None,
        });
        let _ = app.emit(
            "audioflow://reels",
            serde_json::json!({
                "albums": all.len(),
                "tracks": all.iter().map(|r| r.tracks.len()).sum::<usize>(),
                "seconds": t0.elapsed().as_secs_f64(),
                "reels": all,
            }),
        );
    }
}

#[cfg(target_os = "android")]
fn saf_shelf(app: &tauri::AppHandle, tx: &Sender<Packet>, roots: &[String]) {
    use crate::album_folder::{self, Selection};
    use audioflow_engine::library::PickedFile;
    use std::collections::HashMap;
    use tauri::Manager;

    let t0 = std::time::Instant::now();
    let Some(handle) = app
        .try_state::<album_folder::AlbumFolder<tauri::Wry>>()
        .map(|s| s.0.clone())
    else {
        let _ = app.emit(
            "audioflow://scan",
            serde_json::json!({
                "state": "error",
                "folder": "",
                "error": "the folder picker is not available in this build",
            }),
        );
        return;
    };

    // One walk per tree, however many albums were taken from it: a shelf holding five albums from
    // the same folder must not list that folder five times. Each entry is walked at most once even
    // though the recursion is repeated for the entries that follow it.
    let mut trees: HashMap<String, Result<album_folder::PickedTree, String>> = HashMap::new();
    let mut all: Vec<Reel> = Vec::new();

    for root in roots {
        let selection = Selection::parse(root);
        let walked = trees
            .entry(selection.tree.clone())
            .or_insert_with(|| album_folder::list(&handle, &selection.tree));
        let tree = match walked {
            Ok(t) => t,
            Err(e) => {
                let _ = app.emit(
                    "audioflow://scan",
                    serde_json::json!({"state": "error", "folder": root, "error": e}),
                );
                continue;
            }
        };
        if tree.truncated {
            let _ = app.emit(
                "audioflow://scan",
                serde_json::json!({
                    "state": "skipped",
                    "folder": root,
                    "note": "this folder holds more audio than the deck will read at once",
                }),
            );
        }

        // A bare tree entry asks for everything; an entry written by the picker asks for one album.
        let albums: Vec<&album_folder::PickedAlbum> = match selection.album(tree) {
            Some(album) => vec![album],
            None => tree.albums.iter().collect(),
        };
        if albums.is_empty() {
            let _ = app.emit(
                "audioflow://scan",
                serde_json::json!({
                    "state": "skipped",
                    "folder": root,
                    "note": "no audio files in this folder",
                }),
            );
            continue;
        }

        for album in albums {
            let picked: Vec<PickedFile> = album
                .files
                .iter()
                .map(|f| PickedFile {
                    uri: f.uri.clone(),
                    name: f.name.clone(),
                })
                .collect();
            let Some(mut reel) =
                audioflow_engine::library::album_from_picked(&picked, &album.label)
            else {
                let _ = app.emit(
                    "audioflow://scan",
                    serde_json::json!({
                        "state": "skipped",
                        "folder": root,
                        "note": "none of the files in this folder could be decoded",
                    }),
                );
                continue;
            };
            // The shelf entry is the reel's identity: the deck removes the entry that equals this
            // and remembers the selection by it across a rescan.
            reel.dir = root.clone();
            all.push(reel);
            let _ = tx.send(Packet {
                req: Req::SetReels(all.clone()),
                reply: None,
            });
            let _ = app.emit(
                "audioflow://reels",
                serde_json::json!({
                    "albums": all.len(),
                    "tracks": all.iter().map(|r| r.tracks.len()).sum::<usize>(),
                    "seconds": t0.elapsed().as_secs_f64(),
                    "reels": all,
                }),
            );
        }
    }
}
