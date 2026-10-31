//! Live Gateway service library — HTTP session lifecycle, WebSocket ingestion,
//! and dual-tee recording for live transcription.

pub mod auth;
pub mod chunk_handler;
pub mod config;
pub mod correction_relay;
pub mod event_relay;
pub mod handoff;
pub mod language_id;
pub mod model_router;
pub mod reaper;
pub mod recorder;
pub mod routes;
pub mod session;
pub mod session_store;
pub mod state_machine;
pub mod timeline;
pub mod turn_detector;
pub mod turn_pipeline;
pub mod usage;
pub mod ws;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use redis::aio::ConnectionManager;
use tokio::sync::{RwLock, mpsc};

use sap_auth::config::AuthConfig;
use sap_live_core::events::LiveEvent;

use crate::chunk_handler::ChunkHandler;
use crate::config::LiveGatewayConfig;
use crate::language_id::{LanguageIdentifier, LidConfig};
use crate::recorder::SessionRecorder;
use crate::session::SessionId;
use crate::session_store::SessionStore;
use crate::state_machine::SessionStateMachine;
use crate::timeline::SessionTimeline;
use crate::turn_pipeline::TurnPipeline;

/// Server-assigned per-session stream identifier.
pub type StreamId = String;

/// Set of active WebSocket outbound channels, keyed by session then stream.
///
/// A session may hold multiple concurrent WebSocket connections, each with a
/// server-assigned [`StreamId`]; each connection contributes one unbounded
/// sender of [`LiveEvent`]s.
pub type ConnectionSet =
    Arc<RwLock<HashMap<SessionId, HashMap<StreamId, mpsc::UnboundedSender<LiveEvent>>>>>;

/// Shared application state passed to all handlers via [`axum::extract::State`].
pub struct AppState {
    /// Service configuration (port, Redis URL, shared volume root).
    pub config: LiveGatewayConfig,
    /// Redis-backed session store.
    pub sessions: SessionStore,
    /// Redis connection manager for handoff job-record creation + enqueue.
    pub redis: ConnectionManager,
    /// HMAC token signing/validation configuration.
    pub auth_config: Arc<AuthConfig>,
    /// Atomic session state machine (Open → Closed transitions).
    pub state_machine: Arc<SessionStateMachine>,
    /// Active WebSocket connections, used for event broadcasts.
    pub connections: ConnectionSet,
    /// Per-session monotonic stream-id counter (server-assigned, no client id).
    pub stream_counters: Arc<RwLock<HashMap<SessionId, u64>>>,
    /// Chunk reorder + recorder dispatch handler.
    pub chunk_handler: Arc<ChunkHandler>,
    /// Per-track recording file manager.
    pub recorder: Arc<SessionRecorder>,
    /// Per-session cross-stream time-alignment timeline.
    pub timeline: Arc<SessionTimeline>,
    /// Live ASR turn pipeline (VAD → LID → routing → relay).
    pub turn_pipeline: Arc<TurnPipeline>,
    /// Optional usage-event recorder; `None` when no Postgres URL is configured.
    pub usage_recorder: Option<sap_usage::UsageRecorder>,
}

/// Load the language identifier from configuration, degrading gracefully.
///
/// Returns `None` when the `sherpa` feature is disabled, model paths are
/// unset, or sherpa-onnx cannot build the identifier — in which case every
/// turn routes to the fallback model.
fn load_lid(config: &LidConfig) -> Option<Arc<dyn LanguageIdentifier>> {
    #[cfg(feature = "sherpa")]
    {
        if config.encoder_path.is_empty() || config.decoder_path.is_empty() {
            tracing::info!("LID model paths not configured; all turns route to fallback");
            return None;
        }
        match crate::language_id::SherpaLanguageIdentifier::from_paths(
            &config.encoder_path,
            &config.decoder_path,
            config.min_confidence,
        ) {
            Some(lid) => Some(Arc::new(lid)),
            None => {
                tracing::warn!("LID model failed to load; all turns route to fallback");
                None
            }
        }
    }
    #[cfg(not(feature = "sherpa"))]
    {
        let _ = config;
        tracing::info!("sherpa feature disabled; LID unavailable, all turns route to fallback");
        None
    }
}

/// Build the shared application state from configuration and a Redis client.
///
/// # Errors
///
/// Returns an error if the Redis connection manager cannot be established.
pub async fn build_state(
    config: LiveGatewayConfig,
    redis_client: &redis::Client,
    usage_recorder: Option<sap_usage::UsageRecorder>,
) -> anyhow::Result<Arc<AppState>> {
    let conn = redis_client.get_connection_manager().await?;

    let sessions = SessionStore::new(conn.clone());
    let recorder = Arc::new(SessionRecorder::new(PathBuf::from(
        config.shared_volume_root.clone(),
    )));
    let connections: ConnectionSet = Arc::new(RwLock::new(HashMap::new()));
    let timeline = Arc::new(SessionTimeline::new());
    let lid = load_lid(&config.live.lid);
    let turn_pipeline = Arc::new(TurnPipeline::new(
        crate::model_router::ModelRouter::new(config.live.model_router.clone()),
        lid,
        config.live.turn_detector.clone(),
        config.live.lid.sample_rate,
        connections.clone(),
        conn.clone(),
    ));
    let chunk_handler = Arc::new(
        ChunkHandler::new(recorder.clone(), connections.clone(), timeline.clone())
            .with_turn_pipeline(turn_pipeline.clone()),
    );
    let state_machine = Arc::new(SessionStateMachine::new(redis_client.clone()));
    let auth_config = Arc::new(AuthConfig::from_env());

    Ok(Arc::new(AppState {
        config,
        sessions,
        redis: conn,
        auth_config,
        state_machine,
        connections,
        stream_counters: Arc::new(RwLock::new(HashMap::new())),
        chunk_handler,
        recorder,
        timeline,
        turn_pipeline,
        usage_recorder,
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
    /// helper and the value is set exactly once before any test reads it. The
    /// value must be ≥ 32 bytes to satisfy `sap_auth::AuthConfig`'s minimum
    /// signing-key length.
    pub(crate) fn set_auth_secret() {
        SET_SECRET.call_once(|| {
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var(
                    "SAP_AUTH_SECRET",
                    "live-gateway-test-secret-0123456789abcdef0123456789",
                );
            }
        });
    }
}
