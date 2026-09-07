//! Integration tests for the fallback-ingest HTTP service: auth, frame
//! parsing, reordering, and shared-volume recording.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use tower::util::ServiceExt;

use fallback_ingest::{AppState, create_router};
use sap_auth::config::AuthConfig;
use sap_auth::token::mint_access_token;
use sap_live_core::chunk::FLAG_AUDIO_CHUNK;
use sap_live_core::types::SessionId;

/// Build a framed chunk body: `[seq u32 BE][len u32 BE][flags u8][payload]`.
fn frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
    let mut data = Vec::with_capacity(9 + payload.len());
    data.extend_from_slice(&seq.to_be_bytes());
    data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    data.push(flags);
    data.extend_from_slice(payload);
    data
}

fn recording_path(dir: &tempfile::TempDir, sid: SessionId) -> PathBuf {
    dir.path()
        .join("live")
        .join(sid.to_string())
        .join("recording.raw")
}

fn app(config: Arc<AuthConfig>, dir: &tempfile::TempDir) -> Router {
    let state = AppState::new(config, dir.path().to_path_buf());
    create_router(Arc::new(state))
}

async fn send(app: Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::json!({}));
    (status, json)
}

async fn post_chunk(
    app: Router,
    sid: SessionId,
    token: &str,
    body: Vec<u8>,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/fallback-ingest/{sid}/chunks"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    send(app, req).await
}

#[tokio::test]
async fn test_valid_chunk_stored_on_shared_volume() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid = SessionId::new();
    let token = mint_access_token(&sid, &config).unwrap();

    let (status, body) = post_chunk(
        app(config, &dir),
        sid,
        token.as_str(),
        frame(0, b"hello", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ack"], true);
    assert_eq!(body["watermark"], 1);

    let recorded = tokio::fs::read(recording_path(&dir, sid)).await.unwrap();
    assert_eq!(recorded, b"hello");
}

#[tokio::test]
async fn test_out_of_order_chunks_reordered() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid = SessionId::new();
    let token = mint_access_token(&sid, &config).unwrap();
    let app = app(config, &dir);

    // seq 1 arrives first: buffered, watermark stays 0.
    let (status, body) = post_chunk(
        app.clone(),
        sid,
        token.as_str(),
        frame(1, b"second", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["watermark"], 0);

    // seq 0 arrives: contiguous run flushes in sequence order.
    let (status, body) = post_chunk(
        app,
        sid,
        token.as_str(),
        frame(0, b"first", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["watermark"], 2);

    let recorded = tokio::fs::read(recording_path(&dir, sid)).await.unwrap();
    assert_eq!(recorded, b"firstsecond");
}

#[tokio::test]
async fn test_duplicate_sequence_idempotent() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid = SessionId::new();
    let token = mint_access_token(&sid, &config).unwrap();
    let app = app(config, &dir);

    for _ in 0..2 {
        let (status, body) = post_chunk(
            app.clone(),
            sid,
            token.as_str(),
            frame(0, b"once", FLAG_AUDIO_CHUNK),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ack"], true);
    }

    let recorded = tokio::fs::read(recording_path(&dir, sid)).await.unwrap();
    assert_eq!(recorded, b"once");
}

#[tokio::test]
async fn test_auth_token_invalid_returns_401() {
    // ttl 0 mints an already-expired access token.
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 0, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid = SessionId::new();
    let token = mint_access_token(&sid, &config).unwrap();

    let (status, body) = post_chunk(
        app(config, &dir),
        sid,
        token.as_str(),
        frame(0, b"x", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthorized");
}

#[tokio::test]
async fn test_session_id_mismatch_returns_401() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid_a = SessionId::new();
    let sid_b = SessionId::new();
    let token = mint_access_token(&sid_a, &config).unwrap();

    // Token for session A, URL names session B.
    let (status, body) = post_chunk(
        app(config, &dir),
        sid_b,
        token.as_str(),
        frame(0, b"x", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["reason"], "session_id_mismatch");
}

#[tokio::test]
async fn test_health_endpoint() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let req = Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let (status, body) = send(app(config, &dir), req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn test_gap_in_sequence_holds_buffer() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid = SessionId::new();
    let token = mint_access_token(&sid, &config).unwrap();
    let app = app(config, &dir);

    post_chunk(
        app.clone(),
        sid,
        token.as_str(),
        frame(0, b"p0", FLAG_AUDIO_CHUNK),
    )
    .await;
    // Gap: seq 3 arrives while seq 1 and 2 are missing.
    let (_, body) = post_chunk(
        app.clone(),
        sid,
        token.as_str(),
        frame(3, b"p3", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(body["watermark"], 1);
    let recorded = tokio::fs::read(recording_path(&dir, sid)).await.unwrap();
    assert_eq!(recorded, b"p0");

    // Fill the gap.
    post_chunk(
        app.clone(),
        sid,
        token.as_str(),
        frame(1, b"p1", FLAG_AUDIO_CHUNK),
    )
    .await;
    let (_, body) = post_chunk(
        app.clone(),
        sid,
        token.as_str(),
        frame(2, b"p2", FLAG_AUDIO_CHUNK),
    )
    .await;
    assert_eq!(body["watermark"], 4);

    let recorded = tokio::fs::read(recording_path(&dir, sid)).await.unwrap();
    assert_eq!(recorded, b"p0p1p2p3");
}

#[tokio::test]
async fn test_multiple_sessions_independent() {
    let config = Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let sid_a = SessionId::new();
    let sid_b = SessionId::new();
    let token_a = mint_access_token(&sid_a, &config).unwrap();
    let token_b = mint_access_token(&sid_b, &config).unwrap();
    let app = app(config, &dir);

    // Interleave chunk POSTs across the two sessions.
    post_chunk(
        app.clone(),
        sid_a,
        token_a.as_str(),
        frame(0, b"a0", FLAG_AUDIO_CHUNK),
    )
    .await;
    post_chunk(
        app.clone(),
        sid_b,
        token_b.as_str(),
        frame(0, b"b0", FLAG_AUDIO_CHUNK),
    )
    .await;
    post_chunk(
        app.clone(),
        sid_a,
        token_a.as_str(),
        frame(1, b"a1", FLAG_AUDIO_CHUNK),
    )
    .await;
    post_chunk(
        app.clone(),
        sid_b,
        token_b.as_str(),
        frame(1, b"b1", FLAG_AUDIO_CHUNK),
    )
    .await;

    let recorded_a = tokio::fs::read(recording_path(&dir, sid_a)).await.unwrap();
    let recorded_b = tokio::fs::read(recording_path(&dir, sid_b)).await.unwrap();
    assert_eq!(recorded_a, b"a0a1");
    assert_eq!(recorded_b, b"b0b1");
}
