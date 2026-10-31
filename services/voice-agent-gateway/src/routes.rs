//! HTTP/WebSocket routes for the voice-agent gateway.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio::sync::mpsc;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use sap_auth::config::AuthConfig;
use sap_auth::error::AuthError;
use sap_auth::middleware::{AuthExtractor, AuthLayer};
use sap_auth::token::{mint_tokens, refresh_access_token};
use sap_auth::ws_auth::validate_ws_token;
use sap_core::usage::UsageContext;
use sap_live_core::types::SessionId;
use sap_usage::UsageRecorder;
use tracing::Instrument;

use crate::bridge::{self, Control};
use crate::config::VoiceAgentConfig;
use crate::dual::ConversationHub;
use crate::events::{ConversationEvent, OutboundFrame, parse_admin_command};
use crate::state::{ConversationRecord, ConversationState, ConversationStore, EndOfThoughtMode};

/// Minimum interval between in-band `auth_refresh` attempts per connection.
const REFRESH_RATE_LIMIT: Duration = Duration::from_secs(30);

/// Shared application state.
pub struct AppState {
    /// Service configuration.
    pub config: VoiceAgentConfig,
    /// Redis connection manager.
    pub redis: redis::aio::ConnectionManager,
    /// HTTP client for upstream calls.
    pub http: reqwest::Client,
    /// Authentication configuration.
    pub auth_config: Arc<AuthConfig>,
    /// Conversation persistence.
    pub sessions: ConversationStore,
    /// Dual-delivery hub.
    pub hub: Arc<ConversationHub>,
    /// Running conversation bridges, keyed by conversation id.
    pub runtimes: Arc<RwLock<HashMap<String, ConversationRuntime>>>,
    /// Monotonic client/admin stream id allocator.
    pub next_client_id: AtomicU64,
    /// Optional usage-event recorder; `None` disables persistence.
    pub usage_recorder: Option<Arc<UsageRecorder>>,
}

/// Per-conversation runtime handles for a live bridge.
pub struct ConversationRuntime {
    /// Upstream audio channel into the bridge.
    pub audio_tx: mpsc::UnboundedSender<Vec<u8>>,
    /// Admin control channel into the bridge.
    pub control_tx: mpsc::UnboundedSender<Control>,
    /// Bridge task handle.
    pub handle: tokio::task::JoinHandle<()>,
}

/// Request body for `POST /v1/conversations`.
#[derive(Debug, Deserialize)]
pub struct CreateConversationRequest {
    /// Configured wake phrases; empty/absent skips `listening_for_wake`.
    #[serde(default)]
    pub wake_phrases: Option<Vec<String>>,
    /// Fuzzy-match tolerance (fraction of phrase length).
    #[serde(default)]
    pub wake_phrase_tolerance: Option<f64>,
    /// End-of-thought outcome mode.
    #[serde(default)]
    pub end_of_thought_mode: Option<EndOfThoughtMode>,
    /// End-of-thought silence threshold, in seconds.
    #[serde(default)]
    pub end_of_thought_silence_threshold_seconds: Option<f64>,
    /// Whether barge-in proactively cancels in-flight TTS.
    #[serde(default)]
    pub barge_in_auto_cancel: Option<bool>,
    /// Caller-supplied grouping identifier for usage metrics.
    #[serde(default)]
    pub external_id: Option<String>,
    /// Caller-supplied JSON metadata for usage metrics.
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Live session-creation fields, forwarded verbatim to live-gateway.
    #[serde(flatten)]
    pub session: serde_json::Map<String, serde_json::Value>,
}

/// Response body for `POST /v1/conversations`.
#[derive(Debug, Serialize)]
pub struct CreateConversationResponse {
    /// The conversation identifier (UUID string).
    pub conversation_id: String,
    /// The underlying live session identifier.
    pub session_id: String,
    /// Access token for the client/admin streams.
    pub access_token: String,
    /// Refresh token.
    pub refresh_token: String,
    /// WebSocket URL for the admin stream.
    pub admin_stream_url: String,
}

/// Request body for `POST /v1/auth/refresh`.
#[derive(Debug, Deserialize)]
struct RefreshRequest {
    refresh_token: String,
}

/// Build shared [`AppState`] from configuration and a Redis client.
///
/// # Errors
///
/// Returns an error when Redis connection or auth configuration fails.
pub async fn build_state(
    config: VoiceAgentConfig,
    redis_client: &redis::Client,
) -> anyhow::Result<Arc<AppState>> {
    use anyhow::Context;

    let redis = redis_client
        .get_connection_manager()
        .await
        .context("failed to connect to Redis")?;
    let auth_config = Arc::new(AuthConfig::try_from_env().context("auth config")?);
    let usage_recorder = std::env::var("DATABASE_URL")
        .or_else(|_| std::env::var("SAP_POSTGRES_URL"))
        .ok()
        .map(|url| Arc::new(UsageRecorder::connect(&url)));
    if usage_recorder.is_none() {
        tracing::warn!("DATABASE_URL / SAP_POSTGRES_URL unset; usage events will not be persisted");
    }
    Ok(Arc::new(AppState {
        config,
        redis: redis.clone(),
        http: reqwest::Client::new(),
        auth_config,
        sessions: ConversationStore::new(redis),
        hub: Arc::new(ConversationHub::new()),
        runtimes: Arc::new(RwLock::new(HashMap::new())),
        next_client_id: AtomicU64::new(1),
        usage_recorder,
    }))
}

/// Build the axum router for the voice-agent gateway.
pub fn create_router(state: Arc<AppState>) -> Router {
    let auth_config = state.auth_config.clone();

    let protected = Router::new()
        .route("/v1/conversations/:id/stop", post(stop_conversation))
        .layer(AuthLayer::new(auth_config));

    Router::new()
        .route("/health", get(health))
        .route("/v1/conversations", post(create_conversation))
        .route("/v1/auth/refresh", post(refresh_token_handler))
        .route(
            "/v1/conversations/:id/client-stream",
            get(client_stream_handler),
        )
        .route(
            "/v1/conversations/:id/admin-stream",
            get(admin_stream_handler),
        )
        .merge(protected)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// `GET /health` — liveness probe.
async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

/// `POST /v1/conversations` — wrap a live session with conversation state.
pub async fn create_conversation(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateConversationRequest>,
) -> impl IntoResponse {
    if let Err(reason) = validate_create(&req) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": reason })),
        )
            .into_response();
    }

    let conversation_id = Uuid::new_v4();
    let usage_ctx = UsageContext {
        external_id: req.external_id.clone(),
        metadata: req.metadata.clone(),
    };
    let run_id = conversation_id.to_string();
    let span = sap_otel::span("conversation", &run_id, &usage_ctx);
    create_conversation_inner(state, req, conversation_id, usage_ctx)
        .instrument(span)
        .await
}

async fn create_conversation_inner(
    state: Arc<AppState>,
    req: CreateConversationRequest,
    conversation_id: Uuid,
    usage_ctx: UsageContext,
) -> axum::response::Response {
    let live_url = format!(
        "{}/v1/live-sessions",
        state.config.live_gateway_url.trim_end_matches('/')
    );
    let body = serde_json::Value::Object(req.session.clone());
    let resp = match state.http.post(&live_url).json(&body).send().await {
        Ok(resp) if resp.status().is_success() => resp,
        Ok(resp) => {
            tracing::error!(status = %resp.status(), "live session create failed");
            return live_session_create_failed().into_response();
        }
        Err(e) => {
            tracing::error!(%e, "live session create transport error");
            return live_session_create_failed().into_response();
        }
    };
    let live: serde_json::Value = match resp.json().await {
        Ok(value) => value,
        Err(e) => {
            tracing::error!(%e, "live session create invalid json");
            return live_session_create_failed().into_response();
        }
    };
    let Some(session_id) = live
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    else {
        return live_session_create_failed().into_response();
    };
    let Some(session_access_token) = live
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    else {
        return live_session_create_failed().into_response();
    };

    let conversation_sid = SessionId::from(conversation_id);
    let mut redis = state.redis.clone();
    let (access_token, refresh_token) =
        match mint_tokens(&conversation_sid, &state.auth_config, &mut redis).await {
            Ok(tokens) => tokens,
            Err(e) => {
                tracing::error!(%e, "failed to mint tokens");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "token_mint_failed" })),
                )
                    .into_response();
            }
        };

    let wake_phrases = req.wake_phrases.clone().unwrap_or_default();
    let record = ConversationRecord {
        conversation_id: conversation_id.to_string(),
        session_id,
        session_access_token,
        state: ConversationRecord::initial_state(&wake_phrases),
        wake_phrases,
        wake_phrase_tolerance: req
            .wake_phrase_tolerance
            .unwrap_or(state.config.default_wake_phrase_tolerance),
        end_of_thought_mode: req
            .end_of_thought_mode
            .unwrap_or(EndOfThoughtMode::SignalOnly),
        end_of_thought_silence_threshold_seconds: req
            .end_of_thought_silence_threshold_seconds
            .unwrap_or(state.config.default_end_of_thought_silence_seconds),
        barge_in_auto_cancel: req
            .barge_in_auto_cancel
            .unwrap_or(state.config.barge_in_auto_cancel_default),
        external_id: usage_ctx.external_id.clone(),
        metadata: usage_ctx.metadata.clone(),
        created_at: Utc::now(),
    };

    if let Err(e) = state.sessions.store(&record).await {
        tracing::error!(%e, "failed to store conversation");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "store_failed" })),
        )
            .into_response();
    }

    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let bridge_deps = bridge::BridgeDeps {
        config: state.config.clone(),
        store: ConversationStore::new(state.redis.clone()),
        hub: state.hub.clone(),
        http: state.http.clone(),
        conversation_id: conversation_id.to_string(),
        record: record.clone(),
        usage_recorder: state.usage_recorder.clone(),
    };
    let handle = tokio::spawn(bridge::run_bridge(bridge_deps, audio_rx, control_rx));
    state.runtimes.write().await.insert(
        conversation_id.to_string(),
        ConversationRuntime {
            audio_tx,
            control_tx,
            handle,
        },
    );

    let response = CreateConversationResponse {
        conversation_id: conversation_id.to_string(),
        session_id: record.session_id,
        access_token: access_token.into_string(),
        refresh_token: refresh_token.into_string(),
        admin_stream_url: admin_stream_url(
            &state.config.public_base_url,
            &conversation_id.to_string(),
        ),
    };
    (StatusCode::CREATED, Json(response)).into_response()
}

/// `POST /v1/conversations/:id/stop` — transition a conversation to `stopped`.
pub async fn stop_conversation(
    State(state): State<Arc<AppState>>,
    AuthExtractor(auth): AuthExtractor,
    Path(conversation_id): Path<Uuid>,
) -> impl IntoResponse {
    if auth.session_id != SessionId::from(conversation_id) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized", "reason": "session_id_mismatch" })),
        )
            .into_response();
    }

    let id = conversation_id.to_string();
    match state.sessions.load(&id).await {
        Ok(Some(record)) if record.is_terminal() => (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "stopped" })),
        )
            .into_response(),
        Ok(Some(_)) => {
            if let Err(e) = state
                .sessions
                .set_state(&id, ConversationState::Stopped)
                .await
            {
                tracing::error!(%e, "failed to set stopped state");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "redis_error" })),
                )
                    .into_response();
            }
            state
                .hub
                .broadcast_event(&id, &ConversationEvent::Stopped)
                .await;
            if let Some(runtime) = state.runtimes.read().await.get(&id) {
                let _ = runtime.control_tx.send(Control::Stop);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "status": "stopped" })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "conversation_not_found" })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(%e, "failed to load conversation");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "redis_error" })),
            )
                .into_response()
        }
    }
}

/// `POST /v1/auth/refresh` — mint a fresh access token from a refresh token.
async fn refresh_token_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RefreshRequest>,
) -> impl IntoResponse {
    let mut redis = state.redis.clone();
    match refresh_access_token(&req.refresh_token, &state.auth_config, &mut redis).await {
        Ok(access_token) => (
            StatusCode::OK,
            Json(serde_json::json!({ "access_token": access_token.into_string() })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid_refresh_token" })),
        )
            .into_response(),
    }
}

/// `GET /v1/conversations/:id/client-stream` — WebSocket upgrade handler.
pub async fn client_stream_handler(
    ws: WebSocketUpgrade,
    Path(conversation_id): Path<Uuid>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    if let Err(response) = authorize_stream(&params, conversation_id, &state).await {
        return response;
    }
    ws.on_upgrade(move |socket| client_stream_connection(socket, conversation_id, state))
}

/// `GET /v1/conversations/:id/admin-stream` — WebSocket upgrade handler.
pub async fn admin_stream_handler(
    ws: WebSocketUpgrade,
    Path(conversation_id): Path<Uuid>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    if let Err(response) = authorize_stream(&params, conversation_id, &state).await {
        return response;
    }
    ws.on_upgrade(move |socket| admin_stream_connection(socket, conversation_id, state))
}

/// Shared pre-upgrade auth + existence check for both stream handlers.
async fn authorize_stream(
    params: &HashMap<String, String>,
    conversation_id: Uuid,
    state: &Arc<AppState>,
) -> Result<(), axum::response::Response> {
    let token = match params.get("access_token") {
        Some(token) if !token.is_empty() => token.clone(),
        _ => return Err(unauthorized("missing_token")),
    };
    let sid = SessionId::from(conversation_id);
    match validate_ws_token(&token, &sid, &state.auth_config) {
        Ok(_) => {}
        Err(AuthError::SessionIdMismatch) => return Err(unauthorized("session_id_mismatch")),
        Err(_) => return Err(unauthorized("invalid_token")),
    }
    match state.sessions.load(&conversation_id.to_string()).await {
        Ok(Some(record)) if record.is_terminal() => Err(unauthorized("conversation_stopped")),
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(conversation_not_found()),
        Err(_) => Err(internal_error()),
    }
}

/// Run a client stream connection to completion.
async fn client_stream_connection(
    mut socket: WebSocket,
    conversation_id: Uuid,
    state: Arc<AppState>,
) {
    let id = conversation_id.to_string();
    let client_id = state.next_client_id.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::unbounded_channel::<OutboundFrame>();
    state.hub.register_client(&id, client_id, tx).await;

    let mut last_refresh: Option<Instant> = None;

    loop {
        tokio::select! {
            frame = rx.recv() => {
                let Some(frame) = frame else { break };
                let msg = match frame {
                    OutboundFrame::Json(value) => Message::Text(value.to_string()),
                    OutboundFrame::Binary(bytes) => Message::Binary(bytes),
                };
                if socket.send(msg).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Binary(data))) => {
                        if let Some(runtime) = state.runtimes.read().await.get(&id) {
                            let _ = runtime.audio_tx.send(data.to_vec());
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        let sid = SessionId::from(conversation_id);
                        if let Some(resp) = handle_auth_refresh(&text, &sid, &state.auth_config, &mut last_refresh)
                            && socket.send(Message::Text(resp)).await.is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Err(_)) => break,
                    None => break,
                }
            }
        }
    }

    state.hub.unregister_client(&id, client_id).await;
}

/// Run an admin stream connection to completion.
async fn admin_stream_connection(
    mut socket: WebSocket,
    conversation_id: Uuid,
    state: Arc<AppState>,
) {
    let id = conversation_id.to_string();
    let client_id = state.next_client_id.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::unbounded_channel::<serde_json::Value>();
    state.hub.register_admin(&id, client_id, tx).await;

    loop {
        tokio::select! {
            value = rx.recv() => {
                let Some(value) = value else { break };
                let Ok(json) = serde_json::to_string(&value) else { continue };
                if socket.send(Message::Text(json)).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        if let Some(command) = parse_admin_command(&text) {
                            let control = bridge::control_for(command);
                            if let Some(runtime) = state.runtimes.read().await.get(&id) {
                                let _ = runtime.control_tx.send(control);
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(_))) => {}
                    Some(Err(_)) => break,
                    None => break,
                }
            }
        }
    }

    state.hub.unregister_admin(&id, client_id).await;
}

/// Handle an in-band `auth_refresh` message; returns a reply to send, or `None`.
fn handle_auth_refresh(
    text: &str,
    conversation_sid: &SessionId,
    config: &AuthConfig,
    last_refresh: &mut Option<Instant>,
) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    if object.get("type")?.as_str()? != "auth_refresh" {
        return None;
    }
    let new_token = object.get("access_token")?.as_str()?.to_string();

    if let Some(last) = *last_refresh
        && last.elapsed() < REFRESH_RATE_LIMIT
    {
        return Some(auth_refresh_error("rate_limited"));
    }
    *last_refresh = Some(Instant::now());

    match validate_ws_token(&new_token, conversation_sid, config) {
        Ok(_) => None,
        Err(e) => Some(auth_refresh_error(auth_refresh_reason(&e))),
    }
}

/// Validate the conversation request body; returns a stable error reason.
fn validate_create(req: &CreateConversationRequest) -> Result<(), &'static str> {
    if let Some(tolerance) = req.wake_phrase_tolerance
        && !(0.0..=1.0).contains(&tolerance)
    {
        return Err("wake_phrase_tolerance must be in 0.0..=1.0");
    }
    if let Some(seconds) = req.end_of_thought_silence_threshold_seconds
        && seconds < 0.0
    {
        return Err("end_of_thought_silence_threshold_seconds must be >= 0");
    }
    Ok(())
}

/// Format the admin-stream URL for a conversation.
#[must_use]
pub fn admin_stream_url(public_base_url: &str, conversation_id: &str) -> String {
    format!(
        "{}/v1/conversations/{conversation_id}/admin-stream",
        public_base_url.trim_end_matches('/')
    )
}

fn auth_refresh_reason(e: &AuthError) -> &'static str {
    match e {
        AuthError::InvalidTokenFormat => "invalid_token_format",
        AuthError::InvalidSignature => "invalid_signature",
        AuthError::TokenExpired { .. } => "token_expired",
        AuthError::SessionIdMismatch => "session_id_mismatch",
        _ => "invalid_token",
    }
}

fn auth_refresh_error(reason: &str) -> String {
    serde_json::json!({ "type": "auth_refresh_error", "reason": reason }).to_string()
}

fn unauthorized(reason: &str) -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized", "reason": reason })),
    )
        .into_response()
}

fn conversation_not_found() -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "conversation_not_found" })),
    )
        .into_response()
}

fn internal_error() -> axum::response::Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "internal_error" })),
    )
        .into_response()
}

fn live_session_create_failed() -> axum::response::Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(serde_json::json!({ "error": "live_session_create_failed" })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_request_parses_conversation_and_flattens_live_fields() {
        let req: CreateConversationRequest = serde_json::from_str(
            r#"{
                "wake_phrases": ["hey sap"],
                "wake_phrase_tolerance": 0.4,
                "end_of_thought_mode": "auto_stop",
                "rolling_correction": { "enabled": true },
                "num_speakers": 2
            }"#,
        )
        .unwrap();

        assert_eq!(
            req.wake_phrases.as_deref(),
            Some(&["hey sap".to_string()][..])
        );
        assert!((req.wake_phrase_tolerance.unwrap() - 0.4).abs() < f64::EPSILON);
        assert_eq!(req.end_of_thought_mode, Some(EndOfThoughtMode::AutoStop));
        assert_eq!(
            req.session["rolling_correction"]["enabled"],
            serde_json::json!(true)
        );
        assert_eq!(req.session["num_speakers"], serde_json::json!(2));
        assert!(!req.session.contains_key("wake_phrases"));
    }

    #[test]
    fn create_request_without_conversation_fields_defaults() {
        let req: CreateConversationRequest =
            serde_json::from_str(r#"{"num_speakers": 3}"#).unwrap();
        assert_eq!(req.wake_phrases, None);
        assert_eq!(req.wake_phrase_tolerance, None);
        assert_eq!(req.end_of_thought_mode, None);
        assert_eq!(req.session["num_speakers"], serde_json::json!(3));
    }

    #[test]
    fn validate_create_accepts_defaults() {
        let req: CreateConversationRequest = serde_json::from_str("{}").unwrap();
        assert!(validate_create(&req).is_ok());
    }

    #[test]
    fn validate_create_rejects_out_of_range_tolerance() {
        let req: CreateConversationRequest =
            serde_json::from_str(r#"{"wake_phrase_tolerance": 1.5}"#).unwrap();
        assert_eq!(
            validate_create(&req),
            Err("wake_phrase_tolerance must be in 0.0..=1.0")
        );
    }

    #[test]
    fn validate_create_rejects_negative_silence_threshold() {
        let req: CreateConversationRequest =
            serde_json::from_str(r#"{"end_of_thought_silence_threshold_seconds": -1.0}"#).unwrap();
        assert_eq!(
            validate_create(&req),
            Err("end_of_thought_silence_threshold_seconds must be >= 0")
        );
    }

    #[test]
    fn admin_stream_url_strips_trailing_slash() {
        assert_eq!(
            admin_stream_url("wss://api.example.com/", "conv-1"),
            "wss://api.example.com/v1/conversations/conv-1/admin-stream"
        );
        assert_eq!(
            admin_stream_url("wss://api.example.com", "conv-1"),
            "wss://api.example.com/v1/conversations/conv-1/admin-stream"
        );
    }
}
