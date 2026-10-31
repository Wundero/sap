//! End-to-end test suite for the voice-agent gateway (Phase 21 T8).
//!
//! Runs the real `voice-agent-gateway` in-process against a mock live-gateway
//! (HTTP + WebSocket) and a mock TTS cancel endpoint, with real Redis at
//! `redis://127.0.0.1:6379/`. Live transcript events are driven deterministically
//! through a script channel into the mock live-gateway's WebSocket.
//!
//! Run with `cargo test --test voice_agent -- --test-threads=1`.

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use sap_auth::config::AuthConfig;
use sap_live_core::chunk::FLAG_AUDIO_CHUNK;
use sap_live_core::events::LiveEvent;
use tokio::net::TcpStream;
use tokio::sync::RwLock;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as TtMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use voice_agent_gateway::config::VoiceAgentConfig;
use voice_agent_gateway::dual::ConversationHub;
use voice_agent_gateway::routes::{AppState, create_router};
use voice_agent_gateway::state::ConversationStore;

/// Client-side WebSocket stream type.
type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Short timeout for negative assertions (nothing expected).
const SHORT: Duration = Duration::from_millis(300);
/// Long timeout for positive assertions.
const LONG: Duration = Duration::from_secs(2);
/// Speech samples to feed the barge-in VAD (200 ms @ 16 kHz).
const SPEECH_SAMPLES: usize = 3200;

// ---------------------------------------------------------------------------
// Mock services
// ---------------------------------------------------------------------------

/// State shared by the mock live-gateway.
#[derive(Clone)]
struct MockLiveState {
    /// Bodies of `POST /v1/live-sessions` requests, in order.
    created: Arc<Mutex<Vec<serde_json::Value>>>,
    /// Session ids passed to `submit-for-processing`.
    submitted: Arc<Mutex<Vec<String>>>,
    /// Session ids whose stream handler observed the bridge disconnect.
    streams_closed: Arc<Mutex<Vec<String>>>,
    /// Scripted live events for the next stream to consume.
    script: Arc<Mutex<Option<mpsc::UnboundedReceiver<LiveEvent>>>>,
}

/// State shared by the mock TTS cancel endpoint.
#[derive(Clone)]
struct MockTtsState {
    /// `tts_request_id`s that were cancelled.
    cancelled: Arc<Mutex<Vec<String>>>,
}

/// `POST /v1/live-sessions` — record the body and return a fresh session.
async fn mock_live_create(
    State(state): State<MockLiveState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    state.created.lock().unwrap().push(body);
    let session_id = uuid::Uuid::new_v4().to_string();
    let access_token = format!("live-token-{}", uuid::Uuid::new_v4());
    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "session_id": session_id,
            "access_token": access_token,
            "access_token_expires_at": "2099-01-01T00:00:00Z",
            "refresh_token": "sap_rt_v1.0123456789abcdef0123456789abcdef",
            "refresh_token_expires_at": "2099-01-01T00:00:00Z",
        })),
    )
        .into_response()
}

/// `GET /v1/live-sessions/:session_id/stream` — forward scripted events, drain inbound.
async fn mock_live_stream(
    ws: WebSocketUpgrade,
    Path(session_id): Path<uuid::Uuid>,
    State(state): State<MockLiveState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| async move {
        let (mut sink, mut stream) = socket.split();
        let mut script = state.script.lock().unwrap().take();
        loop {
            tokio::select! {
                event = next_script(&mut script) => {
                    let Some(event) = event else { break };
                    let Ok(json) = serde_json::to_string(&event) else { continue };
                    if sink.send(Message::Text(json)).await.is_err() {
                        break;
                    }
                }
                inbound = stream.next() => {
                    match inbound {
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => break,
                    }
                }
            }
        }
        state
            .streams_closed
            .lock()
            .unwrap()
            .push(session_id.to_string());
    })
}

/// Receive the next scripted event, or pend forever if no script is attached.
async fn next_script(script: &mut Option<mpsc::UnboundedReceiver<LiveEvent>>) -> Option<LiveEvent> {
    match script.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// `POST /v1/live-sessions/:session_id/submit-for-processing`.
async fn mock_live_submit(
    State(state): State<MockLiveState>,
    Path(session_id): Path<uuid::Uuid>,
) -> impl IntoResponse {
    state.submitted.lock().unwrap().push(session_id.to_string());
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "job_id": "job-1", "status": "queued_immediate" })),
    )
        .into_response()
}

/// `POST /v1/tts/stream/:tts_request_id/cancel` — record the cancel.
async fn mock_tts_cancel(
    State(state): State<MockTtsState>,
    Path(tts_request_id): Path<String>,
) -> impl IntoResponse {
    state.cancelled.lock().unwrap().push(tts_request_id);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "cancelled" })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A running in-process voice-agent gateway plus its mocks.
struct Harness {
    /// `voice-agent-gateway` port.
    voice_port: u16,
    /// Mock live-gateway port.
    live_port: u16,
    /// Mock live-gateway state.
    live: MockLiveState,
    /// Mock TTS state.
    tts: MockTtsState,
    /// Drives scripted live events into the mock live-gateway's stream.
    script_tx: mpsc::UnboundedSender<LiveEvent>,
    /// Redis connection for direct record inspection.
    redis: redis::aio::ConnectionManager,
    /// Keeps the app state alive for the test duration.
    _state: Arc<AppState>,
}

async fn setup() -> Harness {
    let redis_client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
    let conn = redis_client.get_connection_manager().await.unwrap();

    let tts = MockTtsState {
        cancelled: Arc::new(Mutex::new(Vec::new())),
    };
    let tts_app = Router::new()
        .route(
            "/v1/tts/stream/:tts_request_id/cancel",
            post(mock_tts_cancel),
        )
        .with_state(tts.clone());
    let tts_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tts_port = tts_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(tts_listener, tts_app).await.ok();
    });

    let live = MockLiveState {
        created: Arc::new(Mutex::new(Vec::new())),
        submitted: Arc::new(Mutex::new(Vec::new())),
        streams_closed: Arc::new(Mutex::new(Vec::new())),
        script: Arc::new(Mutex::new(None)),
    };
    let live_app = Router::new()
        .route("/v1/live-sessions", post(mock_live_create))
        .route(
            "/v1/live-sessions/:session_id/stream",
            get(mock_live_stream),
        )
        .route(
            "/v1/live-sessions/:session_id/submit-for-processing",
            post(mock_live_submit),
        )
        .with_state(live.clone());
    let live_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live_port = live_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(live_listener, live_app).await.ok();
    });

    let voice_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let voice_port = voice_listener.local_addr().unwrap().port();
    let config = VoiceAgentConfig {
        port: voice_port,
        redis_url: "redis://127.0.0.1:6379/".to_string(),
        live_gateway_url: format!("http://127.0.0.1:{live_port}"),
        tts_gateway_url: format!("http://127.0.0.1:{tts_port}"),
        public_base_url: format!("ws://127.0.0.1:{voice_port}"),
        default_wake_phrase_tolerance: 0.3,
        default_end_of_thought_silence_seconds: 8.0,
        barge_in_auto_cancel_default: true,
    };
    let state = Arc::new(AppState {
        config,
        redis: conn.clone(),
        http: reqwest::Client::new(),
        auth_config: Arc::new(AuthConfig::new(vec![7u8; 32], 7200, 86400).unwrap()),
        sessions: ConversationStore::new(conn.clone()),
        hub: Arc::new(ConversationHub::new()),
        runtimes: Arc::new(RwLock::new(HashMap::new())),
        next_client_id: AtomicU64::new(1),
        usage_recorder: None,
    });
    let app = create_router(state.clone());
    tokio::spawn(async move {
        axum::serve(voice_listener, app).await.ok();
    });

    let (script_tx, script_rx) = mpsc::unbounded_channel();
    *live.script.lock().unwrap() = Some(script_rx);

    tokio::time::sleep(Duration::from_millis(100)).await;

    Harness {
        voice_port,
        live_port,
        live,
        tts,
        script_tx,
        redis: conn,
        _state: state,
    }
}

// ---------------------------------------------------------------------------
// WS client helpers
// ---------------------------------------------------------------------------

async fn connect(port: u16, path: &str, token: &str) -> Ws {
    let url = format!("ws://127.0.0.1:{port}{path}?access_token={token}");
    tokio_tungstenite::connect_async(url).await.unwrap().0
}

async fn send_binary(ws: &mut Ws, bytes: Vec<u8>) {
    ws.send(TtMessage::Binary(bytes)).await.unwrap();
}

async fn send_json(ws: &mut Ws, value: serde_json::Value) {
    ws.send(TtMessage::Text(value.to_string())).await.unwrap();
}

fn type_is(value: &serde_json::Value, kind: &str) -> bool {
    value.get("type").and_then(|t| t.as_str()) == Some(kind)
}

async fn recv_json_until(
    ws: &mut Ws,
    predicate: impl Fn(&serde_json::Value) -> bool,
    timeout: Duration,
) -> Option<serde_json::Value> {
    tokio::time::timeout(timeout, async {
        while let Some(Ok(msg)) = ws.next().await {
            if let TtMessage::Text(text) = msg
                && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                && predicate(&value)
            {
                return Some(value);
            }
        }
        None
    })
    .await
    .unwrap_or(None)
}

async fn recv_json_matching(
    ws: &mut Ws,
    kind: &str,
    timeout: Duration,
) -> Option<serde_json::Value> {
    recv_json_until(ws, |value| type_is(value, kind), timeout).await
}

async fn wait_for(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn create_conversation(port: u16, body: serde_json::Value) -> (String, String, String) {
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/conversations"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let value: serde_json::Value = resp.json().await.unwrap();
    let id = value["conversation_id"].as_str().unwrap().to_string();
    let access_token = value["access_token"].as_str().unwrap().to_string();
    let session_id = value["session_id"].as_str().unwrap().to_string();
    (id, access_token, session_id)
}

// ---------------------------------------------------------------------------
// Chunk frame + speech PCM helpers
// ---------------------------------------------------------------------------

fn build_chunk_frame(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

fn speech_wave(samples: usize) -> Vec<f32> {
    const SAMPLE_RATE: usize = 16_000;
    (0..samples)
        .map(|index| {
            let position = index as f32;
            let phase = (240.0 * position / SAMPLE_RATE as f32) % 1.0;
            0.5 * (2.0 * phase - 1.0)
        })
        .collect()
}

fn f32_to_i16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn speech_chunk_frame() -> Vec<u8> {
    let pcm = f32_to_i16_le(&speech_wave(SPEECH_SAMPLES));
    build_chunk_frame(0, FLAG_AUDIO_CHUNK, &pcm)
}

// ---------------------------------------------------------------------------
// LiveEvent script helpers
// ---------------------------------------------------------------------------

fn partial_text(text: &str) -> LiveEvent {
    LiveEvent::PartialText {
        stream_id: "0".to_string(),
        channel: 0,
        text: text.to_string(),
        ts: 0.0,
        word_refs: None,
    }
}

fn final_text(text: &str) -> LiveEvent {
    LiveEvent::FinalText {
        stream_id: "0".to_string(),
        channel: 0,
        text: text.to_string(),
        ts: 0.0,
        word_refs: None,
    }
}

fn turn_start() -> LiveEvent {
    LiveEvent::TurnStart {
        stream_id: "0".to_string(),
        channel: 0,
        language: Some("en".to_string()),
        confidence: Some(0.9),
        ts: 0.0,
    }
}

fn turn_end() -> LiveEvent {
    LiveEvent::TurnEnd {
        stream_id: "0".to_string(),
        channel: 0,
        ts: 0.0,
    }
}

#[tokio::test]
async fn wake_gated_flow() {
    let h = setup().await;
    let (id, token, _session_id) = create_conversation(
        h.voice_port,
        serde_json::json!({ "wake_phrases": ["hey sap"] }),
    )
    .await;

    let mut client = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/client-stream"),
        &token,
    )
    .await;
    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    h.script_tx.send(partial_text("hello there")).unwrap();
    assert!(
        recv_json_matching(&mut client, "partial_text", SHORT)
            .await
            .is_none()
    );
    assert!(
        recv_json_matching(&mut admin, "partial_text", SHORT)
            .await
            .is_none()
    );
    assert!(
        recv_json_matching(&mut admin, "wake_detected", SHORT)
            .await
            .is_none()
    );

    h.script_tx.send(partial_text("hey saap")).unwrap();
    let client_wake = recv_json_matching(&mut client, "wake_detected", LONG)
        .await
        .unwrap();
    assert_eq!(client_wake["matched_phrase"], "hey sap");
    let admin_wake = recv_json_matching(&mut admin, "wake_detected", LONG)
        .await
        .unwrap();
    assert_eq!(admin_wake["matched_phrase"], "hey sap");

    h.script_tx.send(final_text("hey sap, what's up")).unwrap();
    let client_final = recv_json_matching(&mut client, "final_text", LONG)
        .await
        .unwrap();
    assert_eq!(client_final["text"], "hey sap, what's up");
    let admin_final = recv_json_matching(&mut admin, "final_text", LONG)
        .await
        .unwrap();
    assert_eq!(admin_final["text"], "hey sap, what's up");
}

#[tokio::test]
async fn no_wake_phrases_starts_active() {
    let h = setup().await;
    let (id, token, _session_id) =
        create_conversation(h.voice_port, serde_json::json!({ "num_speakers": 2 })).await;

    let created = h.live.created.lock().unwrap().clone();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["num_speakers"], serde_json::json!(2));
    assert!(!created[0].as_object().unwrap().contains_key("wake_phrases"));

    let mut client = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/client-stream"),
        &token,
    )
    .await;
    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    h.script_tx.send(partial_text("just talking")).unwrap();
    let client_val = recv_json_matching(&mut client, "partial_text", LONG)
        .await
        .unwrap();
    assert_eq!(client_val["text"], "just talking");
    let admin_val = recv_json_matching(&mut admin, "partial_text", LONG)
        .await
        .unwrap();
    assert_eq!(admin_val["text"], "just talking");
    assert!(
        recv_json_matching(&mut admin, "wake_detected", SHORT)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn dual_delivery_identical_and_admin_only() {
    let h = setup().await;
    let (id, token, _session_id) = create_conversation(
        h.voice_port,
        serde_json::json!({
            "end_of_thought_mode": "signal_only",
            "end_of_thought_silence_threshold_seconds": 0.4
        }),
    )
    .await;

    let mut client = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/client-stream"),
        &token,
    )
    .await;
    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    h.script_tx.send(turn_start()).unwrap();
    h.script_tx.send(partial_text("hello")).unwrap();
    h.script_tx.send(turn_end()).unwrap();

    let client_start = recv_json_matching(&mut client, "turn_start", LONG)
        .await
        .unwrap();
    let admin_start = recv_json_matching(&mut admin, "turn_start", LONG)
        .await
        .unwrap();
    assert_eq!(client_start, admin_start);

    let client_partial = recv_json_matching(&mut client, "partial_text", LONG)
        .await
        .unwrap();
    let admin_partial = recv_json_matching(&mut admin, "partial_text", LONG)
        .await
        .unwrap();
    assert_eq!(client_partial, admin_partial);

    let client_end = recv_json_matching(&mut client, "turn_end", LONG)
        .await
        .unwrap();
    let admin_end = recv_json_matching(&mut admin, "turn_end", LONG)
        .await
        .unwrap();
    assert_eq!(client_end, admin_end);

    let admin_eot = recv_json_matching(&mut admin, "end_of_thought", LONG)
        .await
        .unwrap();
    assert_eq!(admin_eot["type"], "end_of_thought");
    assert!(
        recv_json_matching(&mut client, "end_of_thought", SHORT)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn barge_in_triggers_tts_cancel() {
    let h = setup().await;
    let (id, token, _session_id) = create_conversation(h.voice_port, serde_json::json!({})).await;

    let mut client = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/client-stream"),
        &token,
    )
    .await;
    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    send_json(
        &mut admin,
        serde_json::json!({ "type": "agent_audio_started", "tts_request_id": "req-1" }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    send_binary(&mut client, speech_chunk_frame()).await;

    let admin_barge = recv_json_matching(&mut admin, "barge_in", LONG)
        .await
        .unwrap();
    assert_eq!(admin_barge["type"], "barge_in");
    assert!(
        recv_json_matching(&mut client, "barge_in", SHORT)
            .await
            .is_none()
    );

    let cancelled = h.tts.cancelled.lock().unwrap().clone();
    assert_eq!(cancelled, vec!["req-1".to_string()]);
}

#[tokio::test]
async fn turn_end_is_turn_taking_signal() {
    let h = setup().await;
    let (id, token, _session_id) = create_conversation(h.voice_port, serde_json::json!({})).await;

    let mut client = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/client-stream"),
        &token,
    )
    .await;
    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    h.script_tx.send(turn_end()).unwrap();
    let admin_end = recv_json_matching(&mut admin, "turn_end", LONG)
        .await
        .unwrap();
    assert_eq!(admin_end["type"], "turn_end");
    let client_end = recv_json_matching(&mut client, "turn_end", LONG)
        .await
        .unwrap();
    assert_eq!(client_end["type"], "turn_end");
}

#[tokio::test]
async fn end_of_thought_signal_only_keeps_active() {
    let h = setup().await;
    let (id, token, _session_id) = create_conversation(
        h.voice_port,
        serde_json::json!({
            "end_of_thought_mode": "signal_only",
            "end_of_thought_silence_threshold_seconds": 0.4
        }),
    )
    .await;

    let mut client = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/client-stream"),
        &token,
    )
    .await;
    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    h.script_tx.send(turn_start()).unwrap();
    h.script_tx.send(turn_end()).unwrap();
    let admin_end = recv_json_matching(&mut admin, "turn_end", LONG)
        .await
        .unwrap();
    assert_eq!(admin_end["type"], "turn_end");

    let admin_eot = recv_json_matching(&mut admin, "end_of_thought", LONG)
        .await
        .unwrap();
    assert_eq!(admin_eot["type"], "end_of_thought");

    h.script_tx.send(partial_text("still active")).unwrap();
    let client = recv_json_matching(&mut client, "partial_text", LONG)
        .await
        .unwrap();
    assert_eq!(client["text"], "still active");

    let resp = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{}/v1/conversations/{id}/stop",
            h.voice_port
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn end_of_thought_auto_stop() {
    let h = setup().await;
    let (id, token, session_id) = create_conversation(
        h.voice_port,
        serde_json::json!({
            "end_of_thought_mode": "auto_stop",
            "end_of_thought_silence_threshold_seconds": 0.4
        }),
    )
    .await;

    let mut admin = connect(
        h.voice_port,
        &format!("/v1/conversations/{id}/admin-stream"),
        &token,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    h.script_tx.send(turn_start()).unwrap();
    h.script_tx.send(turn_end()).unwrap();

    let admin_stopped = recv_json_matching(&mut admin, "stopped", LONG)
        .await
        .unwrap();
    assert_eq!(admin_stopped["type"], "stopped");

    let closed = wait_for(
        || h.live.streams_closed.lock().unwrap().contains(&session_id),
        LONG,
    )
    .await;
    assert!(closed, "mock live stream did not close after auto-stop");
}

#[tokio::test]
async fn stop_api_and_submittable_session() {
    let h = setup().await;
    let (id, token, _session_id) = create_conversation(h.voice_port, serde_json::json!({})).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "http://127.0.0.1:{}/v1/conversations/{id}/stop",
            h.voice_port
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = client
        .post(format!(
            "http://127.0.0.1:{}/v1/conversations/{id}/stop",
            h.voice_port
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    use redis::AsyncCommands;
    let mut conn = h.redis.clone();
    let json: String = conn
        .hget(format!("conversation:{id}"), "record")
        .await
        .unwrap();
    let record: serde_json::Value = serde_json::from_str(&json).unwrap();
    let session_id = record["session_id"].as_str().unwrap().to_string();
    let session_access_token = record["session_access_token"].as_str().unwrap().to_string();

    let resp = client
        .post(format!(
            "http://127.0.0.1:{}/v1/live-sessions/{session_id}/submit-for-processing",
            h.live_port
        ))
        .bearer_auth(&session_access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    assert!(h.live.submitted.lock().unwrap().contains(&session_id));
}
