//! Picking an album folder through the Storage Access Framework, and keeping the grant.
//!
//! Android has two ways to let an app read something the listener chose. `ACTION_GET_CONTENT` (what
//! the dialog plugin uses) hands back a URI whose read grant dies with the task: after a force-stop
//! the shelf is a list of dead addresses. `ACTION_OPEN_DOCUMENT_TREE` plus
//! `ContentResolver.takePersistableUriPermission` records the grant with the system, so the same
//! folder can be rescanned after a reboot.
//!
//! The picker itself lives in Kotlin (`AlbumPlugin.kt`, next to `MainActivity`): an activity result
//! can only be delivered to something the Activity owns, and Tauri's plugin base already registers
//! the launcher and routes the result to an `@ActivityCallback`. This module is the Rust half: it
//! registers that plugin, invokes its commands, and turns the answer into shelf entries.
//!
//! A shelf entry is a JSON object `{"tree": "...", "folder": "..."}` rather than a bare tree URI,
//! because one picked tree can hold several albums. Keeping the folder in the entry is what lets
//! the deck remove *that* album instead of the whole tree.

use serde::{Deserialize, Serialize};
use tauri::plugin::{Builder, PluginHandle};
use tauri::{Manager, Runtime};

/// Plugin name registered with Tauri; the Kotlin class is loaded under it.
const PLUGIN_NAME: &str = "albumfolder";
const PACKAGE: &str = "app.audioflow.deck";
const CLASS: &str = "AlbumPlugin";

/// The plugin handle in managed state, so a command and the scan thread can both reach Kotlin.
pub struct AlbumFolder<R: Runtime>(pub PluginHandle<R>);

/// What the Kotlin walker reported for one picked tree.
#[derive(Debug, Deserialize)]
pub struct PickedTree {
    pub tree: String,
    pub label: String,
    pub albums: Vec<PickedAlbum>,
    /// True when the walk hit its depth or file cap. Worth one log line: a listener who picked a
    /// whole music library should know the deck is showing part of it.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub struct PickedAlbum {
    /// Folder relative to the picked tree; empty means the picked folder itself.
    pub folder: String,
    /// Human label for the folder (the tree's name for the root).
    pub label: String,
    pub files: Vec<PickedFile>,
}

#[derive(Debug, Deserialize)]
pub struct PickedFile {
    pub uri: String,
    /// Display name the provider reports, extension included.
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ShelfEntry {
    tree: String,
    folder: String,
}

/// The Tauri plugin that stands behind this module. Register it once, in `run()`, before any
/// command can ask for a folder.
pub fn plugin<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    Builder::new(PLUGIN_NAME)
        .setup(|app, api| {
            let handle = api.register_android_plugin(PACKAGE, CLASS)?;
            app.manage(AlbumFolder(handle));
            Ok(())
        })
        .build()
}

fn invoke<R: Runtime, T: serde::de::DeserializeOwned>(
    handle: &PluginHandle<R>,
    command: &str,
    payload: serde_json::Value,
) -> Result<T, String> {
    handle
        .run_mobile_plugin(command, payload)
        .map_err(|e| e.to_string())
}

/// Open the folder picker and wait for the listener. Returns one shelf entry per album found.
///
/// Blocks until the picker closes, which is why callers run it off the async runtime: the intent
/// result arrives on the Android main thread, and this waits for it from a worker.
pub fn pick<R: Runtime>(handle: &PluginHandle<R>) -> Result<Vec<String>, String> {
    let tree: PickedTree = invoke(handle, "pickFolder", serde_json::json!({}))?;
    if tree.truncated {
        log::warn!("{}: folder walk hit a limit; showing what fit", tree.label);
    }
    Ok(tree
        .albums
        .iter()
        .map(|album| ShelfEntry {
            tree: tree.tree.clone(),
            folder: album.folder.clone(),
        })
        .filter_map(|entry| serde_json::to_string(&entry).ok())
        .collect())
}

/// List a tree that was picked earlier. Fails with the provider's reason when the grant is gone.
pub fn list<R: Runtime>(handle: &PluginHandle<R>, tree: &str) -> Result<PickedTree, String> {
    invoke(handle, "listTree", serde_json::json!({ "tree": tree }))
}

/// Whether the system still holds a read grant for this tree.
pub fn granted<R: Runtime>(handle: &PluginHandle<R>, tree: &str) -> bool {
    #[derive(Deserialize)]
    struct Answer {
        granted: bool,
    }
    invoke::<R, Answer>(handle, "hasGrant", serde_json::json!({ "tree": tree }))
        .map(|a| a.granted)
        .unwrap_or(false)
}

/// A shelf entry taken apart. A bare string is accepted so a tree-only shelf (or a document shared
/// into the app) still opens; it means "every album in this tree".
pub struct Selection {
    pub tree: String,
    pub folder: Option<String>,
}

impl Selection {
    pub fn parse(entry: &str) -> Selection {
        match serde_json::from_str::<ShelfEntry>(entry) {
            Ok(e) => Selection {
                tree: e.tree,
                folder: Some(e.folder),
            },
            Err(_) => Selection {
                tree: entry.to_string(),
                folder: None,
            },
        }
    }

    /// The album this entry asks for, if the walk found it. `None` when a bare tree entry asks for
    /// all of them.
    pub fn album<'a>(&self, tree: &'a PickedTree) -> Option<&'a PickedAlbum> {
        match &self.folder {
            Some(folder) => tree.albums.iter().find(|a| &a.folder == folder),
            None => None,
        }
    }
}

/// True when this shelf entry still has a grant. Called at startup so a permission revoked in
/// Settings drops the album instead of leaving a row that dies on the first click.
pub fn still_granted<R: Runtime>(handle: &PluginHandle<R>, entry: &str) -> bool {
    granted(handle, &Selection::parse(entry).tree)
}
