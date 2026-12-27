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
#[cfg(desktop)]
mod library_index;
#[cfg(mobile)]
mod media;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(target_os = "macos")]
mod now_playing;
#[cfg(mobile)]
mod saf;

use engine_thread::{EngineHandle, EngineProxy, NowPlaying, Req, Resp};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex;
#[cfg(all(desktop, target_os = "macos"))]
use tauri::menu::{Menu, PredefinedMenuItem, Submenu};
use tauri::Emitter as _;
use tauri::{AppHandle, Manager, State};

use audioflow_engine::model::{DeckState, EngineConfig, Meters};

/// The shelf is capped so the deck stays a shelf, not a playlist. Fifteen is five or six hours
/// of music and keeps the right-hand panel readable.
const SHELF_LIMIT: usize = 15;

struct AppState {
    engine: Mutex<Option<EngineHandle>>,
    /// Cloned handle so commands can move into a blocking task without holding the state lock.
    proxy: Mutex<Option<EngineProxy>>,
    /// Serialises read-modify-write cycles on audioflow.json now that two windows can touch it.
    prefs_lock: Mutex<()>,
    #[cfg(desktop)]
    library: Mutex<Option<library_index::LibraryHandle>>,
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
    #[serde(default)]
    shelf: Vec<String>,
    /// Library catalogue switch. Desktop only; the field is kept in the shared prefs struct so
    /// old audioflow.json files stay readable and mobile ignores it.
    #[serde(default)]
    library_enabled: bool,
}

fn default_prefs() -> Prefs {
    Prefs {
        config: EngineConfig::default(),
        device_id: String::new(),
        shelf: Vec::new(),
        library_enabled: false,
    }
}

fn prefs_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|d| d.join("audioflow.json"))
        .map_err(|e| e.to_string())
}

fn read_prefs_file(path: &std::path::Path) -> Option<Prefs> {
    let body = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&body).ok()
}

fn write_prefs_file(path: &std::path::Path, prefs: &Prefs) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(prefs).map_err(|e| e.to_string())?;
    // write-then-rename so a crash mid-write cannot leave a truncated file that fails to parse on
    // the next launch and silently drops the user's device choice
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn load_prefs_file(app: &AppHandle) -> Result<Option<Prefs>, String> {
    let p = prefs_path(app)?;
    Ok(read_prefs_file(&p))
}

fn save_prefs_file(app: &AppHandle, prefs: &Prefs) -> Result<(), String> {
    let p = prefs_path(app)?;
    write_prefs_file(&p, prefs)
}

/// Stable identity for a shelf folder across the two windows. Canonicalise when the folder is
/// there; fall back to the literal string for unplugged drives and Android content URIs.
fn shelf_key(path: &str) -> String {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon.to_string_lossy().into_owned();
    }
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        path.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[tauri::command]
async fn save_prefs(
    app: AppHandle,
    state: State<'_, AppState>,
    prefs: Prefs,
) -> Result<(), String> {
    let _g = state
        .prefs_lock
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    // The shelf and the library switch belong to Rust now: the main window only edits config and
    // device, and a stale save from it must never undo a pickup made in the library window.
    let mut stored = load_prefs_file(&app)?.unwrap_or_else(|| prefs.clone());
    stored.config = prefs.config;
    stored.device_id = prefs.device_id;
    save_prefs_file(&app, &stored)
}

#[tauri::command]
async fn load_prefs(app: AppHandle, state: State<'_, AppState>) -> Result<Option<Prefs>, String> {
    let _g = state
        .prefs_lock
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    let p = prefs_path(&app)?;
    #[allow(unused_mut)]
    let mut prefs: Prefs = match read_prefs_file(&p) {
        Some(p) => p,
        None => return Ok(None),
    };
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
    Ok(Some(prefs))
}

/// Replace the shelf wholesale. Called by the main window for its picker/drop/remove actions;
/// the write and dedupe happen here so two windows cannot race on audioflow.json.
#[tauri::command]
async fn set_shelf(
    app: AppHandle,
    state: State<'_, AppState>,
    shelf: Vec<String>,
    origin: Option<String>,
) -> Result<Vec<String>, String> {
    let _g = state
        .prefs_lock
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    let mut prefs = load_prefs_file(&app)?.unwrap_or_else(default_prefs);
    let mut next: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in shelf {
        let p = raw.trim().to_string();
        if p.is_empty() {
            continue;
        }
        if seen.insert(shelf_key(&p)) {
            next.push(p);
        }
    }
    if next.len() > SHELF_LIMIT {
        return Err(format!(
            "shelf is full ({SHELF_LIMIT} albums) — take one off first"
        ));
    }
    prefs.shelf = next.clone();
    save_prefs_file(&app, &prefs)?;
    let _ = app.emit(
        "audioflow://shelf",
        serde_json::json!({
            "shelf": next,
            "origin": origin.unwrap_or_else(|| "main".to_string()),
        }),
    );
    Ok(next)
}

#[derive(Serialize)]
struct PickupResult {
    status: String,
    shelf: Vec<String>,
    limit: usize,
}

/// Pick one album up from the library window and put it on the existing shelf. This never loads
/// a reel or starts playback: playback stays the deck's linear one-reel rule.
#[tauri::command]
async fn pickup_album(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<PickupResult, String> {
    if !std::path::Path::new(&path).is_dir() {
        return Err("album folder not found".to_string());
    }
    let _g = state
        .prefs_lock
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    let mut prefs = load_prefs_file(&app)?.unwrap_or_else(default_prefs);
    let key = shelf_key(&path);
    if prefs.shelf.iter().any(|p| shelf_key(p) == key) {
        return Ok(PickupResult {
            status: "duplicate".to_string(),
            shelf: prefs.shelf,
            limit: SHELF_LIMIT,
        });
    }
    if prefs.shelf.len() >= SHELF_LIMIT {
        return Ok(PickupResult {
            status: "full".to_string(),
            shelf: prefs.shelf,
            limit: SHELF_LIMIT,
        });
    }
    prefs.shelf.push(path);
    save_prefs_file(&app, &prefs)?;
    let _ = app.emit(
        "audioflow://shelf",
        serde_json::json!({
            "shelf": prefs.shelf,
            "origin": "library",
        }),
    );
    Ok(PickupResult {
        status: "added".to_string(),
        shelf: prefs.shelf,
        limit: SHELF_LIMIT,
    })
}

// --------------------------------------------------------------------- library (desktop only)

#[cfg(desktop)]
fn library_db_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|d| d.join("library.db"))
        .map_err(|e| e.to_string())
}

#[cfg(desktop)]
fn start_library(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let mut g = state
        .library
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    if g.is_some() {
        return Ok(());
    }
    let db = library_db_path(app)?;
    let handle = library_index::LibraryHandle::start(app.clone(), db)?;
    *g = Some(handle);
    Ok(())
}

#[cfg(desktop)]
fn show_library_window(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("library") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        let _ = app.emit("audioflow://library-shown", serde_json::json!({}));
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(
        app,
        "library",
        tauri::WebviewUrl::App("library.html".into()),
    )
    .title("AudioFlow Library")
    .theme(Some(tauri::Theme::Dark))
    .decorations(false)
    .inner_size(1120.0, 760.0)
    .min_inner_size(780.0, 520.0)
    .resizable(true)
    .center()
    .build()
    .map_err(|e| format!("could not open library window: {e}"))?;
    let _ = app.emit("audioflow://library-shown", serde_json::json!({}));
    Ok(())
}

/// Turn the library catalogue on or off. Off keeps the database and roots on disk; turning it
/// off only stops the scanner/watcher and hides the window.
#[cfg(desktop)]
#[tauri::command]
async fn library_set_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    {
        let _g = state
            .prefs_lock
            .lock()
            .map_err(|_| "app state lock poisoned".to_string())?;
        let mut prefs = load_prefs_file(&app)?.unwrap_or_else(default_prefs);
        prefs.library_enabled = enabled;
        save_prefs_file(&app, &prefs)?;
    }
    if enabled {
        start_library(&app, &state)?;
    } else {
        let handle = state
            .library
            .lock()
            .map_err(|_| "app state lock poisoned".to_string())?
            .take();
        if let Some(h) = handle {
            tauri::async_runtime::spawn_blocking(move || h.stop_and_join())
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(w) = app.get_webview_window("library") {
            let _ = w.hide();
        }
    }
    Ok(())
}

/// The LIBRARY button in the Shelf: first activation turns the feature on, starts the index and
/// opens the separate window; later clicks just bring the window forward.
#[cfg(desktop)]
#[tauri::command]
async fn library_open(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    {
        let _g = state
            .prefs_lock
            .lock()
            .map_err(|_| "app state lock poisoned".to_string())?;
        let mut prefs = load_prefs_file(&app)?.unwrap_or_else(default_prefs);
        if !prefs.library_enabled {
            prefs.library_enabled = true;
            save_prefs_file(&app, &prefs)?;
        }
    }
    let was_running = state.library.lock().map(|g| g.is_some()).unwrap_or(false);
    let was_visible = app
        .get_webview_window("library")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    start_library(&app, &state)?;
    show_library_window(&app)?;
    // Opening the catalogue after it was closed/hidden reconciles against disk once, so changes
    // made while the window was closed show up even if a filesystem watch event was missed.
    if was_running && !was_visible {
        if let Ok(g) = state.library.lock() {
            if let Some(h) = g.as_ref() {
                h.rescan();
            }
        }
    }
    Ok(())
}

#[cfg(desktop)]
#[tauri::command]
async fn library_list(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<library_index::LibraryList, String> {
    let shelf_keys: HashSet<String> = {
        let _g = state
            .prefs_lock
            .lock()
            .map_err(|_| "app state lock poisoned".to_string())?;
        load_prefs_file(&app)?
            .map(|p| p.shelf.into_iter().map(|s| shelf_key(&s)).collect())
            .unwrap_or_default()
    };
    let db = library_db_path(&app)?;
    tauri::async_runtime::spawn_blocking(move || library_index::list(&db, &shelf_keys))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(desktop)]
#[tauri::command]
async fn library_status(state: State<'_, AppState>) -> Result<library_index::ScanStatus, String> {
    let g = state
        .library
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    Ok(g.as_ref().map(|h| h.status()).unwrap_or_default())
}

#[cfg(desktop)]
#[tauri::command]
async fn library_add_root(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    let p = std::path::Path::new(path.trim());
    if !p.is_dir() {
        return Err("library folder not found".to_string());
    }
    let canon = library_index::normalize_root_path(p);
    start_library(&app, &state)?;
    let g = state
        .library
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    if let Some(h) = g.as_ref() {
        h.add_root(canon);
    }
    Ok(())
}

#[cfg(desktop)]
#[tauri::command]
async fn library_remove_root(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    let g = state
        .library
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    if let Some(h) = g.as_ref() {
        h.remove_root(id);
    }
    Ok(())
}

#[cfg(desktop)]
#[tauri::command]
async fn library_rescan(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    start_library(&app, &state)?;
    let g = state
        .library
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    if let Some(h) = g.as_ref() {
        h.rescan();
    }
    Ok(())
}

#[cfg(desktop)]
#[tauri::command]
async fn library_pick_folders(app: AppHandle) -> Result<Vec<String>, String> {
    use tauri_plugin_dialog::{DialogExt, FilePath};
    let (tx, rx) = tokio::sync::oneshot::channel::<Vec<String>>();
    app.dialog()
        .file()
        .set_title("Choose library folders")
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
    tauri::async_runtime::spawn_blocking(saf::pick_tree)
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

/// What is actually loaded and playing right now, in the shape MPRIS already answers with.
/// The mini player polls this so its selection and now-playing label stay honest even when
/// playback was started from the deck, the media keys, or MPRIS itself — the engine is the
/// only witness of what it holds, and DeckState deliberately carries no album identity.
#[cfg(desktop)]
#[tauri::command]
async fn now_playing(state: State<'_, AppState>) -> Result<NowPlaying, String> {
    let p = proxy_of(&state)?;
    let r = tauri::async_runtime::spawn_blocking(move || p.call(Req::NowPlaying))
        .await
        .map_err(|e| e.to_string())?;
    match r {
        Resp::NowPlaying(n) => Ok(n),
        _ => Err("unexpected engine reply".into()),
    }
}

/// The most recent scan result, so a window opened after the fact (the mini player) can show
/// the shelf without forcing a second full read of every folder. Empty until the first scan
/// completes; callers fall back to scan_shelf in that case.
#[cfg(desktop)]
#[tauri::command]
async fn current_reels() -> Vec<audioflow_engine::library::Reel> {
    engine_thread::cached_reels()
}

/// The mini player: a second window that shows only the shelf and the transport. Like the
/// library it is created on demand and hiding it never stops the session — the deck owns that.
#[cfg(desktop)]
fn show_mini_window(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("mini") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(app, "mini", tauri::WebviewUrl::App("mini.html".into()))
        .title("AudioFlow Mini")
        .theme(Some(tauri::Theme::Dark))
        .decorations(false)
        .inner_size(400.0, 620.0)
        .min_inner_size(340.0, 460.0)
        .resizable(true)
        .center()
        .build()
        .map_err(|e| format!("could not open mini window: {e}"))?;
    Ok(())
}

/// The MINI button in the Shelf: opens the mini player window, or brings it forward. The mini
/// player replaces the deck while it is up — one window at a time — so the deck is hidden here
/// and comes back when the mini player is closed.
#[cfg(desktop)]
#[tauri::command]
async fn mini_open(app: AppHandle) -> Result<(), String> {
    show_mini_window(&app)?;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
    Ok(())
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
    // The app menu belongs in the macOS global menu bar. On Linux and Windows a native menu
    // is rendered as a light system-themed strip glued above the webview (a GtkMenuBar on
    // GTK) that clashes with the deck's dark chassis, so those platforms ship without one:
    // the deck's own titlebar carries the window controls, and closing the deck quits.
    #[cfg(target_os = "macos")]
    {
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
    #[cfg(not(target_os = "macos"))]
    {
        tauri::Builder::default()
    }
}

#[cfg(mobile)]
fn app_builder() -> tauri::Builder<tauri::Wry> {
    // Native menus and window controls have no mobile equivalent; the deck is all webview.
    tauri::Builder::default()
}

#[cfg(desktop)]
macro_rules! handler {
    () => {
        tauri::generate_handler![
            app_info,
            list_devices,
            set_device,
            pick_album_folders,
            save_prefs,
            load_prefs,
            set_shelf,
            pickup_album,
            library_set_enabled,
            library_open,
            library_list,
            library_status,
            library_add_root,
            library_remove_root,
            library_rescan,
            library_pick_folders,
            default_library,
            mini_open,
            now_playing,
            current_reels,
            scan_shelf,
            album_folders,
            load_reel,
            cover_art,
            transport,
            seek_track,
            set_config,
            set_volume,
            snapshot
        ]
    };
}

#[cfg(mobile)]
macro_rules! handler {
    () => {
        tauri::generate_handler![
            app_info,
            list_devices,
            set_device,
            pick_album_folders,
            save_prefs,
            load_prefs,
            set_shelf,
            pickup_album,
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
        ]
    };
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    webview_env_workarounds();
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,audioflow=info,audioflow_engine=info"),
    )
    .init();

    let builder = app_builder();
    #[cfg(desktop)]
    let builder = builder.on_window_event(|window, event| {
        let tauri::WindowEvent::CloseRequested { api, .. } = event else {
            return;
        };
        match window.label() {
            "library" | "mini" => {
                // Closing the library or the mini player only hides it. The catalogue stays
                // warm, playback keeps rolling, and the deck is the window that owns the
                // session.
                api.prevent_close();
                let _ = window.hide();
                if window.label() == "mini" {
                    // The deck was hidden while the mini player was up; bring it back.
                    if let Some(main) = window.app_handle().get_webview_window("main") {
                        let _ = main.show();
                        let _ = main.set_focus();
                    }
                }
            }
            "main" => {
                // Hidden library and mini windows must not keep the process alive after the
                // deck closes.
                for label in ["library", "mini"] {
                    if let Some(w) = window.app_handle().get_webview_window(label) {
                        let _ = w.destroy();
                    }
                }
            }
            _ => {}
        }
    });
    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            engine: Mutex::new(None),
            proxy: Mutex::new(None),
            prefs_lock: Mutex::new(()),
            #[cfg(desktop)]
            library: Mutex::new(None),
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
            // The library is off by default. Once the listener activates it, start the scanner
            // on launch too, so files added while the window was closed are picked up.
            #[cfg(desktop)]
            if load_prefs_file(app.handle())
                .ok()
                .flatten()
                .is_some_and(|p| p.library_enabled)
            {
                if let Err(e) = start_library(app.handle(), &app.state::<AppState>()) {
                    log::warn!("library scanner did not start: {e}");
                }
            }
            log::info!(
                "AudioFlow {} — engine thread up",
                app.package_info().version
            );
            Ok(())
        })
        .invoke_handler(handler!())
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
                    #[cfg(desktop)]
                    if let Ok(mut g) = st.library.lock() {
                        if let Some(h) = g.take() {
                            h.signal_stop();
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
