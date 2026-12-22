//! AudioFlow engine: bit-transparent, gapless audio playback.
//!
//! Signal path — single, linear, no EQ, no loudness normalisation, no dither:
//!
//! ```text
//! file ──▶ symphonia decode ──▶ [resample] ──▶ [trim] ──▶ true-peak guard ──▶ ring ──▶ device
//!          (delay/padding       only if the      only if      catches only       (f32)
//!           already trimmed)    device can't     the user      material above
//!                               run at the       moved the     the ceiling
//!                               file's rate      TRIM knob
//! ```
//!
//! Every bracketed stage is *transparent by default*: when it is not needed it leaves sample values
//! bit-identical, and the engine reports which stages actually acted through `PipelineFacts`, which
//! is what drives the BIT-PERFECT lamp on the deck.
//!
//! ## What "bit perfect" means here, concretely
//!
//! * Internally the path is `f32`. That is lossless: every 16, 20 and 24 bit integer PCM value is
//!   exactly representable in an IEEE-754 binary32 significand, so nothing is rounded on decode.
//! * The device is asked to run at the file's rate. Only if it cannot is a resampler inserted, and
//!   then `PipelineFacts::resampled` is set and the lamp goes out.
//! * `PipelineFacts::bit_perfect` is true only when nothing in the chain altered a sample value:
//!   no resample, no trim, no gain reduction, no channel fold, and a container width that carries
//!   the source exactly.

#[cfg(all(feature = "output", target_os = "android"))]
mod aaudio;
#[cfg(all(feature = "output", target_os = "macos"))]
mod coreaudio;
pub mod decoder;
#[cfg(feature = "output")]
pub mod device;
pub mod dsd;
pub mod error;
pub mod library;
pub mod limiter;
pub mod meter;
pub mod model;
pub mod pipeline;
#[cfg(feature = "output")]
pub mod player;
pub mod resampler;
pub mod source;
#[cfg(all(feature = "output", target_os = "windows"))]
mod wasapi;

pub use error::{EngineError, Result};
pub use library::{
    album as album_at, album_from_paths, cover_from_bytes, inspect as inspect_file, Reel,
};
pub use meter::MeterCells;
pub use model::{
    db_to_lin, lin_to_db, volume_db_clamped, BitDepth, Codec, DeckState, EngineConfig, Hertz,
    Meters, PipelineFacts, TrackInfo, Transport,
};
pub use pipeline::FeedStatus;
#[cfg(feature = "output")]
pub use player::Player;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
