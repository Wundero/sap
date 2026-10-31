//! In-process TTS streaming end-to-end test suite.
//!
//! Spawns the real `tts-gateway` in-process against mocked upstream model
//! services (wiremock, or a tiny slow axum server for cancellation). No Redis
//! and no Docker: `AppState.redis` is `None`, so conversation-attached
//! delivery is deferred to Phase 21 and only standalone streaming, routing,
//! hard errors, and cancellation are exercised here.
//!
//! Run with `cargo test --test tts -- --test-threads=1`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tts_gateway::cancel::CancellationRegistry;
use tts_gateway::config::TtsGatewayConfig;
use tts_gateway::routes::{AppState, create_router};
use tts_gateway::voices::VoiceCatalog;

// ---------------------------------------------------------------------------
// Test audio blob (no fixture file needed)
// ---------------------------------------------------------------------------

/// Build a plausible mono 16 kHz / 16-bit PCM WAV byte blob.
fn test_audio() -> Vec<u8> {
    let pcm: &[u8] = &[
        0x00, 0x00, 0xFF, 0x7F, 0x00, 0x80, 0x00, 0x00, 0x10, 0x27, 0xE8, 0x03, 0x64, 0x00, 0xC8,
        0x00,
    ];
    let data_len = u32::try_from(pcm.len()).expect("pcm len fits u32");
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes()); // sample rate
    wav.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

/// Start a wiremock upstream answering `POST /v1/audio/speech` with WAV audio.
async fn start_mock() -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/audio/speech"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .insert_header("content-type", "audio/wav")
                .set_body_bytes(test_audio()),
        )
        .mount(&server)
        .await;
    server
}

/// Start the in-process gateway against `primary`/`fallback` upstream URIs.
///
/// Returns the bound port. `redis` is `None`, so conversation-attached
/// delivery is unavailable (deferred to Phase 21).
async fn start_gateway(primary_uri: String, fallback_uri: String) -> u16 {
    let state = Arc::new(AppState {
        config: TtsGatewayConfig {
            port: 0,
            redis_url: "redis://127.0.0.1:6379".into(),
            shared_volume_path: "/tmp/sap-audio".into(),
            tts_primary_url: primary_uri,
            tts_fallback_url: fallback_uri,
            voices_path: "voices.toml".into(),
            upstream_timeout_seconds: 120,
        },
        http: reqwest::Client::new(),
        voices: Arc::new(VoiceCatalog::placeholder()),
        cancels: Arc::new(CancellationRegistry::new()),
        redis: None,
        usage_recorder: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gateway");
    let port = listener.local_addr().expect("gateway addr").port();
    tokio::spawn(async move {
        axum::serve(listener, create_router(state)).await.ok();
    });
    // Give the server a moment to begin accepting connections.
    tokio::time::sleep(Duration::from_millis(200)).await;
    port
}

// Slow upstream parameters for the cancellation scenario.
const SLOW_CHUNKS: usize = 20;
const SLOW_CHUNK_DELAY_MS: u64 = 200;
const SLOW_CHUNK_BYTES: &[u8] = b"0123456789abcdef";

/// Start a tiny axum server whose `POST /v1/audio/speech` streams `SLOW_CHUNKS`
/// chunks with `SLOW_CHUNK_DELAY_MS` between each (~4 s total, uncancelled).
async fn slow_upstream() -> std::net::SocketAddr {
    async fn speech_handler() -> impl IntoResponse {
        let stream = futures_util::stream::unfold(0usize, move |i| async move {
            if i >= SLOW_CHUNKS {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(SLOW_CHUNK_DELAY_MS)).await;
            let chunk: Bytes = Bytes::from_static(SLOW_CHUNK_BYTES);
            Some((Ok::<Bytes, std::convert::Infallible>(chunk), i + 1))
        });
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "audio/wav")
            .body(Body::from_stream(stream))
            .expect("build slow upstream response")
    }

    let app = axum::Router::new().route("/v1/audio/speech", axum::routing::post(speech_handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind slow upstream");
    let addr = listener.local_addr().expect("slow upstream addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    addr
}

/// POST `/v1/tts/stream` with a JSON body and return the response.
async fn post_stream(port: u16, body: serde_json::Value) -> anyhow::Result<reqwest::Response> {
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/tts/stream"))
        .json(&body)
        .send()
        .await?;
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Scenario 1 — standalone + primary routing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn standalone_primary_routing() -> anyhow::Result<()> {
    let primary = start_mock().await;
    let fallback = start_mock().await;
    let port = start_gateway(primary.uri(), fallback.uri()).await;

    let resp = post_stream(
        port,
        serde_json::json!({ "text": "Hello, how are you today?", "voice": "agent-default" }),
    )
    .await?;

    assert_eq!(resp.status(), 202, "expected 202, got {}", resp.status());

    let request_id = resp
        .headers()
        .get("x-tts-request-id")
        .expect("x-tts-request-id header")
        .to_str()
        .expect("header is ascii");
    uuid::Uuid::parse_str(request_id).expect("x-tts-request-id is a valid UUID");

    let content_type = resp
        .headers()
        .get("content-type")
        .expect("content-type header")
        .to_str()
        .expect("content-type is ascii");
    assert_eq!(content_type, "audio/wav");

    let body = resp.bytes().await?;
    assert_eq!(body.as_ref(), test_audio().as_slice());

    let primary_reqs = primary.received_requests().await.expect("primary requests");
    assert_eq!(
        primary_reqs.len(),
        1,
        "primary should receive exactly one request"
    );

    let fallback_reqs = fallback
        .received_requests()
        .await
        .expect("fallback requests");
    assert!(
        fallback_reqs.is_empty(),
        "fallback should receive no requests"
    );

    let payload: serde_json::Value = serde_json::from_slice(&primary_reqs[0].body)?;
    assert_eq!(payload["voice"], "aiden", "primary preset voice mismatch");
    assert_eq!(payload["language"], "en", "detected language mismatch");
    assert!(
        payload.get("reference_audio").is_none(),
        "reference_audio must never reach the model"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 2 — fallback routing (Arabic detected)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fallback_routing_arabic() -> anyhow::Result<()> {
    let primary = start_mock().await;
    let fallback = start_mock().await;
    let port = start_gateway(primary.uri(), fallback.uri()).await;

    let resp = post_stream(
        port,
        serde_json::json!({ "text": "مرحبا بالعالم", "voice": "agent-default" }),
    )
    .await?;

    assert_eq!(resp.status(), 202);
    let body = resp.bytes().await?;
    assert_eq!(body.as_ref(), test_audio().as_slice());

    let primary_reqs = primary.received_requests().await.expect("primary requests");
    assert!(
        primary_reqs.is_empty(),
        "primary should not be hit for Arabic"
    );

    let fallback_reqs = fallback
        .received_requests()
        .await
        .expect("fallback requests");
    assert_eq!(fallback_reqs.len(), 1);

    let payload: serde_json::Value = serde_json::from_slice(&fallback_reqs[0].body)?;
    assert_eq!(
        payload["voice"], "chatterbox-neutral",
        "fallback preset voice mismatch"
    );
    assert_eq!(payload["language"], "ar", "detected language mismatch");

    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 3 — hard error: unsupported language
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hard_error_unsupported_language() -> anyhow::Result<()> {
    let primary = start_mock().await;
    let fallback = start_mock().await;
    let port = start_gateway(primary.uri(), fallback.uri()).await;

    let resp = post_stream(
        port,
        serde_json::json!({ "text": "some text", "language": "xx", "voice": "agent-default" }),
    )
    .await?;

    assert_eq!(resp.status(), 400, "expected 400, got {}", resp.status());

    let body: serde_json::Value = resp.json().await?;
    assert!(
        body["error"]
            .as_str()
            .expect("error string")
            .contains("language not supported"),
        "error body must mention unsupported language"
    );

    let primary_reqs = primary.received_requests().await.expect("primary requests");
    let fallback_reqs = fallback
        .received_requests()
        .await
        .expect("fallback requests");
    assert!(
        primary_reqs.is_empty(),
        "primary must not be hit on hard error"
    );
    assert!(
        fallback_reqs.is_empty(),
        "fallback must not be hit on hard error"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 4 — language override wins over detection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn language_override_wins_over_detection() -> anyhow::Result<()> {
    let primary = start_mock().await;
    let fallback = start_mock().await;
    let port = start_gateway(primary.uri(), fallback.uri()).await;

    // English text, but `language: "ar"` forces the fallback tier.
    let resp = post_stream(
        port,
        serde_json::json!({
            "text": "Hello, how are you today?",
            "language": "ar",
            "voice": "agent-default"
        }),
    )
    .await?;

    assert_eq!(resp.status(), 202);
    let body = resp.bytes().await?;
    assert_eq!(body.as_ref(), test_audio().as_slice());

    let primary_reqs = primary.received_requests().await.expect("primary requests");
    assert!(primary_reqs.is_empty(), "override must skip primary");

    let fallback_reqs = fallback
        .received_requests()
        .await
        .expect("fallback requests");
    assert_eq!(fallback_reqs.len(), 1, "override must route to fallback");

    let payload: serde_json::Value = serde_json::from_slice(&fallback_reqs[0].body)?;
    assert_eq!(
        payload["language"], "ar",
        "override language must reach the model"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 5 — cancellation mid-stream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancellation_mid_stream() -> anyhow::Result<()> {
    let slow_uri = format!("http://{}", slow_upstream().await);
    // English text routes to primary; point both tiers at the slow server.
    let port = start_gateway(slow_uri.clone(), slow_uri.clone()).await;

    let client = reqwest::Client::new();
    let start = Instant::now();

    let resp = client
        .post(format!("http://127.0.0.1:{port}/v1/tts/stream"))
        .json(&serde_json::json!({
            "text": "Hello, how are you today?",
            "voice": "agent-default"
        }))
        .send()
        .await?;

    assert_eq!(resp.status(), 202, "expected 202, got {}", resp.status());
    let request_id = resp
        .headers()
        .get("x-tts-request-id")
        .expect("x-tts-request-id header")
        .to_str()
        .expect("header is ascii")
        .to_string();

    // Let a chunk or two flow, then cancel mid-stream.
    tokio::time::sleep(Duration::from_millis(150)).await;

    let cancel = client
        .post(format!(
            "http://127.0.0.1:{port}/v1/tts/stream/{request_id}/cancel"
        ))
        .send()
        .await?;
    assert_eq!(
        cancel.status(),
        200,
        "expected 200, got {}",
        cancel.status()
    );
    let cancel_body: serde_json::Value = cancel.json().await?;
    assert_eq!(cancel_body["status"], "cancelled");

    // Consume the original body: it must terminate early.
    let body = resp.bytes().await?;
    let elapsed = start.elapsed();

    let full_len = SLOW_CHUNKS * SLOW_CHUNK_BYTES.len();
    assert!(
        body.len() < full_len,
        "stream not terminated early: got {} bytes, expected fewer than {full_len}",
        body.len()
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "cancellation did not stop delivery promptly: {elapsed:?}"
    );

    // Cancelling an unknown id must 404.
    let unknown = client
        .post(format!(
            "http://127.0.0.1:{port}/v1/tts/stream/does-not-exist/cancel"
        ))
        .send()
        .await?;
    assert_eq!(unknown.status(), 404, "unknown cancel id should 404");

    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 6 — voice cloning rejected at the boundary
// ---------------------------------------------------------------------------

#[tokio::test]
async fn voice_cloning_rejected_at_boundary() -> anyhow::Result<()> {
    let primary = start_mock().await;
    let fallback = start_mock().await;
    let port = start_gateway(primary.uri(), fallback.uri()).await;

    let resp = post_stream(
        port,
        serde_json::json!({
            "text": "hi",
            "voice": "agent-default",
            "reference_audio": "base64"
        }),
    )
    .await?;

    assert!(
        resp.status().is_client_error(),
        "expected 4xx, got {}",
        resp.status()
    );

    // The unknown field is rejected at the boundary; no model is ever called.
    let primary_reqs = primary.received_requests().await.expect("primary requests");
    let fallback_reqs = fallback
        .received_requests()
        .await
        .expect("fallback requests");
    assert!(primary_reqs.is_empty(), "primary must not be hit");
    assert!(fallback_reqs.is_empty(), "fallback must not be hit");

    Ok(())
}

// ---------------------------------------------------------------------------
// Scenario 7 — conversation-attached (deferred to Phase 21)
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "end-to-end conversation client-stream deferred to Phase 21; framing unit-tested in tts-gateway/src/conversation.rs"]
async fn conversation_attached_deferred() -> anyhow::Result<()> {
    let primary = start_mock().await;
    let fallback = start_mock().await;
    let port = start_gateway(primary.uri(), fallback.uri()).await;

    // With `AppState.redis = None`, conversation-attached delivery is
    // unavailable and must return 503 rather than attempting a Redis write.
    let resp = post_stream(
        port,
        serde_json::json!({
            "text": "Hello, how are you today?",
            "voice": "agent-default",
            "conversation_id": "conv-test-1"
        }),
    )
    .await?;

    assert_eq!(resp.status(), 503, "expected 503, got {}", resp.status());
    let body: serde_json::Value = resp.json().await?;
    assert!(
        body["error"]
            .as_str()
            .expect("error string")
            .contains("conversation delivery unavailable")
    );

    Ok(())
}
