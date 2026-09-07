//! Finalize-worker: assembles transcript result, publishes via pub/sub,
//! and delivers webhook callbacks.
//!
//! Consumes `q:finalize` messages.

pub mod find_replace;
pub mod handler;
pub mod webhook;
