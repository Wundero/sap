//! Live Gateway service library — HTTP session lifecycle, WebSocket ingestion,
//! and dual-tee recording for live transcription.

pub mod auth;
pub mod chunk_handler;
pub mod config;
pub mod recorder;
pub mod routes;
pub mod session;
pub mod session_store;
pub mod state_machine;
pub mod ws;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{RwLock, mpsc};

use sap_live_core::events::LiveEvent;

use crate::chunk_handler::ChunkHandler;
use crate::config::LiveGatewayConfig;
use crate::recorder::SessionRecorder;
use crate::session::SessionId;
use crate::session_store::SessionStore;
use crate::state_machine::SessionStateMachine;

/// Set of active WebSocket outbound channels, keyed by session.
///
/// Each session may hold multiple concurrent connections; each connection
/// contributes one unbounded sender of [`LiveEvent`]s used for ack broadcasts.
pub type ConnectionSet = Arc<RwLock<HashMap<SessionId, Vec<mpsc::UnboundedSender<LiveEvent>>>>>;

/// Shared application state passed to all handlers via [`axum::extract::State`].
pub struct AppState {
    /// Service configuration (port, Redis URL, shared volume root).
    pub config: LiveGatewayConfig,
    /// Redis-backed session store.
    pub sessions: SessionStore,
    /// Atomic session state machine (Open → Closed transitions).
    pub state_machine: Arc<SessionStateMachine>,
    /// Active WebSocket connections, used for ack broadcasts.
    pub connections: ConnectionSet,
    /// Chunk reorder + recorder dispatch handler.
    pub chunk_handler: Arc<ChunkHandler>,
    /// Per-session recording file manager.
    pub recorder: Arc<SessionRecorder>,
}

/// Build the shared application state from configuration and a Redis client.
///
/// # Errors
///
/// Returns an error if the Redis connection manager cannot be established.
pub async fn build_state(
    config: LiveGatewayConfig,
    redis_client: &redis::Client,
) -> anyhow::Result<Arc<AppState>> {
    let conn = redis_client.get_connection_manager().await?;

    let sessions = SessionStore::new(conn);
    let recorder = Arc::new(SessionRecorder::new(PathBuf::from(
        config.shared_volume_root.clone(),
    )));
    let connections: ConnectionSet = Arc::new(RwLock::new(HashMap::new()));
    let chunk_handler = Arc::new(ChunkHandler::new(recorder.clone(), connections.clone()));
    let state_machine = Arc::new(SessionStateMachine::new(redis_client.clone()));

    Ok(Arc::new(AppState {
        config,
        sessions,
        state_machine,
        connections,
        chunk_handler,
        recorder,
    }))
}

pub use routes::create_router;

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Once;

    static SET_SECRET: Once = Once::new();

    /// Set `SAP_AUTH_SECRET` so token minting/validation works in tests.
    ///
    /// `std::env::set_var` is `unsafe` in edition 2024; this is a test-only
    /// helper and the value is set exactly once before any test reads it.
    pub(crate) fn set_auth_secret() {
        SET_SECRET.call_once(|| {
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var("SAP_AUTH_SECRET", "live-gateway-test-secret");
            }
        });
    }
}
