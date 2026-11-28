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

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine_thread;

use engine_thread::{EngineHandle, EngineProxy, Req, Resp};
use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};

use audioflow_engine::device::DeviceInfo;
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
async fn list_devices(state: State<'_, AppState>) -> Result<Vec<DeviceInfo>, String> {
    let p = proxy_of(&state)?;
    let r = tauri::async_runtime::spawn_blocking(move || p.call(Req::ListDevices))
        .await
        .map_err(|e| e.to_string())?;
    match r {
        Resp::Devices(d) => Ok(d),
        Resp::Err(e) => Err(e),
        _ => Err("unexpected engine reply".into()),
    }
}

#[tauri::command]
async fn set_device(state: State<'_, AppState>, id: String) -> Result<(), String> {
    oneway(proxy_of(&state)?, Req::SetDevice(id)).await
}

/// The folder to scan on launch, if the environment says so.
///
/// `AUDIOFLOW_LIBRARY=<path> audioflow` opens straight into a library, which matters because the
/// point of this app is to reach a real archive fast; the folder picker is still there for anyone
/// who would rather click.
#[tauri::command]
async fn default_library() -> Option<String> {
    std::env::var("AUDIOFLOW_LIBRARY")
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty() && std::path::Path::new(p).is_dir())
}

/// Start a library scan. Not awaited: results arrive as `audioflow://reels`, progress and errors as
/// `audioflow://scan`. Blocking a command on a 20 000-file walk would look like a hung app.
#[tauri::command]
async fn scan_library(
    app: AppHandle,
    state: State<'_, AppState>,
    root: String,
    max_albums: Option<usize>,
) -> Result<(), String> {
    let g = state
        .engine
        .lock()
        .map_err(|_| "app state lock poisoned".to_string())?;
    let h = g.as_ref().ok_or("engine thread not started")?;
    h.scan(app, root, max_albums.unwrap_or(800));
    Ok(())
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

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,audioflow=info,audioflow_engine=info"),
    )
    .init();

    tauri::Builder::default()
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
            default_library,
            scan_library,
            load_reel,
            transport,
            seek_track,
            set_config,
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
