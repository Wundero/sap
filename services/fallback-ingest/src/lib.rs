//! Fallback ingest service library — HTTP chunk ingestion with Bearer auth,
//! per-session reordering, and shared-volume recording.

pub mod auth;
pub mod recorder;
pub mod routes;

use std::path::PathBuf;
use std::sync::Arc;

use sap_auth::config::AuthConfig;

use crate::recorder::RecorderRegistry;

/// Shared application state passed to all handlers via [`axum::extract::State`].
pub struct AppState {
    /// HMAC token signing/validation configuration.
    pub auth_config: Arc<AuthConfig>,
    /// Root directory of the shared audio volume.
    pub audio_root: PathBuf,
    /// Chunk recording registry with per-session reordering.
    pub recorder: Arc<RecorderRegistry>,
}

impl AppState {
    /// Build application state from the auth config and the audio root.
    #[must_use]
    pub fn new(auth_config: Arc<AuthConfig>, audio_root: PathBuf) -> Self {
        Self {
            recorder: Arc::new(RecorderRegistry::new(audio_root.clone())),
            auth_config,
            audio_root,
        }
    }
}

pub use routes::create_router;
