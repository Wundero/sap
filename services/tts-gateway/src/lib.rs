//! TTS gateway service library — text-to-speech streaming with tiered model
//! routing, standalone + conversation-attached delivery, and in-flight
//! cancellation.
//!
//! Provides language detection, voice-preset resolution, model routing,
//! cancellation, and the HTTP route surface used by the `tts-gateway` binary
//! and route tests.

/// In-flight synthesis cancellation registry.
pub mod cancel;
/// TTS gateway configuration.
pub mod config;
/// Conversation-attached delivery (Phase 21 contract).
pub mod conversation;
/// Gateway error types mapped to HTTP responses.
pub mod error;
/// Text language detection with override.
pub mod lid;
/// Tiered model routing.
pub mod route;
/// HTTP route handlers and router construction.
pub mod routes;
/// Per-tier voice preset catalog.
pub mod voices;

pub use routes::{AppState, create_router};
