//! Where the bytes come from.
//!
//! On a desktop that is a path and `std::fs::File`. On Android the listener picks a file through
//! the Storage Access Framework, so the engine is handed a `content://` URI that only the document
//! provider can resolve — and resolving it means a JNI call into `ContentResolver` plus a
//! `ParcelFileDescriptor`.
//!
//! Rather than teach the decoder, the DSD reader, the tag reader and the scanner about two kinds of
//! address, they all keep talking about an opaque `&str` and ask this module for a reader. The
//! platform installs one opener at startup; the default reads a path, so tests and the desktop
//! binary need no setup at all.
//!
//! The reader must be `Send` because the feeder thread owns it, and `Seek` because seeking is not
//! an optimisation here: `FileStream::rewind` reopens the source, and CUE windows seek into the
//! middle of a file. A provider that can only hand out a pipe (some cloud providers do) cannot be
//! played gaplessly; that is a limitation worth naming rather than hiding.

use std::io::{Read, Seek};
use std::sync::OnceLock;

use crate::error::{EngineError, Result};

/// What every consumer of file bytes needs: sequential reads and random access.
pub trait ReadSeek: Read + Seek + Send + Sync {}
impl<T: Read + Seek + Send + Sync> ReadSeek for T {}

type Opener = fn(&str) -> std::io::Result<Box<dyn ReadSeek>>;

static OPENER: OnceLock<Opener> = OnceLock::new();

/// Install the platform opener. Only the first call wins: an app sets this once, before the engine
/// thread exists, and a later caller must not be able to swap the source of truth under a running
/// feeder.
pub fn set_opener(f: Opener) {
    let _ = OPENER.set(f);
}

/// Open an address. `path` is a filesystem path on desktop and a `content://` URI on Android.
pub fn open(path: &str) -> Result<Box<dyn ReadSeek>> {
    let opener = OPENER.get().copied().unwrap_or(read_file);
    opener(path).map_err(|e| EngineError::Io(format!("{path}: {e}")))
}

fn read_file(path: &str) -> std::io::Result<Box<dyn ReadSeek>> {
    Ok(Box::new(std::fs::File::open(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_opener_reads_a_path_and_names_the_file_on_failure() {
        let dir = std::env::temp_dir().join(format!("audioflow-source-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tone.wav");
        std::fs::write(&file, b"RIFF").unwrap();

        let mut r = open(file.to_str().unwrap()).expect("open a real file");
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, b"RIFF");

        let missing = dir.join("nope.wav");
        let err = match open(missing.to_str().unwrap()) {
            Ok(_) => panic!("a missing file must not open"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains("nope.wav"),
            "error should name the file: {err}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
