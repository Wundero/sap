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

use sap_auth::error::AuthError;
use sap_auth::middleware::{AuthExtractor, AuthLayer};
use sap_auth::token::mint_tokens;
use sap_core::security::validate_webhook_url;
use sap_core::usage::{UsageContext, sanitize_external_id, sanitize_metadata};
use tracing::Instrument;

use crate::AppState;
use crate::handoff::{SubmitForProcessingRequest, SubmitOutcome};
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
    /// Arbitrary caller-supplied grouping identifier for usage analytics.
    #[serde(default)]
    pub external_id: Option<String>,
    /// Arbitrary caller-supplied JSON metadata for usage analytics.
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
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

/// Compute an RFC3339 expiry timestamp from a token TTL in seconds.
fn expires_at_rfc3339(ttl_secs: u64) -> String {
    let expires_at = Utc::now() + chrono::Duration::seconds(ttl_secs as i64);
    expires_at.to_rfc3339()
}

/// Request body for `POST /v1/auth/refresh`.
#[derive(Debug, Deserialize)]
pub struct RefreshRequest {
    refresh_token: String,
}

/// Response body for `POST /v1/auth/refresh`.
#[derive(Debug, Serialize)]
pub struct RefreshResponse {
    access_token: String,
    access_token_expires_at: String,
}

/// `POST /v1/live-sessions` — create a session, mint tokens, persist state.
pub async fn create_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateSessionRequest>,
) -> axum::response::Response {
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

    let external_id = sanitize_external_id(req.external_id.clone(), &state.config.usage_limits);
    let metadata = sanitize_metadata(req.metadata.clone(), &state.config.usage_limits);
    let usage_context = UsageContext {
        external_id,
        metadata,
    };
    let run_id = session_id.to_string();
    let span = sap_otel::span("live-session", &run_id, &usage_context);

    create_session_inner(state, req, session_id, usage_context)
        .instrument(span)
        .await
}

async fn create_session_inner(
    state: Arc<AppState>,
    req: CreateSessionRequest,
    session_id: SessionId,
    usage_context: UsageContext,
) -> axum::response::Response {
    state
        .turn_pipeline
        .set_session_context(session_id, usage_context.clone())
        .await;

    let mut redis_conn = state.redis.clone();
    let (access_token, refresh_token) =
        match mint_tokens(&session_id, &state.auth_config, &mut redis_conn).await {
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

    let record = SessionRecord {
        session_id,
        state: SessionState::Open,
        created_at: Utc::now(),
        access_token_hash: hash_access_token(access_token.as_str()),
        config: SessionConfig {
            rolling_correction: req.rolling_correction,
            progressive_offline_quality: req.progressive_offline_quality,
            usage_context,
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
            access_token: access_token.into_string(),
            access_token_expires_at: expires_at_rfc3339(state.auth_config.access_token_ttl),
            refresh_token: refresh_token.into_string(),
            refresh_token_expires_at: expires_at_rfc3339(state.auth_config.refresh_token_ttl),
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
            let recording_size_bytes = state.recorder.session_size(sid).await;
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

/// `POST /v1/live-sessions/{session_id}/submit-for-processing` — submit a
/// session recording to the async pipeline.
pub async fn submit_for_processing(
    State(state): State<Arc<AppState>>,
    AuthExtractor(auth): AuthExtractor,
    Path(session_id): Path<Uuid>,
    Json(req): Json<SubmitForProcessingRequest>,
) -> impl IntoResponse {
    let sid = SessionId::from(session_id);
    if auth.session_id != sid {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized", "reason": "session_id_mismatch" })),
        )
            .into_response();
    }

    if let Some(ref url) = req.webhook_url
        && let Err(e) = validate_webhook_url(url, state.config.allow_private_webhook_urls)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("invalid webhook_url: {e}") })),
        )
            .into_response();
    }

    let mut conn = state.redis.clone();
    let shared_volume = std::path::Path::new(&state.config.shared_volume_root);
    match crate::handoff::handle_submit_for_processing(
        sid,
        req,
        &state.sessions,
        &state.state_machine,
        &mut conn,
        shared_volume,
    )
    .await
    {
        Ok(SubmitOutcome::QueuedImmediate { job_id }) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "job_id": job_id.to_string(), "status": "queued_immediate" })),
        )
            .into_response(),
        Ok(SubmitOutcome::QueuedAtClose { job_id }) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "job_id": job_id.to_string(), "status": "queued_at_close" })),
        )
            .into_response(),
        Ok(SubmitOutcome::AlreadyQueuedAtClose { job_id }) => (
            StatusCode::OK,
            Json(serde_json::json!({ "job_id": job_id.to_string(), "status": "queued_at_close" })),
        )
            .into_response(),
        Ok(SubmitOutcome::AlreadySubmitted { job_id }) => (
            StatusCode::OK,
            Json(serde_json::json!({ "job_id": job_id.to_string(), "status": "submitted" })),
        )
            .into_response(),
        Ok(SubmitOutcome::SessionExpired) => (
            StatusCode::GONE,
            Json(serde_json::json!({ "error": "session_expired" })),
        )
            .into_response(),
        Ok(SubmitOutcome::SessionNotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session_not_found" })),
        )
            .into_response(),
        Ok(SubmitOutcome::RecordingMissing) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "recording_missing" })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(%e, %sid, "failed to submit session for processing");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "submit_failed" })),
            )
                .into_response()
        }
    }
}

/// `POST /v1/auth/refresh` — mint a new access token from a valid refresh token.
///
/// This endpoint is intentionally not protected by `AuthLayer`: the refresh
/// token value itself is the credential. Refresh is stateless and cheap (HMAC
/// signing only); rate limiting may be added later if abuse is observed.
pub async fn refresh_token_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RefreshRequest>,
) -> impl IntoResponse {
    let mut redis_conn = state.redis.clone();
    match sap_auth::token::refresh_access_token(
        &req.refresh_token,
        &state.auth_config,
        &mut redis_conn,
    )
    .await
    {
        Ok(access_token) => (
            StatusCode::OK,
            Json(RefreshResponse {
                access_token: access_token.into_string(),
                access_token_expires_at: expires_at_rfc3339(state.auth_config.access_token_ttl),
            }),
        )
            .into_response(),
        Err(
            AuthError::RefreshTokenNotFound
            | AuthError::RefreshTokenExpired
            | AuthError::InvalidTokenFormat,
        ) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "invalid_refresh_token",
                "reason": "invalid_refresh_token",
            })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(%e, "refresh token error");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "internal_error" })),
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
    let auth_config = state.auth_config.clone();

    let protected = Router::new()
        .route(
            "/v1/live-sessions/:session_id/submit-for-processing",
            post(submit_for_processing),
        )
        .layer(AuthLayer::new(auth_config));

    Router::new()
        .route("/health", get(health))
        .route("/v1/live-sessions", post(create_session))
        .route("/v1/auth/refresh", post(refresh_token_handler))
        .route("/v1/live-sessions/:session_id", get(get_session))
        .route(
            "/v1/live-sessions/:session_id/stream",
            get(ws_stream_handler),
        )
        .merge(protected)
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
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        };
        let client = redis::Client::open(config.redis_url.as_str()).unwrap();
        let state = build_state(config, &client, None).await.unwrap();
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
        let access_token = body["access_token"].as_str().unwrap();
        let refresh_token = body["refresh_token"].as_str().unwrap();
        assert!(access_token.starts_with("sap_at_v1."));
        assert!(refresh_token.starts_with("sap_rt_v1."));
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

    async fn submit(
        url: &str,
        session_id: &str,
        token: Option<&str>,
        body: serde_json::Value,
    ) -> (reqwest::StatusCode, serde_json::Value) {
        let client = reqwest::Client::new();
        let mut req = client
            .post(format!(
                "{url}/v1/live-sessions/{session_id}/submit-for-processing"
            ))
            .json(&body);
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({}));
        (status, body)
    }

    async fn create_session_with_token(state: &Arc<AppState>) -> (SessionId, String) {
        let session_id = SessionId::new();
        let access_token =
            sap_auth::token::mint_access_token(&session_id, &state.auth_config).unwrap();
        let record = SessionRecord {
            session_id,
            state: SessionState::Open,
            created_at: Utc::now(),
            access_token_hash: hash_access_token(access_token.as_str()),
            config: SessionConfig {
                rolling_correction: RollingCorrectionConfig::default(),
                progressive_offline_quality: false,
                usage_context: UsageContext::default(),
            },
        };
        state.sessions.store_session(&record).await.unwrap();
        (session_id, access_token.into_string())
    }

    #[tokio::test]
    async fn submit_open_session_returns_202_queued_at_close() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (sid, token) = create_session_with_token(&state).await;

        let (status, body) =
            submit(&url, &sid.to_string(), Some(&token), serde_json::json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["status"].as_str().unwrap(), "queued_at_close");
        assert!(body["job_id"].as_str().is_some());
    }

    #[tokio::test]
    async fn submit_open_twice_is_idempotent() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (sid, token) = create_session_with_token(&state).await;

        let (s1, b1) = submit(&url, &sid.to_string(), Some(&token), serde_json::json!({})).await;
        let (s2, b2) = submit(&url, &sid.to_string(), Some(&token), serde_json::json!({})).await;
        assert_eq!(s1, StatusCode::ACCEPTED);
        assert_eq!(s2, StatusCode::OK);
        assert_eq!(b1["job_id"], b2["job_id"], "idempotent job_id");
    }

    #[tokio::test]
    async fn submit_requires_bearer_token() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (sid, _token) = create_session_with_token(&state).await;

        let (status, _body) = submit(&url, &sid.to_string(), None, serde_json::json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn submit_not_found_returns_404() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let missing_sid = SessionId::new();
        let token = sap_auth::token::mint_access_token(&missing_sid, &state.auth_config)
            .unwrap()
            .into_string();

        let (status, body) = submit(
            &url,
            &missing_sid.to_string(),
            Some(&token),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"].as_str().unwrap(), "session_not_found");
    }

    #[tokio::test]
    async fn submit_invalid_webhook_url_400() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (sid, token) = create_session_with_token(&state).await;

        let (status, _body) = submit(
            &url,
            &sid.to_string(),
            Some(&token),
            serde_json::json!({ "webhook_url": "file:///etc/passwd" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    async fn post_refresh(
        url: &str,
        body: serde_json::Value,
    ) -> (reqwest::StatusCode, serde_json::Value) {
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{url}/v1/auth/refresh"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.json().await.unwrap_or(serde_json::json!({}));
        (status, body)
    }

    #[tokio::test]
    async fn refresh_valid_token_returns_new_access() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (_status, created) = post_session(&url, serde_json::json!({})).await;
        let refresh_token = created["refresh_token"].as_str().unwrap().to_string();

        let (status, body) =
            post_refresh(&url, serde_json::json!({ "refresh_token": refresh_token })).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["access_token"]
                .as_str()
                .unwrap()
                .starts_with("sap_at_v1.")
        );
        assert!(body["access_token_expires_at"].as_str().is_some());
    }

    #[tokio::test]
    async fn refresh_nonexistent_token() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let bogus = format!("sap_rt_v1.{}", "a".repeat(64));
        let (status, body) =
            post_refresh(&url, serde_json::json!({ "refresh_token": bogus })).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"].as_str().unwrap(), "invalid_refresh_token");
    }

    #[tokio::test]
    async fn refresh_expired_token() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let hex = "b".repeat(64);
        let mut conn = state.redis.clone();
        let entry = serde_json::json!({ "session_id": SessionId::new().to_string(), "exp": 1 });
        let _: () = redis::cmd("SET")
            .arg(format!("refresh_token:{hex}"))
            .arg(entry.to_string())
            .query_async(&mut conn)
            .await
            .unwrap();

        let (status, body) = post_refresh(
            &url,
            serde_json::json!({ "refresh_token": format!("sap_rt_v1.{hex}") }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"].as_str().unwrap(), "invalid_refresh_token");

        let _: () = redis::cmd("DEL")
            .arg(format!("refresh_token:{hex}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn refresh_token_no_prefix() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let (status, body) = post_refresh(
            &url,
            serde_json::json!({ "refresh_token": "no-prefix-token" }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"].as_str().unwrap(), "invalid_refresh_token");
    }

    #[tokio::test]
    async fn refresh_malformed_json_400() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{url}/v1/auth/refresh"))
            .body("{ not valid json")
            .header("content-type", "application/json")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refresh_missing_body_400() {
        let (state, _dir) = test_state().await;
        let url = start_server(state.clone()).await;
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{url}/v1/auth/refresh"))
            .header("content-type", "application/json")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}
