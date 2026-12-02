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

//! Shared shell for the desktop binary and the Android/iOS library entry point.
//!
//! The desktop `main.rs` is a thin wrapper around `run()`; mobile builds link this crate as a
//! library and call the same `run()` from `#[tauri::mobile_entry_point]`.

#[cfg(target_os = "android")]
mod album_folder;
mod engine_thread;
#[cfg(target_os = "android")]
mod saf;

use engine_thread::{EngineHandle, EngineProxy, Req, Resp};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
#[cfg(desktop)]
use tauri::menu::{Menu, PredefinedMenuItem, Submenu};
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
    // Mutable only on Android, where the shelf is filtered against live SAF grants below.
    #[allow(unused_mut)]
    let mut prefs: Prefs = serde_json::from_str(&body).ok()?;
    // Android grants are persistable, but a listener can revoke one from Settings, and a provider
    // can disappear when its app is uninstalled. Ask the system which grants still exist and drop
    // the rest: an album whose access is gone must not sit on the shelf looking playable. Entries
    // written by older builds (file URIs from ACTION_GET_CONTENT) have no grant at all and are
    // dropped by the same test.
    #[cfg(target_os = "android")]
    {
        let handle = app
            .state::<album_folder::AlbumFolder<tauri::Wry>>()
            .0
            .clone();
        let shelf = std::mem::take(&mut prefs.shelf);
        prefs.shelf = tauri::async_runtime::spawn_blocking(move || {
            shelf
                .into_iter()
                .filter(|entry| album_folder::still_granted(&handle, entry))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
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
#[tauri::command]
async fn pick_album_folders(app: AppHandle) -> Result<Vec<String>, String> {
    // Android: ACTION_OPEN_DOCUMENT_TREE through the Kotlin plugin, which takes a persistable read
    // grant and walks the tree. The shelf entry keeps the tree *and* the folder inside it, because
    // one pick can hold several albums and removing one of them must not remove its siblings.
    //
    // The call blocks until the picker closes: the intent result is delivered on the Android main
    // thread, so this waits from a blocking worker rather than from the async runtime.
    #[cfg(target_os = "android")]
    {
        let handle = app
            .state::<album_folder::AlbumFolder<tauri::Wry>>()
            .0
            .clone();
        return tauri::async_runtime::spawn_blocking(move || album_folder::pick(&handle))
            .await
            .map_err(|e| format!("picker thread: {e}"))?;
    }

    #[cfg(desktop)]
    {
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

    #[cfg(not(any(desktop, target_os = "android")))]
    Err("picking albums is not implemented on this platform".into())
}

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
    oneway(proxy_of(&state)?, Req::Load(index)).await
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
    oneway(proxy_of(&state)?, req).await
}

#[tauri::command]
async fn seek_track(state: State<'_, AppState>, track: usize, frame: u64) -> Result<(), String> {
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,audioflow=info,audioflow_engine=info"),
    )
    .init();

    // Android has no filesystem path for a picked file, only a document URI. Install the opener
    // before the engine thread exists, so the scanner and the decoder both resolve content://
    // through the same ContentResolver call.
    #[cfg(target_os = "android")]
    audioflow_engine::source::set_opener(|uri| saf::open(uri));

    // `mut` is only needed on desktop, where the native menu is attached below.
    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default();
    // One top-level menu and no File/Edit/View/Window/Help: the deck has no text editing,
    // no documents and no windows to manage, so those menus only get in the way. Mobile has no
    // menu bar at all, so this whole block is desktop-only.
    #[cfg(desktop)]
    {
        builder = builder.menu(|app| {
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
        });
    }
    // The Kotlin folder picker (ACTION_OPEN_DOCUMENT_TREE + persistable grant) is registered before
    // any command can ask for one. On desktop the plugin body is empty, but it is only added on
    // Android: the class it loads does not exist anywhere else.
    #[cfg(target_os = "android")]
    {
        builder = builder.plugin(album_folder::plugin());
    }
    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            engine: Mutex::new(None),
            proxy: Mutex::new(None),
        })
        .setup(|app| {
            let handle = EngineHandle::spawn(app.handle().clone());
            let proxy = handle.proxy();
            {
                let st = app.state::<AppState>();
                *st.engine.lock().unwrap() = Some(handle);
                *st.proxy.lock().unwrap() = Some(proxy);
            }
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
