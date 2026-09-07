//! Fallback ingest service — HTTP chunk ingestion with Bearer token auth.
//!
//! Alternative to the WebSocket ingest path: clients POST framed audio chunks
//! over HTTP instead of streaming over a socket. Every route is protected by
//! `sap_auth`'s `AuthLayer`, and the handler cross-checks the token's
//! `session_id` against the URL path.

mod auth;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use uuid::Uuid;

use sap_auth::config::AuthConfig;
use sap_auth::middleware::{AuthExtractor, AuthLayer};
use sap_live_core::types::SessionId;

/// Shared application state.
struct AppState {
    /// HMAC token signing/validation configuration.
    auth_config: Arc<AuthConfig>,
}

/// `POST /v1/fallback-ingest/{session_id}/chunks` — accept a framed chunk.
async fn post_chunk(
    AuthExtractor(auth): AuthExtractor,
    Path(session_id): Path<Uuid>,
    body: Bytes,
) -> impl IntoResponse {
    let path_sid = SessionId::from(session_id);
    if !auth::session_matches(&auth, path_sid) {
        return unauthorized("session_id_mismatch").into_response();
    }

    // Chunk recording/processing is deferred to a later phase; plan 16 only
    // wires authentication. Accept and acknowledge the bytes.
    tracing::debug!(%path_sid, bytes = body.len(), "accepted fallback chunk");
    (
        StatusCode::OK,
        Json(serde_json::json!({ "accepted": true, "received_bytes": body.len() })),
    )
        .into_response()
}

fn unauthorized(reason: &str) -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized", "reason": reason })),
    )
        .into_response()
}

fn create_router(state: Arc<AppState>) -> Router {
    let auth_config = state.auth_config.clone();
    Router::new()
        .route("/v1/fallback-ingest/:session_id/chunks", post(post_chunk))
        .route_layer(AuthLayer::new(auth_config))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "3200".to_string())
        .parse::<u16>()
        .map_err(|e| anyhow::anyhow!("invalid PORT: {e}"))?;

    let auth_config = Arc::new(AuthConfig::from_env());
    let state = Arc::new(AppState { auth_config });
    let app = create_router(state);

    let addr: SocketAddr = format!("0.0.0.0:{port}")
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid bind address: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "fallback-ingest listening");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use sap_auth::token::mint_access_token;
    use tower::util::ServiceExt;

    fn test_config() -> Arc<AuthConfig> {
        Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap())
    }

    fn app(config: Arc<AuthConfig>) -> Router {
        create_router(Arc::new(AppState {
            auth_config: config,
        }))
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
        assert_eq!(body["accepted"], true);
        assert_eq!(body["received_bytes"], 16);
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
