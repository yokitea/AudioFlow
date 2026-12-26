//! SQLite-backed library index for the desktop library window.
//!
//! The deck shelf stays a small list of folders read on demand by the engine. This module is the
//! other half of the compromise: a catalogue of the whole archive, indexed once and kept in sync
//! with file-system changes. It never decodes audio; metadata comes from lofty headers and DSD
//! headers, and the actual reels are still built by `audioflow_engine::library::album` when an
//! album is picked up onto the shelf.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::prelude::ItemKey;
use lofty::probe::Probe;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use audioflow_engine::library::ACCEPTED;
use audioflow_engine::model::{BitDepth, Codec, TrackInfo};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS roots (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    path         TEXT NOT NULL UNIQUE,
    added_at     INTEGER NOT NULL,
    last_scan_at INTEGER,
    status       TEXT NOT NULL DEFAULT 'ok'
);

CREATE TABLE IF NOT EXISTS albums (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    root_id      INTEGER NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
    path         TEXT NOT NULL,
    album_artist TEXT NOT NULL,
    album_title  TEXT NOT NULL,
    year         INTEGER,
    format_key   TEXT NOT NULL,
    format_label TEXT NOT NULL,
    track_count  INTEGER NOT NULL,
    duration_ms  INTEGER NOT NULL,
    fingerprint  INTEGER NOT NULL,
    indexed_at   INTEGER NOT NULL,
    UNIQUE(root_id, path)
);

CREATE INDEX IF NOT EXISTS idx_albums_artist
    ON albums(album_artist COLLATE NOCASE, format_label COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_albums_path ON albums(path);

CREATE TABLE IF NOT EXISTS tracks (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    album_id      INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    file_name     TEXT NOT NULL,
    track_no      INTEGER,
    disc_no       INTEGER,
    title         TEXT NOT NULL,
    artist        TEXT NOT NULL,
    sample_rate   INTEGER,
    bit_depth     INTEGER,
    codec         TEXT NOT NULL,
    bitrate_kbps  INTEGER,
    duration_ms   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tracks_album ON tracks(album_id);
";

#[derive(Serialize, Clone, Debug)]
pub struct RootInfo {
    pub id: i64,
    pub path: String,
    pub status: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct AlbumInfo {
    pub path: String,
    pub album_artist: String,
    pub album_title: String,
    pub year: Option<u32>,
    pub format_key: String,
    pub format_label: String,
    pub track_count: u32,
    pub duration_ms: u64,
    pub on_shelf: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct LibraryList {
    pub roots: Vec<RootInfo>,
    pub albums: Vec<AlbumInfo>,
    pub shelf_len: usize,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct ScanStatus {
    pub scanning: bool,
    pub done: usize,
    /// Albums actually re-probed in the current pass (new or fingerprint changed). Stays zero
    /// while a pass only verifies unchanged folders, so the UI can say "checking" vs "indexing".
    pub changed: usize,
    pub current: String,
    pub roots: usize,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
struct RootRow {
    id: i64,
    path: String,
}

enum WorkerMsg {
    AddRoot(PathBuf),
    RemoveRoot(i64),
    Rescan,
    PathsChanged(Vec<PathBuf>),
    Stop,
}

/// Handle to the background scanner/watcher thread.
pub struct LibraryHandle {
    tx: Sender<WorkerMsg>,
    status: Arc<Mutex<ScanStatus>>,
    cancel: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl LibraryHandle {
    pub fn start(app: AppHandle, db_path: PathBuf) -> Result<LibraryHandle, String> {
        open_db(&db_path)?;
        let (tx, rx) = mpsc::channel();
        let event_tx = tx.clone();
        let status = Arc::new(Mutex::new(ScanStatus::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let status_thread = status.clone();
        let cancel_thread = cancel.clone();
        let app_thread = app.clone();
        let join = std::thread::Builder::new()
            .name("af-library".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                worker_main(
                    app_thread,
                    db_path,
                    rx,
                    event_tx,
                    status_thread,
                    cancel_thread,
                )
            })
            .map_err(|e| format!("could not start library scanner: {e}"))?;
        Ok(LibraryHandle {
            tx,
            status,
            cancel,
            join: Mutex::new(Some(join)),
        })
    }

    fn send(&self, msg: WorkerMsg) {
        let _ = self.tx.send(msg);
    }

    pub fn add_root(&self, path: PathBuf) {
        self.send(WorkerMsg::AddRoot(path));
    }

    pub fn remove_root(&self, id: i64) {
        self.send(WorkerMsg::RemoveRoot(id));
    }

    pub fn rescan(&self) {
        self.send(WorkerMsg::Rescan);
    }

    pub fn status(&self) -> ScanStatus {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Ask the worker to stop without waiting. Used on app exit, where waiting on a long scan
    /// would delay quitting.
    pub fn signal_stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.tx.send(WorkerMsg::Stop);
    }

    pub fn stop_and_join(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.tx.send(WorkerMsg::Stop);
        if let Ok(mut g) = self.join.lock() {
            if let Some(j) = g.take() {
                let _ = j.join();
            }
        }
    }
}

pub fn open_db(path: &Path) -> Result<Connection, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| e.to_string())?;
    // journal_mode is a database property; only touch it when it really is not WAL yet, so the
    // window's list queries never take a write lock just to open the database.
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !mode.eq_ignore_ascii_case("wal") {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| e.to_string())?;
    }
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|e| e.to_string())?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if version < 1 {
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        conn.pragma_update(None, "user_version", 1)
            .map_err(|e| e.to_string())?;
    }
    Ok(conn)
}

/// Canonical path for a library root. On Windows, strip the `\\?\` extended-length prefix that
/// `canonicalize` adds, so paths shown in the UI and handed to the engine stay ordinary paths.
pub fn normalize_root_path(path: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    canon
}

/// Stable identity for a folder across the window boundary. Existing paths are canonicalised;
/// missing paths (unplugged drives, Android content URIs) fall back to their literal string.
pub fn normalize_path_key(path: &str) -> String {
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

pub fn list(db_path: &Path, shelf_keys: &HashSet<String>) -> Result<LibraryList, String> {
    if !db_path.exists() {
        return Ok(LibraryList::default());
    }
    let conn = open_db(db_path)?;
    let roots = {
        let mut stmt = conn
            .prepare("SELECT id, path, status FROM roots ORDER BY path COLLATE NOCASE")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(RootInfo {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    status: row.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let albums = {
        let mut stmt = conn
            .prepare(
                "SELECT path, album_artist, album_title, year, format_key, format_label, \
                        track_count, duration_ms \
                 FROM albums \
                 ORDER BY album_artist COLLATE NOCASE, format_label COLLATE NOCASE, \
                          album_title COLLATE NOCASE",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let path: String = row.get(0)?;
                let on_shelf = shelf_keys.contains(&normalize_path_key(&path));
                Ok(AlbumInfo {
                    path,
                    album_artist: row.get(1)?,
                    album_title: row.get(2)?,
                    year: row.get::<_, Option<i64>>(3)?.map(|v| v.max(0) as u32),
                    format_key: row.get(4)?,
                    format_label: row.get(5)?,
                    track_count: row.get::<_, i64>(6)?.max(0) as u32,
                    duration_ms: row.get::<_, i64>(7)?.max(0) as u64,
                    on_shelf,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    Ok(LibraryList {
        roots,
        albums,
        shelf_len: shelf_keys.len(),
    })
}

fn add_root_db(conn: &Connection, path: &str) -> Result<(), String> {
    let now = now_millis() as i64;
    conn.execute(
        "INSERT OR IGNORE INTO roots(path, added_at, status) VALUES(?1, ?2, 'ok')",
        params![path, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn root_path(conn: &Connection, id: i64) -> Result<Option<String>, String> {
    conn.query_row("SELECT path FROM roots WHERE id = ?1", params![id], |row| {
        row.get(0)
    })
    .optional()
    .map_err(|e| e.to_string())
}

fn load_roots(conn: &Connection) -> Result<Vec<RootRow>, String> {
    let mut stmt = conn
        .prepare("SELECT id, path FROM roots ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(RootRow {
                id: row.get(0)?,
                path: row.get(1)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

fn set_scanning(app: &AppHandle, status: &Arc<Mutex<ScanStatus>>, roots: usize, current: &str) {
    let snap = {
        let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
        s.scanning = true;
        s.done = 0;
        s.changed = 0;
        s.roots = roots;
        s.current = current.to_string();
        s.error = None;
        s.clone()
    };
    let _ = app.emit("audioflow://library-status", snap);
}

fn set_idle(app: &AppHandle, status: &Arc<Mutex<ScanStatus>>) {
    let snap = {
        let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
        s.scanning = false;
        s.current.clear();
        s.clone()
    };
    let _ = app.emit("audioflow://library-status", snap);
}

fn set_error(app: &AppHandle, status: &Arc<Mutex<ScanStatus>>, message: String) {
    let snap = {
        let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
        s.scanning = false;
        s.current.clear();
        s.error = Some(message);
        s.clone()
    };
    let _ = app.emit("audioflow://library-status", snap);
}

fn mark_changed(app: &AppHandle) {
    let _ = app.emit("audioflow://library-changed", serde_json::json!({}));
}

fn bump_progress(app: &AppHandle, status: &Arc<Mutex<ScanStatus>>, last_emit: &mut Instant) {
    let should_emit = last_emit.elapsed() >= Duration::from_millis(250);
    let snap = {
        let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
        s.done += 1;
        if !should_emit {
            None
        } else {
            Some(s.clone())
        }
    };
    if should_emit {
        *last_emit = Instant::now();
        if let Some(s) = snap {
            let _ = app.emit("audioflow://library-status", s);
        }
    }
}

fn make_watcher(tx: Sender<WorkerMsg>) -> Option<RecommendedWatcher> {
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            if !ev.paths.is_empty() {
                let _ = tx.send(WorkerMsg::PathsChanged(ev.paths));
            }
        }
    });
    match watcher {
        Ok(w) => Some(w),
        Err(e) => {
            log::warn!("library watcher unavailable: {e}");
            None
        }
    }
}

fn ensure_watch(
    watcher: &mut Option<RecommendedWatcher>,
    watched: &mut HashSet<String>,
    path: &str,
) -> bool {
    if watched.contains(path) {
        return true;
    }
    let Some(w) = watcher.as_mut() else {
        return false;
    };
    match w.watch(Path::new(path), RecursiveMode::Recursive) {
        Ok(()) => {
            watched.insert(path.to_string());
            true
        }
        Err(e) => {
            log::debug!("library watcher could not watch {path}: {e}");
            false
        }
    }
}

fn worker_main(
    app: AppHandle,
    db_path: PathBuf,
    rx: Receiver<WorkerMsg>,
    event_tx: Sender<WorkerMsg>,
    status: Arc<Mutex<ScanStatus>>,
    cancel: Arc<AtomicBool>,
) {
    let mut conn = match open_db(&db_path) {
        Ok(c) => c,
        Err(e) => {
            set_error(&app, &status, format!("library database: {e}"));
            return;
        }
    };
    let mut watcher = make_watcher(event_tx);
    let mut watched: HashSet<String> = HashSet::new();
    let mut roots = load_roots(&conn).unwrap_or_default();
    for root in &roots {
        if Path::new(&root.path).is_dir() {
            ensure_watch(&mut watcher, &mut watched, &root.path);
        }
    }
    reconcile_all(
        &app,
        &mut conn,
        &roots,
        &status,
        &cancel,
        &mut watcher,
        &mut watched,
    );

    let mut pending: HashSet<PathBuf> = HashSet::new();
    let mut deadline: Option<Instant> = None;

    loop {
        let msg = if let Some(d) = deadline {
            let now = Instant::now();
            if now >= d {
                process_pending(
                    &app,
                    &mut conn,
                    &pending,
                    &status,
                    &cancel,
                    &mut watcher,
                    &mut watched,
                );
                pending.clear();
                deadline = None;
                continue;
            }
            match rx.recv_timeout(d.saturating_duration_since(now)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    process_pending(
                        &app,
                        &mut conn,
                        &pending,
                        &status,
                        &cancel,
                        &mut watcher,
                        &mut watched,
                    );
                    pending.clear();
                    deadline = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            // Poll sparingly while idle: a drive that was unplugged when the app started gets
            // picked up when it is mounted again, without waiting for a manual rescan.
            match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    poll_roots(
                        &app,
                        &mut conn,
                        &roots,
                        &status,
                        &cancel,
                        &mut watcher,
                        &mut watched,
                    );
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };

        match msg {
            WorkerMsg::Stop => break,
            WorkerMsg::AddRoot(path) => {
                let p = normalize_root_path(&path);
                if let Err(e) = add_root_db(&conn, &p.to_string_lossy()) {
                    set_error(&app, &status, e);
                    continue;
                }
                mark_changed(&app);
                roots = load_roots(&conn).unwrap_or_default();
                if let Some(root) = roots.iter().find(|r| {
                    normalize_path_key(&r.path) == normalize_path_key(&p.to_string_lossy())
                }) {
                    if Path::new(&root.path).is_dir() {
                        ensure_watch(&mut watcher, &mut watched, &root.path);
                        set_scanning(&app, &status, roots.len(), &root.path);
                        let mut last_emit = Instant::now();
                        scan_tree(
                            &mut conn,
                            root.id,
                            Path::new(&root.path),
                            &app,
                            &status,
                            &cancel,
                            &mut last_emit,
                        );
                        let _ = conn.execute(
                            "UPDATE roots SET last_scan_at=?1, status='ok' WHERE id=?2",
                            params![now_millis() as i64, root.id],
                        );
                        set_idle(&app, &status);
                    } else {
                        let _ = conn.execute(
                            "UPDATE roots SET status='unavailable' WHERE id=?1",
                            params![root.id],
                        );
                    }
                }
                mark_changed(&app);
            }
            WorkerMsg::RemoveRoot(id) => {
                if let Ok(Some(path)) = root_path(&conn, id) {
                    if watched.remove(&path) {
                        if let Some(w) = watcher.as_mut() {
                            let _ = w.unwatch(Path::new(&path));
                        }
                    }
                    let _ = conn.execute("DELETE FROM roots WHERE id=?1", params![id]);
                    roots = load_roots(&conn).unwrap_or_default();
                    mark_changed(&app);
                }
            }
            WorkerMsg::Rescan => {
                roots = load_roots(&conn).unwrap_or_default();
                reconcile_all(
                    &app,
                    &mut conn,
                    &roots,
                    &status,
                    &cancel,
                    &mut watcher,
                    &mut watched,
                );
            }
            WorkerMsg::PathsChanged(paths) => {
                for p in paths {
                    pending.insert(p);
                }
                if !pending.is_empty() {
                    deadline = Some(Instant::now() + Duration::from_millis(900));
                }
            }
        }
    }

    set_idle(&app, &status);
}

/// Check roots that are not mounted (or came back). The watcher cannot report an unplugged drive,
/// so this is the only path that notices it returning while the app stays open.
fn poll_roots(
    app: &AppHandle,
    conn: &mut Connection,
    roots: &[RootRow],
    status: &Arc<Mutex<ScanStatus>>,
    cancel: &Arc<AtomicBool>,
    watcher: &mut Option<RecommendedWatcher>,
    watched: &mut HashSet<String>,
) {
    if roots.is_empty() || cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut changed = false;
    let mut scanned = false;
    let mut last_emit = Instant::now();
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let available = Path::new(&root.path).is_dir();
        let stored: Option<String> = conn
            .query_row(
                "SELECT status FROM roots WHERE id=?1",
                params![root.id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let was_ok = stored.as_deref() != Some("unavailable");
        if !available {
            if was_ok {
                let _ = conn.execute(
                    "UPDATE roots SET status='unavailable' WHERE id=?1",
                    params![root.id],
                );
                changed = true;
            }
            continue;
        }
        if was_ok {
            continue;
        }
        let _ = conn.execute("UPDATE roots SET status='ok' WHERE id=?1", params![root.id]);
        changed = true;
        ensure_watch(watcher, watched, &root.path);
        let already = status.lock().map(|s| s.scanning).unwrap_or(false);
        if !already {
            set_scanning(app, status, roots.len(), &root.path);
        }
        scan_tree(
            conn,
            root.id,
            Path::new(&root.path),
            app,
            status,
            cancel,
            &mut last_emit,
        );
        scanned = true;
        let _ = conn.execute(
            "UPDATE roots SET last_scan_at=?1 WHERE id=?2",
            params![now_millis() as i64, root.id],
        );
    }
    if scanned {
        set_idle(app, status);
    }
    if changed {
        mark_changed(app);
    }
}

fn reconcile_all(
    app: &AppHandle,
    conn: &mut Connection,
    roots: &[RootRow],
    status: &Arc<Mutex<ScanStatus>>,
    cancel: &Arc<AtomicBool>,
    watcher: &mut Option<RecommendedWatcher>,
    watched: &mut HashSet<String>,
) {
    if roots.is_empty() {
        set_idle(app, status);
        mark_changed(app);
        return;
    }
    set_scanning(app, status, roots.len(), "checking library folders");
    let mut last_emit = Instant::now();
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            set_idle(app, status);
            return;
        }
        let path = Path::new(&root.path);
        if !path.is_dir() {
            let _ = conn.execute(
                "UPDATE roots SET status='unavailable' WHERE id=?1",
                params![root.id],
            );
            continue;
        }
        let _ = conn.execute("UPDATE roots SET status='ok' WHERE id=?1", params![root.id]);
        ensure_watch(watcher, watched, &root.path);
        {
            let mut s = status.lock().unwrap_or_else(|e| e.into_inner());
            s.current = root.path.clone();
        }
        scan_tree(conn, root.id, path, app, status, cancel, &mut last_emit);
        let _ = conn.execute(
            "UPDATE roots SET last_scan_at=?1 WHERE id=?2",
            params![now_millis() as i64, root.id],
        );
    }
    set_idle(app, status);
    mark_changed(app);
}

fn process_pending(
    app: &AppHandle,
    conn: &mut Connection,
    pending: &HashSet<PathBuf>,
    status: &Arc<Mutex<ScanStatus>>,
    cancel: &Arc<AtomicBool>,
    watcher: &mut Option<RecommendedWatcher>,
    watched: &mut HashSet<String>,
) {
    if pending.is_empty() || cancel.load(Ordering::Relaxed) {
        return;
    }
    let roots = match load_roots(conn) {
        Ok(r) => r,
        Err(e) => {
            set_error(app, status, e);
            return;
        }
    };
    if roots.is_empty() {
        return;
    }
    set_scanning(app, status, roots.len(), "updating library");
    let mut last_emit = Instant::now();
    let mut paths: Vec<PathBuf> = pending.iter().cloned().collect();
    paths.sort();

    for path in paths {
        if cancel.load(Ordering::Relaxed) {
            set_idle(app, status);
            return;
        }
        for root in &roots {
            let root_path = Path::new(&root.path);
            if !path.starts_with(root_path) {
                continue;
            }
            if !root_path.is_dir() {
                let _ = conn.execute(
                    "UPDATE roots SET status='unavailable' WHERE id=?1",
                    params![root.id],
                );
                continue;
            }
            let _ = conn.execute("UPDATE roots SET status='ok' WHERE id=?1", params![root.id]);
            ensure_watch(watcher, watched, &root.path);

            if path == root_path && !path.exists() {
                continue;
            }
            if path.is_dir() {
                scan_tree(conn, root.id, &path, app, status, cancel, &mut last_emit);
            } else if path.exists() {
                if let Some(parent) = path.parent() {
                    sync_parent_dir(conn, root.id, parent, app, status, cancel, &mut last_emit);
                }
            } else {
                // A path vanished. It can be a file (reindex its parent) or a whole folder
                // (drop its subtree); doing both covers rename events that notify reports as
                // two independent paths.
                let _ = delete_under(conn, root.id, &path);
                if let Some(parent) = path.parent() {
                    if parent.is_dir() {
                        sync_parent_dir(conn, root.id, parent, app, status, cancel, &mut last_emit);
                    }
                }
            }
        }
    }
    set_idle(app, status);
    mark_changed(app);
}

fn sync_parent_dir(
    conn: &Connection,
    root_id: i64,
    dir: &Path,
    app: &AppHandle,
    status: &Arc<Mutex<ScanStatus>>,
    cancel: &Arc<AtomicBool>,
    last_emit: &mut Instant,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let (direct, cues) = match direct_audio(dir) {
        Some(v) => v,
        None => return,
    };
    if direct.is_empty() && cues.is_empty() {
        let path = dir.to_string_lossy().into_owned();
        let _ = conn.execute(
            "DELETE FROM albums WHERE root_id=?1 AND path=?2",
            params![root_id, path],
        );
        return;
    }
    let mut seen = HashSet::new();
    index_album_dir(
        conn, root_id, dir, &direct, &cues, app, status, cancel, last_emit, &mut seen,
    );
}

fn scan_tree(
    conn: &mut Connection,
    root_id: i64,
    start: &Path,
    app: &AppHandle,
    status: &Arc<Mutex<ScanStatus>>,
    cancel: &Arc<AtomicBool>,
    last_emit: &mut Instant,
) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<PathBuf> = vec![start.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let (direct, cues, mut subs) = match entries_of(&dir) {
            Some(v) => v,
            None => continue,
        };
        let cue_album = !cues.is_empty() && album_from_cue(&dir, &direct).is_some();
        if !direct.is_empty() || cue_album {
            index_album_dir(
                conn, root_id, &dir, &direct, &cues, app, status, cancel, last_emit, &mut seen,
            );
        } else {
            subs.sort();
            stack.extend(subs);
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        delete_stale_under(conn, root_id, start, &seen);
    }
}

fn entries_of(dir: &Path) -> Option<(Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>)> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut direct = Vec::new();
    let mut cues = Vec::new();
    let mut subs = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            subs.push(p);
        } else if ft.is_file() {
            if ext_is(&p, "cue") {
                cues.push(p);
            } else if is_accepted(&p) {
                direct.push(p);
            }
        }
    }
    direct.sort();
    cues.sort();
    Some((direct, cues, subs))
}

fn direct_audio(dir: &Path) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut direct = Vec::new();
    let mut cues = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        if ext_is(&p, "cue") {
            cues.push(p);
        } else if is_accepted(&p) {
            direct.push(p);
        }
    }
    direct.sort();
    cues.sort();
    Some((direct, cues))
}

fn delete_stale_under(conn: &Connection, root_id: i64, base: &Path, seen: &HashSet<String>) {
    let mut stale = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT id, path FROM albums WHERE root_id=?1") {
        if let Ok(rows) = stmt.query_map(params![root_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        }) {
            for row in rows.flatten() {
                if !seen.contains(&row.1) && Path::new(&row.1).starts_with(base) {
                    stale.push(row.0);
                }
            }
        }
    }
    for id in stale {
        let _ = conn.execute("DELETE FROM albums WHERE id=?1", params![id]);
    }
}

fn delete_under(conn: &Connection, root_id: i64, base: &Path) -> Result<(), String> {
    let mut ids = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT id, path FROM albums WHERE root_id=?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![root_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            if Path::new(&row.1).starts_with(base) {
                ids.push(row.0);
            }
        }
    }
    for id in ids {
        conn.execute("DELETE FROM albums WHERE id=?1", params![id])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn index_album_dir(
    conn: &Connection,
    root_id: i64,
    dir: &Path,
    direct: &[PathBuf],
    cues: &[PathBuf],
    app: &AppHandle,
    status: &Arc<Mutex<ScanStatus>>,
    cancel: &Arc<AtomicBool>,
    last_emit: &mut Instant,
    seen: &mut HashSet<String>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let path = dir.to_string_lossy().into_owned();
    let fingerprint = folder_fingerprint(dir, direct, cues);
    let existing: Option<(i64, i64)> = conn
        .query_row(
            "SELECT fingerprint, track_count FROM albums WHERE root_id=?1 AND path=?2",
            params![root_id, &path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    if let Some((fp, count)) = existing {
        if fp == fingerprint && count > 0 {
            seen.insert(path);
            bump_progress(app, status, last_emit);
            return;
        }
    }

    let album = build_album_for_dir(dir, direct, cues);
    match album {
        Some(album) => match upsert_album(conn, root_id, &album, fingerprint) {
            Ok(()) => {
                seen.insert(path);
                if let Ok(mut st) = status.lock() {
                    st.changed += 1;
                }
            }
            Err(e) => {
                log::warn!("library: could not index {}: {e}", dir.display());
                let _ = conn.execute(
                    "DELETE FROM albums WHERE root_id=?1 AND path=?2",
                    params![root_id, path],
                );
            }
        },
        None => {
            let _ = conn.execute(
                "DELETE FROM albums WHERE root_id=?1 AND path=?2",
                params![root_id, path],
            );
        }
    }
    bump_progress(app, status, last_emit);
}

fn upsert_album(
    conn: &Connection,
    root_id: i64,
    album: &AlbumBuild,
    fingerprint: i64,
) -> Result<(), String> {
    // One album is one atomic write: the catalogue list is read from another window while a scan
    // is running, and must never see the album row without its tracks (or vice versa).
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM albums WHERE root_id=?1 AND path=?2",
        params![root_id, &album.path],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO albums \
         (root_id, path, album_artist, album_title, year, format_key, format_label, \
          track_count, duration_ms, fingerprint, indexed_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            root_id,
            &album.path,
            &album.album_artist,
            &album.album_title,
            album.year.map(i64::from),
            &album.format_key,
            &album.format_label,
            album.track_count as i64,
            album.duration_ms as i64,
            fingerprint,
            now_millis() as i64,
        ],
    )
    .map_err(|e| e.to_string())?;
    let album_id = tx.last_insert_rowid();
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO tracks \
                 (album_id, file_name, track_no, disc_no, title, artist, sample_rate, \
                  bit_depth, codec, bitrate_kbps, duration_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(|e| e.to_string())?;
        for t in &album.tracks {
            stmt.execute(params![
                album_id,
                &t.file_name,
                t.track_no.map(i64::from),
                t.disc_no.map(i64::from),
                &t.title,
                &t.artist,
                t.sample_rate as i64,
                t.bit_depth.map(i64::from),
                &t.codec,
                t.bitrate_kbps.map(i64::from),
                t.duration_ms as i64,
            ])
            .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())
}

fn build_album_for_dir(dir: &Path, direct: &[PathBuf], cues: &[PathBuf]) -> Option<AlbumBuild> {
    if !cues.is_empty() {
        if let Some(a) = album_from_cue(dir, direct) {
            return Some(a);
        }
    }
    let mut probes = Vec::new();
    for path in direct {
        if let Some(t) = probe_file(path) {
            probes.push(t);
        }
    }
    aggregate_album(dir, probes)
}

fn album_from_cue(dir: &Path, direct: &[PathBuf]) -> Option<AlbumBuild> {
    let reels = audioflow_engine::library::album(dir).ok()?;
    let reel = reels.into_iter().next()?;
    if reel.tracks.is_empty() {
        return None;
    }
    // If the folder holds only a cue sheet and the sheet failed to parse, `album()` falls back
    // to audio-bearing subfolders. Those are separate albums, not one album at this path.
    if direct.is_empty()
        && reel
            .tracks
            .iter()
            .all(|t| Path::new(&t.path).parent() != Some(dir))
    {
        return None;
    }
    let probes: Vec<ProbeTrack> = reel.tracks.iter().map(probe_from_track).collect();
    let mut album = aggregate_album(dir, probes)?;
    // Judul dari tag track (mis. ID3 di DSF) lebih andal dari nama folder yang mesin pakai
    // sebagai fallback saat cue sheet gagal diuraikan, jadi jangan timpa judul yang sudah ada.
    let title_from_tags = album.album_title != folder_title(dir);
    if !reel.artist.trim().is_empty() {
        album.album_artist = reel.artist.trim().to_string();
    }
    if !reel.album.trim().is_empty() && !title_from_tags {
        album.album_title = reel.album.trim().to_string();
    }
    if reel.year.is_some() {
        album.year = reel.year;
    }
    Some(album)
}

fn probe_from_track(t: &TrackInfo) -> ProbeTrack {
    let kind = match t.codec {
        Codec::Flac => Kind::Flac,
        Codec::Pcm => Kind::Pcm,
        Codec::Alac => Kind::Alac,
        Codec::Mp3 => Kind::Mp3,
        Codec::Aac => Kind::Aac,
        Codec::Vorbis => Kind::Vorbis,
        Codec::Opus => Kind::Opus,
        Codec::Dsd => Kind::Dsd,
        Codec::Other => Kind::Other,
    };
    let (format_key, format_label) = if t.is_dsd() {
        dsd_format(t.dsd_rate.unwrap_or(0))
    } else {
        format_for(kind, t.sample_rate, bit_depth_number(t.bit_depth), None)
    };
    // DSF/DSDIFF bukan dibaca lofty, tetapi ID3 di akhir file DSF boleh diambil untuk
    // artist/album/tahun tanpa mendekode audio.
    let dsf_tags = if t.is_dsd() {
        read_dsf_tags(Path::new(&t.path))
    } else {
        None
    };
    let file_name = Path::new(&t.path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| t.path.clone());
    ProbeTrack {
        file_name,
        title: dsf_tags
            .as_ref()
            .filter(|tg| !tg.title.is_empty())
            .map(|tg| tg.title.clone())
            .unwrap_or_else(|| t.display_title()),
        artist: dsf_tags
            .as_ref()
            .filter(|tg| !tg.artist.is_empty())
            .map(|tg| tg.artist.clone())
            .unwrap_or_else(|| t.artist.clone()),
        album: dsf_tags
            .as_ref()
            .filter(|tg| !tg.album.is_empty())
            .map(|tg| tg.album.clone())
            .unwrap_or_else(|| t.album.clone()),
        album_artist: dsf_tags
            .as_ref()
            .filter(|tg| !tg.album_artist.is_empty())
            .map(|tg| tg.album_artist.clone())
            .unwrap_or_else(|| t.album_artist.clone()),
        year: dsf_tags.as_ref().and_then(|tg| tg.year).or(t.year),
        track_no: t.track_no,
        disc_no: t.disc_no,
        sample_rate: t.sample_rate,
        bit_depth: bit_depth_number(t.bit_depth),
        codec: kind.label().to_string(),
        bitrate_kbps: None,
        duration_ms: (t.duration_secs.max(0.0) * 1000.0).round() as u64,
        format_key,
        format_label,
    }
}

fn probe_file(path: &Path) -> Option<ProbeTrack> {
    let ext = ext_lower(path);
    if is_dsd_ext(&ext) {
        let info = audioflow_engine::dsd::DsdStream::open(path).ok()?.info();
        let (format_key, format_label) = dsd_format(info.rate);
        // Lofty does not read DSF/DSDIFF, but DSF keeps an ID3v2 tag at the end of the file.
        // Reading it gives DSD albums the same artist/title/year as PCM without decoding audio.
        let tags = read_dsf_tags(path).unwrap_or_default();
        return Some(ProbeTrack {
            file_name: file_name(path),
            title: if tags.title.is_empty() {
                file_stem(path)
            } else {
                tags.title
            },
            artist: tags.artist,
            album: tags.album,
            album_artist: tags.album_artist,
            year: tags.year,
            track_no: tags.track_no,
            disc_no: tags.disc_no,
            sample_rate: info.rate,
            bit_depth: Some(1),
            codec: "DSD".into(),
            bitrate_kbps: None,
            duration_ms: (info.seconds().max(0.0) * 1000.0).round() as u64,
            format_key,
            format_label,
        });
    }
    let options = ParseOptions::new().read_cover_art(false);
    let tf = Probe::open(path)
        .ok()?
        .guess_file_type()
        .ok()?
        .options(options)
        .read()
        .ok()?;
    let props = tf.properties();
    let file_type = tf.file_type();
    let bits = props.bit_depth();
    let kind = codec_kind(file_type, &ext, bits.is_some());
    let rate = props.sample_rate().unwrap_or(0);
    let kbps = if kind.is_lossy() {
        props.audio_bitrate().or_else(|| props.overall_bitrate())
    } else {
        None
    };
    let (format_key, format_label) = format_for(kind, rate, bits, kbps);
    let tag = tf.primary_tag().or_else(|| tf.first_tag());
    let text = |key: ItemKey| -> String {
        tag.and_then(|t| t.get_string(key))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let artist = text(ItemKey::TrackArtist);
    let album_artist = text(ItemKey::AlbumArtist);
    let title = text(ItemKey::TrackTitle);
    let album = text(ItemKey::AlbumTitle);
    let year = tag.and_then(tag_year);
    let track_no = tag.and_then(|t| parse_num(t.get_string(ItemKey::TrackNumber)));
    let disc_no = tag.and_then(|t| parse_num(t.get_string(ItemKey::DiscNumber)));
    Some(ProbeTrack {
        file_name: file_name(path),
        title: if title.is_empty() {
            file_stem(path)
        } else {
            title
        },
        artist,
        album,
        album_artist,
        year,
        track_no,
        disc_no,
        sample_rate: rate,
        bit_depth: bits,
        codec: kind.label().to_string(),
        bitrate_kbps: kbps,
        duration_ms: props.duration().as_millis() as u64,
        format_key,
        format_label,
    })
}

#[derive(Default)]
struct DsfTags {
    title: String,
    artist: String,
    album_artist: String,
    album: String,
    year: Option<u32>,
    track_no: Option<u32>,
    disc_no: Option<u32>,
}

/// Read the ID3v2 tag a DSF file keeps after its audio payload. Only the handful of text frames
/// the catalogue needs are decoded; no cover art is loaded.
fn read_dsf_tags(path: &Path) -> Option<DsfTags> {
    // ID3v2 tag dalam file DSF disisipkan di akhir file (setelah chunk audio), bukan di
    // metadata_offset (yang menunjuk ke fmt chunk). Baca bagian akhir file dan cari tanda
    // "ID3" dari belakang.
    let mut file = std::fs::File::open(path).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    if &magic != b"DSD " {
        return None;
    }
    let len = file.seek(SeekFrom::End(0)).ok()? as usize;
    let read_len = len.min(2 * 1024 * 1024);
    let start = len.saturating_sub(read_len);
    file.seek(SeekFrom::Start(start as u64)).ok()?;
    let mut buf = vec![0u8; read_len];
    file.read_exact(&mut buf).ok()?;

    let mut tag_start: Option<usize> = None;
    let mut size: Option<usize> = None;
    let mut version: Option<u8> = None;
    let mut flags: Option<u8> = None;
    // Cari "ID3" dari belakang; ambil kandidat pertama yang ukurannya pas hingga akhir berkas.
    let mut idx = buf.len().saturating_sub(3);
    while idx > 0 {
        if &buf[idx..idx + 3] == b"ID3" && idx + 10 <= buf.len() {
            let hdr = &buf[idx..idx + 10];
            let v = hdr[3];
            if (2..=4).contains(&v) {
                let sz = if v == 4 {
                    synchsafe(&hdr[6..10])
                } else {
                    u32::from_be_bytes(hdr[6..10].try_into().unwrap_or([0; 4])) as usize
                };
                let abs_start = start + idx;
                if sz > 0
                    && sz <= 32 * 1024 * 1024
                    && abs_start.checked_add(10).and_then(|e| e.checked_add(sz)) == Some(len)
                {
                    tag_start = Some(abs_start);
                    size = Some(sz);
                    version = Some(v);
                    flags = Some(hdr[5]);
                    break;
                }
            }
        }
        idx -= 1;
    }
    let tag_start = tag_start?;
    let size = size?;
    let version = version?;
    let flags = flags?;
    let rel = tag_start - start;
    if rel + 10 + size > buf.len() {
        return None;
    }
    let data = &buf[rel + 10..rel + 10 + size];
    Some(parse_id3v2_text(data, version, flags))
}

fn parse_id3v2_text(data: &[u8], version: u8, flags: u8) -> DsfTags {
    let mut tags = DsfTags::default();
    let mut pos = 0usize;
    if flags & 0x40 != 0 && data.len() >= 4 {
        // Extended header: v2.4 size includes itself, v2.3 does not.
        pos = if version == 4 {
            synchsafe(&data[0..4]).max(4)
        } else {
            4 + u32::from_be_bytes(data[0..4].try_into().unwrap_or([0; 4])) as usize
        };
    }
    while pos < data.len() {
        let (id, frame_size, header_len) = if version == 2 {
            if pos + 6 > data.len() || data[pos] == 0 {
                break;
            }
            let id = String::from_utf8_lossy(&data[pos..pos + 3]).into_owned();
            let sz = ((data[pos + 3] as usize) << 16)
                | ((data[pos + 4] as usize) << 8)
                | data[pos + 5] as usize;
            (id, sz, 6)
        } else {
            if pos + 10 > data.len() || data[pos] == 0 {
                break;
            }
            let id = String::from_utf8_lossy(&data[pos..pos + 4]).into_owned();
            let sz = if version == 4 {
                synchsafe(&data[pos + 4..pos + 8])
            } else {
                u32::from_be_bytes(data[pos + 4..pos + 8].try_into().unwrap_or([0; 4])) as usize
            };
            (id, sz, 10)
        };
        let start = pos + header_len;
        let Some(end) = start.checked_add(frame_size) else {
            break;
        };
        if end > data.len() {
            break;
        }
        let text = || decode_id3_text(&data[start..end]);
        match id.as_str() {
            "TIT2" | "TT2" => tags.title = text(),
            "TPE1" | "TP1" => tags.artist = text(),
            "TPE2" | "TP2" => tags.album_artist = text(),
            "TALB" | "TAL" => tags.album = text(),
            "TRCK" | "TRK" => tags.track_no = parse_num(Some(&text())),
            "TPOS" | "TPA" => tags.disc_no = parse_num(Some(&text())),
            "TYER" | "TYE" | "TDRC" => {
                let value = text();
                let digits: String = value.chars().take_while(|c| c.is_ascii_digit()).collect();
                if digits.len() >= 4 {
                    tags.year = digits[..4].parse().ok();
                }
            }
            _ => {}
        }
        pos = end;
    }
    tags
}

fn synchsafe(b: &[u8]) -> usize {
    if b.len() < 4 {
        return 0;
    }
    ((b[0] as usize & 0x7f) << 21)
        | ((b[1] as usize & 0x7f) << 14)
        | ((b[2] as usize & 0x7f) << 7)
        | (b[3] as usize & 0x7f)
}

fn decode_id3_text(frame: &[u8]) -> String {
    let Some((&enc, body)) = frame.split_first() else {
        return String::new();
    };
    let s = match enc {
        0 => body.iter().map(|&b| b as char).collect::<String>(),
        3 => String::from_utf8_lossy(body).into_owned(),
        1 => {
            let (le, rest) = if body.starts_with(&[0xff, 0xfe]) {
                (true, &body[2..])
            } else if body.starts_with(&[0xfe, 0xff]) {
                (false, &body[2..])
            } else {
                (true, body)
            };
            utf16(rest, le)
        }
        2 => utf16(body, false),
        _ => String::new(),
    };
    s.trim_matches(' ').trim().to_string()
}

fn utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            if little_endian {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

fn aggregate_album(dir: &Path, probes: Vec<ProbeTrack>) -> Option<AlbumBuild> {
    if probes.is_empty() {
        return None;
    }
    let album_title = probes
        .iter()
        .map(|p| p.album.trim())
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| folder_title(dir));
    let year = probes.iter().find_map(|p| p.year);

    let mut artists: Vec<String> = Vec::new();
    for p in &probes {
        let a = p.artist.trim();
        if !a.is_empty() && !artists.iter().any(|x| x == a) {
            artists.push(a.to_string());
        }
    }
    let explicit_album_artist = probes
        .iter()
        .map(|p| p.album_artist.trim())
        .find(|s| !s.is_empty())
        .map(str::to_string);
    let album_artist = explicit_album_artist.unwrap_or_else(|| match artists.len() {
        0 => "Unknown Artist".to_string(),
        1 => artists[0].clone(),
        _ => "Various Artists".to_string(),
    });

    let mut format_key = String::new();
    let mut format_label = String::new();
    for p in &probes {
        if format_key.is_empty() {
            format_key = p.format_key.clone();
            format_label = p.format_label.clone();
        } else if p.format_key != format_key {
            format_key = "mixed".into();
            format_label = "Mixed".into();
            break;
        }
    }

    let duration_ms: u64 = probes.iter().map(|p| p.duration_ms).sum();
    let track_count = probes.len() as u32;
    let tracks = probes
        .iter()
        .map(|p| TrackRecord {
            file_name: p.file_name.clone(),
            track_no: p.track_no,
            disc_no: p.disc_no,
            title: p.title.clone(),
            artist: p.artist.clone(),
            sample_rate: p.sample_rate,
            bit_depth: p.bit_depth,
            codec: p.codec.clone(),
            bitrate_kbps: p.bitrate_kbps,
            duration_ms: p.duration_ms,
        })
        .collect();

    Some(AlbumBuild {
        path: dir.to_string_lossy().into_owned(),
        album_artist,
        album_title,
        year,
        format_key,
        format_label,
        track_count,
        duration_ms,
        tracks,
    })
}

struct AlbumBuild {
    path: String,
    album_artist: String,
    album_title: String,
    year: Option<u32>,
    format_key: String,
    format_label: String,
    track_count: u32,
    duration_ms: u64,
    tracks: Vec<TrackRecord>,
}

struct TrackRecord {
    file_name: String,
    track_no: Option<u32>,
    disc_no: Option<u32>,
    title: String,
    artist: String,
    sample_rate: u32,
    bit_depth: Option<u8>,
    codec: String,
    bitrate_kbps: Option<u32>,
    duration_ms: u64,
}

struct ProbeTrack {
    file_name: String,
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    year: Option<u32>,
    track_no: Option<u32>,
    disc_no: Option<u32>,
    sample_rate: u32,
    bit_depth: Option<u8>,
    codec: String,
    bitrate_kbps: Option<u32>,
    duration_ms: u64,
    format_key: String,
    format_label: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Flac,
    Pcm,
    Alac,
    Mp3,
    Aac,
    Vorbis,
    Opus,
    Dsd,
    Other,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Flac => "FLAC",
            Kind::Pcm => "PCM",
            Kind::Alac => "ALAC",
            Kind::Mp3 => "MP3",
            Kind::Aac => "AAC",
            Kind::Vorbis => "VORBIS",
            Kind::Opus => "OPUS",
            Kind::Dsd => "DSD",
            Kind::Other => "AUDIO",
        }
    }

    fn is_lossy(self) -> bool {
        matches!(self, Kind::Mp3 | Kind::Aac | Kind::Vorbis | Kind::Opus)
    }
}

fn codec_kind(file_type: FileType, ext: &str, has_bit_depth: bool) -> Kind {
    match file_type {
        FileType::Flac => Kind::Flac,
        FileType::Wav | FileType::Aiff => Kind::Pcm,
        FileType::Mpeg => Kind::Mp3,
        FileType::Aac => Kind::Aac,
        FileType::Vorbis => Kind::Vorbis,
        FileType::Opus => Kind::Opus,
        FileType::Mp4 => {
            if ext == "alac" || has_bit_depth {
                Kind::Alac
            } else {
                Kind::Aac
            }
        }
        _ => match ext {
            "flac" => Kind::Flac,
            "wav" | "wave" | "aif" | "aiff" | "aifc" => Kind::Pcm,
            "alac" => Kind::Alac,
            "mp3" | "mp2" | "mp1" => Kind::Mp3,
            "aac" => Kind::Aac,
            "ogg" | "oga" => Kind::Vorbis,
            "opus" => Kind::Opus,
            "dsf" | "dff" | "dif" | "dsd" => Kind::Dsd,
            _ => Kind::Other,
        },
    }
}

fn format_for(
    kind: Kind,
    rate: u32,
    bits: Option<u8>,
    bitrate_kbps: Option<u32>,
) -> (String, String) {
    if kind == Kind::Dsd {
        return dsd_format(rate);
    }
    let rate_text = rate_label(rate);
    if kind.is_lossy() {
        let codec = kind.label();
        match bitrate_kbps.filter(|k| *k > 0) {
            Some(k) => (
                format!("lossy:{}:{}:{}", codec.to_ascii_lowercase(), rate, k),
                format!("{rate_text} · {codec} {k} kbps"),
            ),
            None => (
                format!("lossy:{}:{}:?", codec.to_ascii_lowercase(), rate),
                format!("{rate_text} · {codec} bitrate unknown"),
            ),
        }
    } else {
        let b = bits
            .filter(|b| *b > 0)
            .map(|b| b.to_string())
            .unwrap_or_else(|| "??".into());
        (
            format!("pcm:{}:{}", rate, b),
            format!("{rate_text} · {b}-bit"),
        )
    }
}

fn dsd_format(rate: u32) -> (String, String) {
    let label = audioflow_engine::dsd::dsd_family(rate);
    let key = label.to_ascii_lowercase().replace(' ', "_");
    (key, label)
}

fn rate_label(rate: u32) -> String {
    if rate == 0 {
        return "unknown rate".into();
    }
    let mut s = format!("{:.3}", rate as f64 / 1000.0);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    format!("{s} kHz")
}

fn bit_depth_number(b: BitDepth) -> Option<u8> {
    match b {
        BitDepth::S16 => Some(16),
        BitDepth::S20 => Some(20),
        BitDepth::S24 => Some(24),
        BitDepth::S32 => Some(32),
        BitDepth::F32 => Some(32),
        BitDepth::Dsd | BitDepth::Unknown => None,
    }
}

fn tag_year(tag: &lofty::tag::Tag) -> Option<u32> {
    let s = tag
        .get_string(ItemKey::Year)
        .or_else(|| tag.get_string(ItemKey::RecordingDate))?;
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 {
        digits[..4].parse().ok()
    } else {
        None
    }
}

fn parse_num(s: Option<&str>) -> Option<u32> {
    let s = s?.trim();
    s.split('/').next()?.trim().parse().ok()
}

fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn ext_is(path: &Path, want: &str) -> bool {
    ext_lower(path) == want
}

fn is_accepted(path: &Path) -> bool {
    let ext = ext_lower(path);
    ACCEPTED.iter().any(|a| *a == ext)
}

fn is_dsd_ext(ext: &str) -> bool {
    matches!(ext, "dsf" | "dff" | "dif" | "dsd")
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name(path))
}

fn folder_title(dir: &Path) -> String {
    dir.file_name()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned())
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn mtime_millis(path: &Path) -> i64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn folder_fingerprint(dir: &Path, direct: &[PathBuf], cues: &[PathBuf]) -> i64 {
    // Name + mtime + size of every file, not just the newest mtime: adding an old-mtime file,
    // deleting the newest one, or replacing a file with the same timestamp must all reindex.
    let mut h = DefaultHasher::new();
    mtime_millis(dir).hash(&mut h);
    for p in direct.iter().chain(cues.iter()) {
        p.file_name().hash(&mut h);
        mtime_millis(p).hash(&mut h);
        std::fs::metadata(p)
            .map(|m| m.len())
            .unwrap_or(0)
            .hash(&mut h);
    }
    (h.finish() & 0x7fff_ffff_ffff_ffff) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_groups_by_rate_and_depth() {
        let (key, label) = format_for(Kind::Flac, 44_100, Some(16), None);
        assert_eq!(key, "pcm:44100:16");
        assert_eq!(label, "44.1 kHz · 16-bit");
        let (key, label) = format_for(Kind::Pcm, 48_000, Some(24), None);
        assert_eq!(key, "pcm:48000:24");
        assert_eq!(label, "48 kHz · 24-bit");
    }

    #[test]
    fn lossy_groups_by_rate_and_bitrate() {
        let (key, label) = format_for(Kind::Mp3, 44_100, None, Some(320));
        assert_eq!(key, "lossy:mp3:44100:320");
        assert_eq!(label, "44.1 kHz · MP3 320 kbps");
    }

    #[test]
    fn mixed_album_is_detected() {
        let dir = std::env::temp_dir().join("audioflow-mixed-test");
        let probe = |rate, key: &str, label: &str| ProbeTrack {
            file_name: "a.flac".into(),
            title: "a".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: "Artist".into(),
            year: Some(2020),
            track_no: Some(1),
            disc_no: None,
            sample_rate: rate,
            bit_depth: Some(24),
            codec: "FLAC".into(),
            bitrate_kbps: None,
            duration_ms: 1000,
            format_key: key.into(),
            format_label: label.into(),
        };
        let album = aggregate_album(
            &dir,
            vec![
                probe(44_100, "pcm:44100:24", "44.1 kHz · 24-bit"),
                probe(96_000, "pcm:96000:24", "96 kHz · 24-bit"),
            ],
        )
        .expect("album");
        assert_eq!(album.format_key, "mixed");
        assert_eq!(album.format_label, "Mixed");
        assert_eq!(album.album_artist, "Artist");
    }

    #[test]
    fn dsd_groups_by_family() {
        assert_eq!(dsd_format(2_822_400), ("dsd64".into(), "DSD64".into()));
        assert_eq!(dsd_format(11_289_600), ("dsd256".into(), "DSD256".into()));
    }

    #[test]
    fn dsf_id3_text_frames_are_read() {
        let frame = |id: &[u8], text: &str| {
            let mut body = vec![3u8];
            body.extend_from_slice(text.as_bytes());
            let mut out = Vec::new();
            out.extend_from_slice(id);
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&body);
            out
        };
        let mut data = Vec::new();
        data.extend(frame(b"TIT2", "Title"));
        data.extend(frame(b"TPE2", "Artist"));
        data.extend(frame(b"TALB", "Album"));
        data.extend(frame(b"TYER", "1999"));
        data.extend(frame(b"TRCK", "3/9"));
        let tags = parse_id3v2_text(&data, 3, 0);
        assert_eq!(tags.title, "Title");
        assert_eq!(tags.album_artist, "Artist");
        assert_eq!(tags.album, "Album");
        assert_eq!(tags.year, Some(1999));
        assert_eq!(tags.track_no, Some(3));
    }
}
