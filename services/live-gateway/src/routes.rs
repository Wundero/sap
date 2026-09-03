//! HTTP route handlers and router construction for the live gateway.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use sap_auth::token::{TokenConfig, mint_tokens};

use crate::AppState;
use crate::session::{
    RollingCorrectionConfig, SessionConfig, SessionId, SessionRecord, SessionState,
};
use crate::session_store::hash_access_token;
use crate::ws::ws_stream_handler;

/// Request body for `POST /v1/live-sessions`.
#[derive(Debug, Deserialize)]
pub struct CreateSessionRequest {
    /// Optional rolling correction configuration.
    #[serde(default)]
    pub rolling_correction: RollingCorrectionConfig,
    /// Offline-quality progressive delivery mode. Mutually exclusive with
    /// `rolling_correction.enabled == true`.
    #[serde(default)]
    pub progressive_offline_quality: bool,
}

/// Response body for `POST /v1/live-sessions`.
#[derive(Debug, Serialize)]
pub struct CreateSessionResponse {
    /// The newly minted session identifier.
    pub session_id: SessionId,
    /// The access token (use as the WebSocket `access_token` query param).
    pub access_token: String,
    /// Access token expiry as RFC3339.
    pub access_token_expires_at: String,
    /// The refresh token.
    pub refresh_token: String,
    /// Refresh token expiry as RFC3339.
    pub refresh_token_expires_at: String,
}

/// Response body for `GET /v1/live-sessions/{session_id}`.
#[derive(Debug, Serialize)]
pub struct SessionMetadataResponse {
    /// The session identifier.
    pub session_id: SessionId,
    /// Current lifecycle state.
    pub state: SessionState,
    /// Creation timestamp as RFC3339.
    pub created_at: String,
    /// Recording size in bytes, if a recording exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_size_bytes: Option<u64>,
}

/// Compute an RFC3339 expiry timestamp from a token TTL.
fn expires_at_rfc3339(ttl: std::time::Duration) -> String {
    let expires_at = Utc::now()
        + chrono::Duration::from_std(ttl).expect("token TTL fits within chrono Duration range");
    expires_at.to_rfc3339()
}

/// `POST /v1/live-sessions` — create a session, mint tokens, persist state.
pub async fn create_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateSessionRequest>,
) -> impl IntoResponse {
    if let Err(err) = req.rolling_correction.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response();
    }

    if req.progressive_offline_quality && req.rolling_correction.enabled {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "progressive_offline_quality and rolling_correction are mutually exclusive"
            })),
        )
            .into_response();
    }

    let session_id = SessionId::new();

    let (access_token, refresh_token) = match mint_tokens(&session_id) {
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

    let ttl = TokenConfig::default();
    let record = SessionRecord {
        session_id,
        state: SessionState::Open,
        created_at: Utc::now(),
        access_token_hash: hash_access_token(&access_token.0),
        config: SessionConfig {
            rolling_correction: req.rolling_correction,
            progressive_offline_quality: req.progressive_offline_quality,
        },
    };

    if let Err(e) = state.sessions.store_session(&record).await {
        tracing::error!(%e, "failed to store session");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "session_store_failed" })),
        )
            .into_response();
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!(CreateSessionResponse {
            session_id,
            access_token: access_token.0,
            access_token_expires_at: expires_at_rfc3339(ttl.access_token_ttl),
            refresh_token: refresh_token.0,
            refresh_token_expires_at: expires_at_rfc3339(ttl.refresh_token_ttl),
        })),
    )
        .into_response()
}

/// `GET /v1/live-sessions/{session_id}` — return session metadata.
pub async fn get_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<Uuid>,
) -> impl IntoResponse {
    let sid = SessionId::from(session_id);
    match state.sessions.load_session(&sid).await {
        Ok(Some(record)) => {
            let recording_size_bytes = state.recorder.recording_size(sid).await;
            (
                StatusCode::OK,
                Json(serde_json::json!(SessionMetadataResponse {
                    session_id: record.session_id,
                    state: record.state,
                    created_at: record.created_at.to_rfc3339(),
                    recording_size_bytes,
                })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session_not_found" })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(%e, "failed to load session");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "redis_error" })),
            )
                .into_response()
        }
    }
}

/// `GET /health` — liveness probe with live ASR subsystem status.
async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let status = state.turn_pipeline.subsystem_status();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "vad": status.vad,
            "lid": status.lid,
            "router": status.router,
        })),
    )
}

/// Build the axum router for the live gateway.
pub fn create_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/live-sessions", post(create_session))
        .route("/v1/live-sessions/:session_id", get(get_session))
        .route(
            "/v1/live-sessions/:session_id/stream",
            get(ws_stream_handler),
        )
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LiveGatewayConfig;
    use crate::test_support::set_auth_secret;
    use crate::{AppState, build_state};

    async fn test_state() -> (Arc<AppState>, tempfile::TempDir) {
        set_auth_secret();
        let dir = tempfile::tempdir().unwrap();
        let config = LiveGatewayConfig {
            port: 0,
            redis_url: "redis://127.0.0.1:6379/".to_string(),
            shared_volume_root: dir.path().to_string_lossy().to_string(),
            live: crate::config::LiveConfig::default(),
        };
        let client = redis::Client::open(config.redis_url.as_str()).unwrap();
        let state = build_state(config, &client).await.unwrap();
        (state, dir)
    }

    async fn start_server(state: Arc<AppState>) -> String {
        let app = create_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    async fn post_session(
        url: &str,
        body: serde_json::Value,
    ) -> (reqwest::StatusCode, serde_json::Value) {
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{url}/v1/live-sessions"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.json().await.unwrap();
        (status, body)
    }

    #[tokio::test]
    async fn create_session_returns_201_with_tokens_and_open_state() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (status, body) = post_session(&url, serde_json::json!({})).await;
        assert_eq!(status, StatusCode::CREATED);

        let session_id = body["session_id"].as_str().unwrap().to_string();
        assert!(!body["access_token"].as_str().unwrap().is_empty());
        assert!(!body["refresh_token"].as_str().unwrap().is_empty());
        assert!(body["access_token_expires_at"].as_str().is_some());
        assert!(body["refresh_token_expires_at"].as_str().is_some());

        let sid = SessionId::from(uuid::Uuid::parse_str(&session_id).unwrap());
        let loaded = state.sessions.load_session(&sid).await.unwrap().unwrap();
        assert_eq!(loaded.state, SessionState::Open);
    }

    #[tokio::test]
    async fn create_session_with_valid_rolling_correction_201() {
        let (state, _dir) = test_state().await;
        let url = start_server(state).await;
        let (status, _body) = post_session(
            &url,
            serde_json::json!({
                "rolling_correction": {
                    "enabled": true,
                    "mode": "window_lifetime",
                    "window_lifetime_seconds": 30
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn create_session_progressive_offline_quality_only_201() {
        let (state, _dir) = test_state().await;
        let url = start_server(state).await;
        let (status, _body) = post_session(
            &url,
            serde_json::json!({ "progressive_offline_quality": true }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn create_session_both_mutually_exclusive_400() {
        let (state, _dir) = test_state().await;
        let url = start_server(state).await;
        let (status, body) = post_session(
            &url,
            serde_json::json!({
                "progressive_offline_quality": true,
                "rolling_correction": {
                    "enabled": true,
                    "mode": "turn_count",
                    "turn_count": 10
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("mutually exclusive")
        );
    }

    #[tokio::test]
    async fn get_session_valid_200() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (status, body) = post_session(&url, serde_json::json!({})).await;
        assert_eq!(status, StatusCode::CREATED);
        let session_id = body["session_id"].as_str().unwrap().to_string();

        let client = reqwest::Client::new();
        let resp = client
            .get(format!("{url}/v1/live-sessions/{session_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let meta: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(meta["state"].as_str().unwrap(), "open");
        assert_eq!(meta["session_id"].as_str().unwrap(), session_id);
    }

    #[tokio::test]
    async fn get_session_nonexistent_404() {
        let (state, _dir) = test_state().await;
        let url = start_server(state).await;
        let missing = uuid::Uuid::new_v4();

        let client = reqwest::Client::new();
        let resp = client
            .get(format!("{url}/v1/live-sessions/{missing}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
