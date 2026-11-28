use crate::model::BitDepth;

/// Engine error type.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("io: {0}")]
    Io(String),
    #[error("unsupported format: {0}")]
    Unsupported(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("seek failed: {0}")]
    Seek(String),
    #[error("seek requires stream restart")]
    SeekRestart,
    #[error("audio device error: {0}")]
    Device(String),
    #[error("stream build failed: {0}")]
    Stream(String),
    #[error("no output device available")]
    NoDevice,
    #[error("not playing")]
    NotPlaying,
    #[error("empty reel: no tracks loaded")]
    Empty,
    #[error("resample failed: {0}")]
    Resample(String),
}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Human-readable reason why the chain is not bit-perfect right now.
pub fn non_bit_perfect_reason(
    resampled: bool,
    gain: bool,
    limiter: bool,
    ch: bool,
    bits: BitDepth,
) -> Option<&'static str> {
    if resampled {
        Some("sample-rate conversion active")
    } else if gain {
        Some("trim gain applied")
    } else if limiter {
        Some("true-peak limiter engaged")
    } else if ch {
        Some("channel layout adapted")
    } else if bits == BitDepth::S32 {
        Some("32-bit source reduced to 24-bit working precision")
    } else {
        None
    }
}
