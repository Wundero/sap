//! Finalize-worker: assembles transcript result, publishes via pub/sub,
//! and delivers webhook callbacks.
//!
//! Consumes `q:finalize` messages.

pub mod annotate;
pub mod filler;
pub mod find_replace;
pub mod handler;
pub mod modes;
pub mod postprocess;
pub mod webhook;
