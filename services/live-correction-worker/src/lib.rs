//! Live correction worker — periodic high-accuracy re-decoding of completed
//! turns, streamed back to clients as rolling `correction` events.

pub mod audio_extractor;
pub mod config;
pub mod corrector;
pub mod differ;
pub mod publisher;
pub mod trigger;
pub mod types;
