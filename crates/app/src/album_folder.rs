//! SAF tree walker. Rust still decides what an album is; Kotlin only lists documents.

use std::collections::HashMap;
use std::io::Read;

use audioflow_engine::Reel;
use serde::Deserialize;

use crate::saf;

#[derive(Clone, Debug, Deserialize)]
pub struct SafDoc {
    pub uri: String,
    pub name: String,
    pub parent: String,
    pub folder: String,
    pub size: u64,
    pub dir: bool,
}

/// Key stored as a reel's identity: `<tree uri>|<parent document uri>`.
pub fn key(tree: &str, parent: &str) -> String {
    format!("{tree}|{parent}")
}

fn split_key(key: &str) -> Option<(&str, &str)> {
    key.split_once('|')
}

fn docs(tree: &str) -> Result<Vec<SafDoc>, String> {
    let body = saf::list_tree(tree).map_err(|e| format!("{tree}: {e}"))?;
    serde_json::from_str(&body).map_err(|e| format!("{tree}: bad document list: {e}"))
}

/// One SAF tree may hold several albums (one per folder). Return reels with
/// `dir` set to the composite key so `cover_art` can find the documents again.
pub fn reels_for_tree(tree: &str) -> Result<Vec<Reel>, String> {
    let all = docs(tree)?;
    log::info!("SAF scan {tree}: {} documents", all.len());
    let mut groups: Vec<(String, String, Vec<&SafDoc>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for doc in all.iter().filter(|d| !d.dir) {
        let slot = match index.get(&doc.parent) {
            Some(i) => *i,
            None => {
                let i = groups.len();
                index.insert(doc.parent.clone(), i);
                groups.push((doc.parent.clone(), doc.folder.clone(), Vec::new()));
                i
            }
        };
        groups[slot].2.push(doc);
    }

    let mut out = Vec::new();
    for (parent, folder, files) in groups {
        let paths: Vec<String> = files.iter().map(|d| d.uri.clone()).collect();
        log::info!("SAF album {folder}: {} candidate files", paths.len());
        if let Some(first) = paths.first() {
            match audioflow_engine::source::open(first) {
                Ok(_) => log::info!("SAF open ok: {first}"),
                Err(e) => log::error!("SAF open failed: {first}: {e}"),
            }
        }
        let built = audioflow_engine::album_from_paths(paths, folder.clone())
            .map_err(|e| format!("{tree}: {e}"))?;
        log::info!("SAF album {folder}: {} reel(s)", built.len());
        for mut reel in built {
            reel.dir = key(tree, &parent);
            out.push(reel);
        }
    }
    Ok(out)
}

/// Front cover: embedded picture from the first tagged track, then a sibling
/// image with the same priority rules as the desktop shelf.
pub fn cover_for_key(reel_key: &str) -> Result<Option<(String, Vec<u8>)>, String> {
    let (tree, parent) = split_key(reel_key).ok_or_else(|| "invalid SAF reel key".to_string())?;
    let docs: Vec<SafDoc> = docs(tree)?
        .into_iter()
        .filter(|d| d.parent == parent && !d.dir)
        .collect();

    let mut audio: Vec<&SafDoc> = docs
        .iter()
        .filter(|d| {
            std::path::Path::new(&d.name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| {
                    audioflow_engine::library::ACCEPTED
                        .iter()
                        .any(|a| e.eq_ignore_ascii_case(a))
                })
                .unwrap_or(false)
        })
        .collect();
    audio.sort_by(|a, b| a.name.cmp(&b.name));
    for doc in audio {
        let mut bytes = Vec::new();
        if let Ok(mut src) = audioflow_engine::source::open(&doc.uri) {
            let _ = src.read_to_end(&mut bytes);
            if let Some(found) = audioflow_engine::cover_from_bytes(&bytes) {
                return Ok(Some(found));
            }
        }
    }

    let mut images: Vec<&SafDoc> = docs
        .iter()
        .filter(|d| {
            std::path::Path::new(&d.name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| {
                    ["jpg", "jpeg", "png", "webp", "gif", "bmp"]
                        .iter()
                        .any(|a| e.eq_ignore_ascii_case(a))
                })
                .unwrap_or(false)
        })
        .collect();
    images.sort_by(|a, b| {
        let rank = |d: &SafDoc| {
            let n = d.name.to_lowercase();
            if n.contains("cover") {
                0
            } else if n.contains("front") {
                1
            } else if n.contains("folder") {
                2
            } else if n.contains("album") {
                3
            } else {
                4
            }
        };
        (rank(a), std::cmp::Reverse(a.size)).cmp(&(rank(b), std::cmp::Reverse(b.size)))
    });
    let Some(doc) = images.first() else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    let mut src =
        audioflow_engine::source::open(&doc.uri).map_err(|e| format!("{}: {e}", doc.uri))?;
    src.read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", doc.uri))?;
    let ext = std::path::Path::new(&doc.name)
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
    Ok(Some((mime.to_string(), bytes)))
}

/// Drop shelf entries whose persistable read grant was revoked.
pub fn valid_roots(roots: Vec<String>) -> Vec<String> {
    roots
        .into_iter()
        .filter(|uri| saf::has_permission(uri).unwrap_or(false))
        .collect()
}
