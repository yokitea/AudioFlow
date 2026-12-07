//! AudioFlow — tape deck shell.
//!
//! The UI is static files in `ui/`, loaded through Tauri's bundled asset protocol. There is no dev
//! server and no node_modules: the deck is plain HTML/CSS/JS, which is also what lets this build on
//! an ExFAT volume, where symlinks and node_modules permissions misbehave.
//!
//! Every command is `async` and dispatches through `spawn_blocking` deliberately. A *synchronous*
//! Tauri command runs on the main thread, and `Load` (open files, build the output stream) can take
//! a few hundred milliseconds — long enough to freeze window drawing. The engine thread does the
//! work; these handlers only marshal JSON across the boundary.

//! Desktop shell for AudioFlow.
//!
//! The desktop `main.rs` is a thin wrapper around `run()`.

#[cfg(mobile)]
mod album_folder;
mod engine_thread;
#[cfg(mobile)]
mod media;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(target_os = "macos")]
mod now_playing;
#[cfg(mobile)]
mod saf;

use engine_thread::{EngineHandle, EngineProxy, Req, Resp};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
#[cfg(desktop)]
use tauri::menu::{Menu, PredefinedMenuItem, Submenu};
#[cfg(mobile)]
use tauri::Emitter as _;
use tauri::{AppHandle, Manager, State};

use audioflow_engine::model::{DeckState, EngineConfig, Meters};

struct AppState {
    engine: Mutex<Option<EngineHandle>>,
    /// Cloned handle so commands can move into a blocking task without holding the state lock.
    proxy: Mutex<Option<EngineProxy>>,
}

#[derive(Serialize)]
struct Snapshot {
    deck: DeckState,
    meters: Meters,
}

/// Fire a request that only needs a success/failure answer.
async fn oneway(p: EngineProxy, req: Req) -> Result<(), String> {
    let r = tauri::async_runtime::spawn_blocking(move || match p.call(req) {
        Resp::Ok => Ok(()),
        Resp::Err(e) => Err(e),
        _ => Err("unexpected engine reply".to_string()),
    })
    .await
    .map_err(|e| e.to_string())?;
    r
}

fn proxy_of(state: &State<'_, AppState>) -> Result<EngineProxy, String> {
    let g = state
        .proxy
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    g.clone()
        .ok_or_else(|| "engine thread not started".to_string())
}

// --------------------------------------------------------------------- commands

#[tauri::command]
async fn app_info(app: AppHandle) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "version": app.package_info().version.to_string(),
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        // a debug build says nothing useful about the product's CPU budget; the UI shows this
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "engineVersion": audioflow_engine::VERSION,
    }))
}

#[tauri::command]
async fn list_devices(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let p = proxy_of(&state)?;
    let r = tauri::async_runtime::spawn_blocking(move || p.call(Req::ListDevices))
        .await
        .map_err(|e| e.to_string())?;
    match r {
        Resp::Devices(d, current) => Ok(serde_json::json!({"devices": d, "current": current})),
        Resp::Err(e) => Err(e),
        _ => Err("unexpected engine reply".into()),
    }
}

#[tauri::command]
async fn set_device(state: State<'_, AppState>, id: String) -> Result<(), String> {
    oneway(proxy_of(&state)?, Req::SetDevice(id)).await
}

// ------------------------------------------------------------------- preferences
//
// Kept as one small JSON file in the platform config directory rather than in a plugin: the whole
// surface is three fields, and a plain file is inspectable (`cat ~/Library/Application Support/
// app.audioflow.deck/audioflow.json`) which matters when a bad saved device id is why the deck
// opens silent.

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Prefs {
    config: EngineConfig,
    device_id: String,
    /// Album folders, in the order the user lined them up.
    shelf: Vec<String>,
}

fn prefs_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|d| d.join("audioflow.json"))
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_prefs(app: AppHandle, prefs: Prefs) -> Result<(), String> {
    let p = prefs_path(&app)?;
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(&prefs).map_err(|e| e.to_string())?;
    // write-then-rename so a crash mid-write cannot leave a truncated file that fails to parse on
    // the next launch and silently drops the user's device choice
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

#[tauri::command]
async fn load_prefs(app: AppHandle) -> Option<Prefs> {
    let p = prefs_path(&app).ok()?;
    let body = std::fs::read_to_string(p).ok()?;
    #[allow(unused_mut)]
    let mut prefs: Prefs = serde_json::from_str(&body).ok()?;
    #[cfg(mobile)]
    {
        let valid = album_folder::valid_roots(prefs.shelf.clone());
        if valid.len() != prefs.shelf.len() {
            let _ = app.emit(
                "audioflow://scan",
                serde_json::json!({
                    "state": "skipped",
                    "folder": "shelf",
                    "note": "Beberapa folder SAF kehilangan izin dan dibuang dari shelf",
                }),
            );
            prefs.shelf = valid;
        }
    }
    Some(prefs)
}

/// The folder to read on launch, if the environment says so.
///
/// `AUDIOFLOW_LIBRARY=<path>` accepts either one album folder or a parent whose subfolders are
/// albums, because both are how people actually keep a record collection.
#[tauri::command]
async fn default_library() -> Option<String> {
    std::env::var("AUDIOFLOW_LIBRARY")
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && std::path::Path::new(p).is_dir())
}

/// Read album folders into the deck's shelf. Not awaited: results arrive as `audioflow://reels`,
/// one delivery per folder, and failures as `audioflow://scan`.
/// Show the native folder picker and return the chosen album folders.
///
/// Deliberately on the Rust side. The JS guest binding (`window.__TAURI__.dialog`) needs the
/// plugin's injected script to survive the page CSP, and when it does not, the button silently does
/// nothing — which is exactly what "Add albums…" did when the app was started as a bare binary
/// instead of a bundle. A command cannot fail that quietly: the error reaches the deck's toast.
#[cfg(desktop)]
#[tauri::command]
async fn pick_album_folders(app: AppHandle) -> Result<Vec<String>, String> {
    use tauri_plugin_dialog::{DialogExt, FilePath};
    let (tx, rx) = tokio::sync::oneshot::channel::<Vec<String>>();
    app.dialog()
        .file()
        .set_title("Choose album folders")
        .pick_folders(move |paths: Option<Vec<FilePath>>| {
            let v = paths
                .unwrap_or_default()
                .into_iter()
                .map(|p| match p {
                    FilePath::Path(p) => p.to_string_lossy().into_owned(),
                    FilePath::Url(u) => u.to_string(),
                })
                .collect();
            let _ = tx.send(v);
        });
    rx.await.map_err(|e| format!("picker closed: {e}"))
}

/// SAF tree picker. The Kotlin bridge launches `ACTION_OPEN_DOCUMENT_TREE` and
/// calls back into Rust with a persistable `content://` URI.
#[cfg(mobile)]
#[tauri::command]
async fn pick_album_folders(_app: AppHandle) -> Result<Vec<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    saf::arm_pick(tx);
    tauri::async_runtime::spawn_blocking(|| saf::pick_tree())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let uri = rx.await.map_err(|e| format!("picker closed: {e}"))?;
    if uri.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec![uri])
    }
}

#[cfg(desktop)]
#[tauri::command]
async fn scan_shelf(
    app: AppHandle,
    state: State<'_, AppState>,
    roots: Vec<String>,
) -> Result<(), String> {
    let g = state
        .engine
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    let h = g.as_ref().ok_or("engine thread not started")?;
    // An empty shelf is a legitimate request: it clears the deck. Only a picker that returned
    // nothing has to be rejected, and that call site checks `length` itself.
    h.scan(app, roots);
    Ok(())
}

#[cfg(mobile)]
#[tauri::command]
async fn scan_shelf(
    app: AppHandle,
    state: State<'_, AppState>,
    roots: Vec<String>,
) -> Result<(), String> {
    let g = state
        .engine
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    let h = g.as_ref().ok_or("engine thread not started")?;
    h.scan_saf(app, roots);
    Ok(())
}

/// Turn a drop of files or folders into album folders: a dropped file counts as its parent folder,
/// because the shelf holds albums, not tracks. Duplicates are dropped in order.
#[tauri::command]
fn album_folders(paths: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let path = std::path::Path::new(&p);
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else {
            match path.parent() {
                Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
                _ => continue,
            }
        };
        let s = dir.to_string_lossy().into_owned();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

#[tauri::command]
async fn load_reel(state: State<'_, AppState>, index: usize) -> Result<(), String> {
    log::info!("load_reel({index})");
    // Loading a reel starts playback (see Req::Load), so the Android media
    // service must come up before the first frame, exactly as for PLAY.
    #[cfg(mobile)]
    media::notify_transport("play");
    oneway(proxy_of(&state)?, Req::Load(index)).await
}

/// Front cover of an album folder as a data URL, or null when there is none. On demand: the deck
/// asks when an album is selected, so megabyte covers never ride the shelf payload. Reading the
/// file is blocking work, so it runs off the main thread like every other command.
#[cfg(desktop)]
#[tauri::command]
async fn cover_art(dir: String) -> Result<Option<String>, String> {
    use base64::Engine as _;
    tauri::async_runtime::spawn_blocking(move || {
        audioflow_engine::library::cover(std::path::Path::new(&dir)).map(|(mime, data)| {
            format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(data)
            )
        })
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(mobile)]
#[tauri::command]
async fn cover_art(dir: String) -> Result<Option<String>, String> {
    use base64::Engine as _;
    tauri::async_runtime::spawn_blocking(move || {
        album_folder::cover_for_key(&dir).map(|opt| {
            opt.map(|(mime, data)| {
                format!(
                    "data:{mime};base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(data)
                )
            })
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn transport(state: State<'_, AppState>, which: String) -> Result<(), String> {
    let req = match which.as_str() {
        "play" => Req::Play,
        "pause" => Req::Pause,
        "stop" => Req::Stop,
        "next" => Req::Next,
        "prev" => Req::Prev,
        other => return Err(format!("unknown transport command {other}")),
    };
    #[cfg(mobile)]
    media::notify_transport(&which);
    oneway(proxy_of(&state)?, req).await
}

#[tauri::command]
async fn seek_track(state: State<'_, AppState>, track: usize, frame: u64) -> Result<(), String> {
    log::info!("seek_track(track={track}, frame={frame})");
    oneway(proxy_of(&state)?, Req::SeekTrack { track, frame }).await
}

#[tauri::command]
async fn set_config(state: State<'_, AppState>, cfg: EngineConfig) -> Result<(), String> {
    oneway(proxy_of(&state)?, Req::SetConfig(cfg)).await
}

/// The listening volume, in dB. Separate from `set_config` so turning the knob does not rewrite the
/// whole console (and therefore the preference file) on every pointer move.
#[tauri::command]
async fn set_volume(state: State<'_, AppState>, db: f32) -> Result<(), String> {
    oneway(proxy_of(&state)?, Req::SetVolume(db)).await
}

/// One round trip for the whole instrument face, polled at ~30 Hz by the deck.
#[tauri::command]
async fn snapshot(state: State<'_, AppState>) -> Result<Snapshot, String> {
    let p = proxy_of(&state)?;
    let r = tauri::async_runtime::spawn_blocking(move || p.call(Req::Snapshot))
        .await
        .map_err(|e| e.to_string())?;
    match r {
        Resp::State(d, m) => Ok(Snapshot {
            deck: *d,
            meters: *m,
        }),
        Resp::Err(e) => Err(e),
        _ => Err("unexpected engine reply".into()),
    }
}

/// Work around a WebKitGTK + Mesa crash on this class of machine: with the DMA-BUF renderer on,
/// closing the window frees corrupted heap ("free(): corrupted unsorted chunks"), and it can crash
/// mid-session too. It is a driver bug, not ours, and the software path is plenty for a 2D deck.
/// Only set when the environment does not already say otherwise, so a working GPU config can opt
/// back in.
#[cfg(target_os = "linux")]
fn webview_env_workarounds() {
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // 2021 edition: set_var is safe here, and this runs before any thread is spawned.
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
}

#[cfg(not(target_os = "linux"))]
fn webview_env_workarounds() {}

#[cfg(desktop)]
fn app_builder() -> tauri::Builder<tauri::Wry> {
    // One top-level menu and no File/Edit/View/Window/Help: the deck has no text editing,
    // no documents and no windows to manage, so those menus only get in the way.
    tauri::Builder::default().menu(|app| {
        let about = PredefinedMenuItem::about(app, Some("About AudioFlow"), None)?;
        let hide = PredefinedMenuItem::hide(app, None)?;
        let hide_others = PredefinedMenuItem::hide_others(app, None)?;
        let show_all = PredefinedMenuItem::show_all(app, None)?;
        let sep = PredefinedMenuItem::separator(app)?;
        let quit = PredefinedMenuItem::quit(app, None)?;
        let app_menu = Submenu::with_items(
            app,
            "AudioFlow",
            true,
            &[&about, &hide, &hide_others, &show_all, &sep, &quit],
        )?;
        Menu::with_items(app, &[&app_menu])
    })
}

#[cfg(mobile)]
fn app_builder() -> tauri::Builder<tauri::Wry> {
    // Native menus and window controls have no mobile equivalent; the deck is all webview.
    tauri::Builder::default()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    webview_env_workarounds();
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,audioflow=info,audioflow_engine=info"),
    )
    .init();

    let builder = app_builder();
    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            engine: Mutex::new(None),
            proxy: Mutex::new(None),
        })
        .setup(|app| {
            // The engine's byte door must use content:// before any feeder thread starts.
            #[cfg(mobile)]
            saf::install();
            let handle = EngineHandle::spawn(app.handle().clone());
            #[cfg(mobile)]
            handle.install_media_control();
            let proxy = handle.proxy();
            {
                let st = app.state::<AppState>();
                *st.engine.lock().unwrap() = Some(handle);
                *st.proxy.lock().unwrap() = Some(proxy.clone());
            }
            // Media keys and panel widgets speak MPRIS. Optional by design: no session bus just
            // means the deck is driven by the mouse.
            #[cfg(target_os = "linux")]
            mpris::spawn(app.handle().clone(), proxy);
            // Media keys and the system Now Playing widget on macOS.
            #[cfg(target_os = "macos")]
            now_playing::spawn(app.handle().clone(), proxy);
            log::info!(
                "AudioFlow {} — engine thread up",
                app.package_info().version
            );
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            list_devices,
            set_device,
            pick_album_folders,
            save_prefs,
            load_prefs,
            default_library,
            scan_shelf,
            album_folders,
            load_reel,
            cover_art,
            transport,
            seek_track,
            set_config,
            set_volume,
            snapshot
        ])
        .build(tauri::generate_context!())
        .expect("failed to build AudioFlow")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                // Notify only. The engine thread stops the stream and joins the feeder; the process
                // is leaving whether or not that finishes first.
                if let Some(st) = app.try_state::<AppState>() {
                    if let Ok(g) = st.proxy.lock() {
                        if let Some(p) = g.as_ref() {
                            p.notify(Req::Shutdown);
                        }
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::album_folders;

    /// A dropped folder is already an album; a dropped file belongs to the folder that holds it.
    /// Both land in the same list, once, in the order they were dropped — that list is what the
    /// shelf is rebuilt from.
    #[test]
    fn dropped_paths_become_album_folders() {
        let root = std::env::temp_dir().join(format!("audioflow-drop-{}", std::process::id()));
        let album = root.join("Album");
        std::fs::create_dir_all(&album).expect("temp album folder");
        let track = album.join("01 Track.wav");
        std::fs::write(&track, b"x").expect("temp track");

        let folder = album.to_string_lossy().into_owned();
        let file = track.to_string_lossy().into_owned();
        let got = album_folders(vec![file.clone(), folder.clone(), file]);
        assert_eq!(got, vec![folder]);

        // A path whose parent is the filesystem root still yields a usable folder.
        let deep = root.join("Album").join("missing.flac");
        let got = album_folders(vec![deep.to_string_lossy().into_owned()]);
        assert_eq!(got, vec![album.to_string_lossy().into_owned()]);

        std::fs::remove_dir_all(&root).expect("cleanup");
    }
}
