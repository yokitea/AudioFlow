//! MPRIS: media keys, panel widgets and lock-screen controls drive the deck through the standard
//! D-Bus interface instead of the app inventing its own shortcuts.
//!
//! The interface lives on its own thread because D-Bus is a blocking socket and the engine already
//! has one thread for playback. State is polled from the engine at a few hundred milliseconds:
//! media keys are not sample-accurate, and a poll keeps this module from having to subscribe to
//! every transport change in the engine.
//!
//! Linux only, and optional: with no session bus (a bare console, a CI box) the thread logs one
//! debug line and the deck keeps working with the mouse.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::Manager;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{ObjectPath, Value};

use crate::engine_thread::{EngineProxy, NowPlaying, Req, Resp};

const NAME: &str = "org.mpris.MediaPlayer2.audioflow";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

/// Spawn the MPRIS thread. Failure to reach the bus is not an error the deck should show: the
/// player is still perfectly usable with the mouse.
pub fn spawn(app: tauri::AppHandle, proxy: EngineProxy) {
    let _ = std::thread::Builder::new()
        .name("af-mpris".into())
        .spawn(move || match serve(app, proxy) {
            Ok(()) => {}
            Err(e) => log::debug!("MPRIS unavailable: {e}"),
        });
}

fn serve(app: tauri::AppHandle, proxy: EngineProxy) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::session()?;
    conn.request_name(NAME)?;

    let now = Arc::new(Mutex::new(ask(&proxy)));
    let os = conn.object_server();
    os.at(PATH, Root { app })?;
    os.at(
        PATH,
        Player {
            proxy: proxy.clone(),
            now: now.clone(),
        },
    )?;

    loop {
        std::thread::sleep(Duration::from_millis(400));
        let fresh = ask(&proxy);
        let mut cur = now.lock().unwrap_or_else(|e| e.into_inner());
        let changed = cur.changes(&fresh);
        *cur = fresh;
        let metadata = cur.metadata();
        let caps = cur.caps();
        drop(cur);

        let mut map: HashMap<&str, Value<'static>> = HashMap::new();
        if changed.0 {
            map.insert("PlaybackStatus", Value::from(cur_status(&now)));
        }
        if changed.1 {
            map.insert("Metadata", Value::from(metadata));
        }
        if changed.2 {
            for (k, v) in caps {
                map.insert(k, v);
            }
        }
        if !map.is_empty() {
            let _ = conn.emit_signal(
                None::<&str>,
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(PLAYER, map, Vec::<&str>::new()),
            );
        }
    }
}

fn cur_status(now: &Arc<Mutex<NowPlaying>>) -> &'static str {
    let n = now.lock().unwrap_or_else(|e| e.into_inner());
    if n.playing {
        "Playing"
    } else if n.paused {
        "Paused"
    } else {
        "Stopped"
    }
}

fn ask(proxy: &EngineProxy) -> NowPlaying {
    match proxy.call(Req::NowPlaying) {
        Resp::NowPlaying(n) => n,
        _ => NowPlaying {
            album: String::new(),
            artist: String::new(),
            title: String::new(),
            track: 0,
            length_secs: 0.0,
            position_secs: 0.0,
            src_rate: 0,
            playing: false,
            paused: false,
            dir: String::new(),
            has_next: false,
            has_prev: false,
        },
    }
}

impl NowPlaying {
    /// Which MPRIS properties changed: playback status, metadata, capabilities.
    fn changes(&self, o: &NowPlaying) -> (bool, bool, bool) {
        let status = (self.playing, self.paused) != (o.playing, o.paused);
        let meta = self.track != o.track
            || self.title != o.title
            || self.artist != o.artist
            || self.album != o.album
            || (self.length_secs - o.length_secs).abs() > 0.01;
        let caps = (self.has_next, self.has_prev, self.playing || self.paused)
            != (o.has_next, o.has_prev, o.playing || o.paused);
        (status, meta, caps)
    }

    fn caps(&self) -> Vec<(&'static str, Value<'static>)> {
        vec![
            ("CanGoNext", Value::from(self.has_next)),
            ("CanGoPrevious", Value::from(self.has_prev)),
            ("CanPlay", Value::from(!self.playing)),
            ("CanPause", Value::from(self.playing)),
        ]
    }

    fn metadata(&self) -> HashMap<String, Value<'static>> {
        let mut m: HashMap<String, Value<'static>> = HashMap::new();
        let id = format!("/org/audioflow/track/{}", self.track);
        if let Ok(p) = ObjectPath::try_from(id) {
            m.insert("mpris:trackid".into(), Value::from(p));
        }
        m.insert(
            "mpris:length".into(),
            Value::from((self.length_secs * 1e6) as i64),
        );
        m.insert("xesam:title".into(), Value::from(self.title.clone()));
        m.insert(
            "xesam:artist".into(),
            Value::from(vec![self.artist.clone()]),
        );
        m.insert("xesam:album".into(), Value::from(self.album.clone()));
        m.insert(
            "xesam:trackNumber".into(),
            Value::from(self.track as i32 + 1),
        );
        m
    }

    fn status(&self) -> &'static str {
        if self.playing {
            "Playing"
        } else if self.paused {
            "Paused"
        } else {
            "Stopped"
        }
    }
}

struct Root {
    app: tauri::AppHandle,
}

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> &'static str {
        "AudioFlow"
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> &'static str {
        "audioflow"
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<&str> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<&str> {
        Vec::new()
    }

    fn raise(&self) {
        if let Some(w) = self.app.get_webview_window("main") {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
        }
    }

    fn quit(&self) {}
}

struct Player {
    proxy: EngineProxy,
    now: Arc<Mutex<NowPlaying>>,
}

impl Player {
    fn read(&self) -> std::sync::MutexGuard<'_, NowPlaying> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        self.read().status()
    }

    #[zbus(property)]
    fn loop_status(&self) -> String {
        "None".to_string()
    }

    #[zbus(property)]
    fn set_loop_status(&self, _v: String) {}

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, _v: f64) {}

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn set_shuffle(&self, _v: bool) {}

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, Value<'static>> {
        self.read().metadata()
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        1.0
    }

    /// MPRIS volume is linear 0..1; the deck's knob is dB attenuation, so the setter converts.
    #[zbus(property)]
    fn set_volume(&self, v: f64) {
        let db = if v <= 0.001 {
            -60.0
        } else {
            (20.0 * v.log10()).clamp(-60.0, 0.0) as f32
        };
        self.proxy.notify(Req::SetVolume(db));
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        (self.read().position_secs * 1e6) as i64
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.read().has_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.read().has_prev
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        !self.read().playing
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.read().playing
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }

    fn play(&self) {
        self.proxy.notify(Req::Play);
    }

    fn pause(&self) {
        self.proxy.notify(Req::Pause);
    }

    fn play_pause(&self) {
        let playing = self.read().playing;
        self.proxy
            .notify(if playing { Req::Pause } else { Req::Play });
    }

    fn stop(&self) {
        self.proxy.notify(Req::Stop);
    }

    fn next(&self) {
        self.proxy.notify(Req::Next);
    }

    fn previous(&self) {
        self.proxy.notify(Req::Prev);
    }

    /// Relative seek, in microseconds (may be negative).
    fn seek(&self, offset: i64) {
        let n = self.read();
        let target = n.position_secs + offset as f64 / 1e6;
        if target < 0.0 || n.src_rate == 0 {
            return;
        }
        let frame = (target * n.src_rate as f64) as u64;
        let track = n.track;
        drop(n);
        self.proxy.notify(Req::SeekTrack { track, frame });
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let _ = track_id;
        if position < 0 {
            return;
        }
        let n = self.read();
        if n.src_rate == 0 {
            return;
        }
        let frame = (position as f64 / 1e6 * n.src_rate as f64) as u64;
        let track = n.track;
        drop(n);
        self.proxy.notify(Req::SeekTrack { track, frame });
    }

    /// MPRIS OpenUri: this deck plays albums from the shelf, not arbitrary URLs.
    fn open_uri(&self, uri: &str) {
        let _ = uri;
    }
}
