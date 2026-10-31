//! HTTP routes: authenticated chunk ingestion plus a public health probe.

use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use uuid::Uuid;

use sap_auth::middleware::{AuthExtractor, AuthLayer};
use sap_live_core::chunk::parse_frame;
use sap_live_core::types::SessionId;

use crate::AppState;
use crate::auth;

/// Build the application router: authed chunk ingestion + public `/health`.
///
/// Only the chunk route is wrapped in [`AuthLayer`]; the health probe stays
/// public for load balancers and orchestrators.
pub fn create_router(state: Arc<AppState>) -> Router {
    let auth_config = state.auth_config.clone();
    Router::new()
        .route("/v1/fallback-ingest/:session_id/chunks", post(post_chunk))
        .route_layer(AuthLayer::new(auth_config))
        .route("/health", get(health))
        .with_state(state)
}

/// `GET /health` — liveness probe.
async fn health() -> (StatusCode, Json<serde_json::Value>) {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

/// `POST /v1/fallback-ingest/{session_id}/chunks` — accept a framed chunk.
///
/// Cross-checks the token's session against the URL path, parses the frame,
/// and hands it to the recorder for reordering + append. Responds with the
/// watermark (next expected sequence index) after every successful write.
async fn post_chunk(
    State(state): State<Arc<AppState>>,
    AuthExtractor(auth): AuthExtractor,
    Path(session_id): Path<Uuid>,
    body: Bytes,
) -> axum::response::Response {
    let path_sid = SessionId::from(session_id);
    if !auth::session_matches(&auth, path_sid) {
        return unauthorized("session_id_mismatch");
    }

    let (frame, _consumed) = match parse_frame(&body) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::debug!(%path_sid, %e, "rejected malformed chunk frame");
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid_frame" })),
            )
                .into_response();
        }
    };

    let run_id = path_sid.to_string();
    let ctx = sap_otel::UsageContext::default();
    let start = Instant::now();
    let result = state.recorder.insert_and_flush(path_sid, frame).await;
    let elapsed = start.elapsed();
    sap_otel::usage_meter().record_stage(&run_id, &ctx, "chunk_recording", elapsed);

    match result {
        Ok(watermark) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ack": true, "watermark": watermark })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(%path_sid, %e, "failed to write chunk recording");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "write_failed" })),
            )
                .into_response()
        }
    }
}

fn unauthorized(reason: &str) -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized", "reason": reason })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use sap_auth::config::AuthConfig;
    use sap_auth::token::mint_access_token;
    use tower::util::ServiceExt;

    fn test_config() -> Arc<AuthConfig> {
        Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap())
    }

    fn app(config: Arc<AuthConfig>) -> Router {
        let dir = tempfile::tempdir().unwrap();
        create_router(Arc::new(AppState::new(config, dir.path().to_path_buf())))
    }

    fn chunk_request(session_id: SessionId, auth_header: Option<String>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(format!("/v1/fallback-ingest/{session_id}/chunks"));
        if let Some(value) = auth_header {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        builder.body(Body::from(vec![0u8; 16])).unwrap()
    }

    async fn respond(app: Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json = serde_json::from_slice(&body).unwrap_or(serde_json::json!({}));
        (status, json)
    }

    #[tokio::test]
    async fn fallback_ingest_valid_token() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let req = chunk_request(sid, Some(format!("Bearer {}", access.as_str())));
        let (status, body) = respond(app(config.clone()), req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ack"], true);
        assert_eq!(body["watermark"], 1);
    }

    #[tokio::test]
    async fn fallback_ingest_missing_token() {
        let config = test_config();
        let sid = SessionId::new();
        let req = chunk_request(sid, None);
        let (status, body) = respond(app(config), req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["reason"], "missing_token");
    }

    #[tokio::test]
    async fn fallback_ingest_expired_token() {
        let config = Arc::new(AuthConfig::new(vec![7u8; 32], 0, 86_400).unwrap());
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let req = chunk_request(sid, Some(format!("Bearer {}", access.as_str())));
        let (status, body) = respond(app(config.clone()), req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["reason"], "token_expired");
    }

    #[tokio::test]
    async fn fallback_ingest_session_id_mismatch() {
        let config = test_config();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();
        let access = mint_access_token(&sid_a, &config).unwrap();
        // Token for session A, URL names session B.
        let req = chunk_request(sid_b, Some(format!("Bearer {}", access.as_str())));
        let (status, body) = respond(app(config.clone()), req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["reason"], "session_id_mismatch");
    }

    #[tokio::test]
    async fn fallback_ingest_invalid_signature() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap().into_string();
        let mut bytes = access.into_bytes();
        let dot = bytes.iter().rposition(|&b| b == b'.').unwrap();
        bytes[dot + 1] = if bytes[dot + 1] == b'A' { b'B' } else { b'A' };
        let access = String::from_utf8(bytes).unwrap();
        let req = chunk_request(sid, Some(format!("Bearer {access}")));
        let (status, body) = respond(app(config.clone()), req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["reason"], "invalid_signature");
    }

    #[tokio::test]
    async fn fallback_ingest_wrong_scheme() {
        let config = test_config();
        let sid = SessionId::new();
        let req = chunk_request(sid, Some("Basic abc123".to_string()));
        let (status, body) = respond(app(config), req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["reason"], "invalid_token_format");
    }
}
