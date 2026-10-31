//! End-to-end lifecycle test for the live gateway: session creation, metadata,
//! WebSocket chunk ingestion with reordering/dedup, recording to the shared
//! volume, and the disconnect-triggered close transition.
//!
//! Runs the live gateway **in-process** (lib, not the binary) against the local
//! Redis at `redis://127.0.0.1:6379/`.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use live_gateway::config::{LiveConfig, LiveGatewayConfig};
use live_gateway::{AppState, build_state, create_router};

/// Client-side WebSocket stream type.
type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// An in-process live gateway instance plus its tempdir shared volume.
struct TestServer {
    /// `host:port` of the bound listener.
    addr: String,
    /// Tempdir backing the shared volume (kept alive for the test).
    dir: tempfile::TempDir,
    /// Shared app state (kept alive for the test).
    _state: Arc<AppState>,
}

impl TestServer {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

fn set_auth_secret() {
    use std::sync::Once;
    static SET_SECRET: Once = Once::new();
    SET_SECRET.call_once(|| {
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var(
                "SAP_AUTH_SECRET",
                "e2e-live-gateway-secret-0123456789abcdef012345",
            );
        }
    });
}

async fn setup() -> TestServer {
    set_auth_secret();
    let dir = tempfile::tempdir().unwrap();
    let config = LiveGatewayConfig {
        port: 0,
        redis_url: "redis://127.0.0.1:6379/".to_string(),
        shared_volume_root: dir.path().to_string_lossy().to_string(),
        live: LiveConfig::default(),
        allow_private_webhook_urls: true,
        usage_limits: sap_core::usage::UsageLimits::default(),
    };
    let client = redis::Client::open(config.redis_url.as_str()).unwrap();
    let state = build_state(config, &client, None).await.unwrap();
    let app = create_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    TestServer {
        addr,
        dir,
        _state: state,
    }
}

/// Build a single framed chunk (9-byte header + payload).
fn build_chunk_frame(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

fn recording_path(dir: &tempfile::TempDir, session_id: &str) -> std::path::PathBuf {
    dir.path()
        .join("live")
        .join(session_id)
        .join("0")
        .join("0.raw")
}

async fn next_ack(ws: &mut Ws) -> Option<u32> {
    loop {
        let msg = match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            _ => return None,
        };
        if let Message::Text(text) = msg {
            let value: serde_json::Value = serde_json::from_str(&text).ok()?;
            let kind = value.get("type").and_then(|t| t.as_str());
            if matches!(kind, Some("ack" | "stream_ack")) {
                return value
                    .get("watermark")
                    .and_then(|w| w.as_u64())
                    .map(|w| w as u32);
            }
        }
    }
}

/// Drain ack watermarks until `target` is reached, returning what was seen.
async fn drain_until(ws: &mut Ws, target: u32) -> Vec<u32> {
    let mut watermarks = Vec::new();
    for _ in 0..50 {
        match next_ack(ws).await {
            Some(w) => {
                watermarks.push(w);
                if w >= target {
                    break;
                }
            }
            None => break,
        }
    }
    watermarks
}

async fn create_session(base_url: &str) -> (String, String) {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base_url}/v1/live-sessions"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let body: serde_json::Value = resp.json().await.unwrap();
    let session_id = body["session_id"].as_str().unwrap().to_string();
    let access_token = body["access_token"].as_str().unwrap().to_string();
    assert!(!session_id.is_empty());
    assert!(!access_token.is_empty());
    (session_id, access_token)
}

async fn connect_stream(addr: &str, session_id: &str, token: &str) -> Ws {
    let url = format!("ws://{addr}/v1/live-sessions/{session_id}/stream?access_token={token}");
    let (ws, _resp) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws
}

#[tokio::test]
async fn full_session_lifecycle() {
    let server = setup().await;
    let base_url = server.base_url();
    let client = reqwest::Client::new();

    // 1. Create a session.
    let (session1, token1) = create_session(&base_url).await;

    // 2. Metadata for the session is open.
    let resp = client
        .get(format!("{base_url}/v1/live-sessions/{session1}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let meta: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(meta["state"].as_str().unwrap(), "open");

    // 3. Nonexistent session → 404.
    let resp = client
        .get(format!(
            "{base_url}/v1/live-sessions/{}",
            uuid::Uuid::new_v4()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // 4. Connect the WebSocket; expect the initial ack watermark 0.
    let mut ws1 = connect_stream(&server.addr, &session1, &token1).await;
    let first = next_ack(&mut ws1).await.expect("initial ack");
    assert_eq!(first, 0);

    // 5. Ten in-order chunks advance the watermark monotonically to 10.
    for i in 0..10u32 {
        let frame = build_chunk_frame(i, FLAG_AUDIO_CHUNK, &[i as u8; 100]);
        ws1.send(Message::Binary(frame)).await.unwrap();
    }
    let watermarks = drain_until(&mut ws1, 10).await;
    assert_eq!(
        watermarks.last(),
        Some(&10),
        "watermark reached 10: {watermarks:?}"
    );
    assert!(
        watermarks.windows(2).all(|w| w[0] < w[1]),
        "watermarks monotonic: {watermarks:?}"
    );

    // 8. End-of-stream then close the WebSocket.
    ws1.send(Message::Binary(build_chunk_frame(
        10,
        FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM,
        &[],
    )))
    .await
    .unwrap();
    let _ = drain_until(&mut ws1, 11).await;
    ws1.send(Message::Close(None)).await.unwrap();
    drop(ws1);

    // 9. Poll until the disconnect-triggered transition lands.
    let mut closed = false;
    for _ in 0..40 {
        let resp = client
            .get(format!("{base_url}/v1/live-sessions/{session1}"))
            .send()
            .await
            .unwrap();
        let meta: serde_json::Value = resp.json().await.unwrap();
        if meta["state"].as_str() == Some("closed") {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(closed, "session did not transition to closed");

    // 6. Shuffled chunks on a fresh session reorder to seq order on disk.
    let (session2, token2) = create_session(&base_url).await;
    let mut ws2 = connect_stream(&server.addr, &session2, &token2).await;
    assert_eq!(next_ack(&mut ws2).await, Some(0));
    for seq in [5u32, 2, 8, 0, 3, 7, 1, 9, 4, 6] {
        let frame = build_chunk_frame(seq, FLAG_AUDIO_CHUNK, &[seq as u8; 100]);
        ws2.send(Message::Binary(frame)).await.unwrap();
    }
    ws2.send(Message::Binary(build_chunk_frame(
        10,
        FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM,
        &[],
    )))
    .await
    .unwrap();
    let watermarks2 = drain_until(&mut ws2, 11).await;
    assert!(
        watermarks2.iter().any(|&w| w >= 11),
        "final watermark reached: {watermarks2:?}"
    );
    let content = tokio::fs::read(recording_path(&server.dir, &session2))
        .await
        .unwrap();
    let mut expected = Vec::new();
    for i in 0..10u8 {
        expected.extend_from_slice(&[i; 100]);
    }
    assert_eq!(content, expected, "shuffled chunks reordered correctly");
    ws2.send(Message::Close(None)).await.unwrap();
    drop(ws2);

    // 7. Duplicate chunks are recorded exactly once.
    let (session3, token3) = create_session(&base_url).await;
    let mut ws3 = connect_stream(&server.addr, &session3, &token3).await;
    assert_eq!(next_ack(&mut ws3).await, Some(0));
    for seq in [0u32, 1, 1, 2, 2, 3, 4] {
        let frame = build_chunk_frame(seq, FLAG_AUDIO_CHUNK, &[seq as u8; 100]);
        ws3.send(Message::Binary(frame)).await.unwrap();
    }
    ws3.send(Message::Binary(build_chunk_frame(
        5,
        FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM,
        &[],
    )))
    .await
    .unwrap();
    let _ = drain_until(&mut ws3, 6).await;
    let content = tokio::fs::read(recording_path(&server.dir, &session3))
        .await
        .unwrap();
    let mut expected = Vec::new();
    for i in 0..5u8 {
        expected.extend_from_slice(&[i; 100]);
    }
    assert_eq!(content, expected, "duplicates recorded exactly once");
    ws3.send(Message::Close(None)).await.unwrap();
    drop(ws3);
}

#[tokio::test]
async fn invalid_token_rejected() {
    let server = setup().await;
    let url = format!(
        "ws://{}/v1/live-sessions/{}/stream?access_token=invalid",
        server.addr,
        uuid::Uuid::new_v4()
    );
    let result = tokio_tungstenite::connect_async(url).await;
    assert!(
        result.is_err(),
        "invalid token must be rejected (401) with no upgrade"
    );
}
