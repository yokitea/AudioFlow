//! Where the bytes come from: opens a filesystem path as a `Read + Seek` stream.

use std::io::{Read, Seek};
use std::sync::OnceLock;

use crate::error::{EngineError, Result};

/// What every consumer of file bytes needs: sequential reads and random access.
pub trait ReadSeek: Read + Seek + Send + Sync {}
impl<T: Read + Seek + Send + Sync> ReadSeek for T {}

type Opener = fn(&str) -> std::io::Result<Box<dyn ReadSeek>>;

static OPENER: OnceLock<Opener> = OnceLock::new();

/// Install a custom opener before the feeder thread starts.
pub fn set_opener(f: Opener) {
    let _ = OPENER.set(f);
}

/// Open a file path through the configured opener (defaults to `std::fs::File::open`).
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
