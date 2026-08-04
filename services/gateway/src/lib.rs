//! Gateway service library — HTTP API for transcription job submission.
//!
//! Provides configuration, held-connection management, and route handlers
//! used by the gateway binary and integration tests.

/// Gateway configuration from `SapConfig` and env vars.
pub mod config;
/// Held-connection management via Redis pub/sub completion bridge.
pub mod held_connection;
/// HTTP route handlers and router construction.
pub mod routes;

pub use routes::AppState;
