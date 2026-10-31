//! Live ASR turn-pipeline integration test.
//!
//! Runs the live gateway in-process against local Redis and a mock ASR model
//! WebSocket server. Exercises the full turn lifecycle: VAD turn detection →
//! (LID off) → fallback routing → audio forwarding → partial/final relay →
//! `turn_end`. Does not require sherpa-onnx or Docker.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, parse_frame};
use sap_live_core::events::LiveEvent;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use live_gateway::config::{LiveConfig, LiveGatewayConfig};
use live_gateway::{AppState, build_state, create_router};

const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 1_600; // 100 ms
const SPEECH_CHUNKS: u32 = 20; // 2 s
const SILENCE_CHUNKS: u32 = 10; // 1 s (turn ends after 800 ms)

fn set_auth_secret() {
    use std::sync::Once;
    static SET_SECRET: Once = Once::new();
    SET_SECRET.call_once(|| {
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var(
                "SAP_AUTH_SECRET",
                "live-asr-integration-secret-0123456789abcdef01",
            );
        }
    });
}

/// 240 Hz sawtooth that the VAD reliably classifies as speech.
fn speech_samples(count: usize) -> Vec<f32> {
    (0..count)
        .map(|i| {
            let phase = (240.0 * i as f32 / SAMPLE_RATE as f32) % 1.0;
            0.5 * (2.0 * phase - 1.0)
        })
        .collect()
}

fn silence_samples(count: usize) -> Vec<f32> {
    vec![0.0; count]
}

fn to_i16_le(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|s| ((s * 32_767.0) as i16).to_le_bytes())
        .collect()
}

fn build_chunk_frame(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

/// Mock ASR model: emits an accumulating `partial_text` per audio frame and a
/// `final_text` on end-of-stream, then closes.
async fn spawn_mock_model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Ok(mut ws) = accept_async(stream).await else {
                    return;
                };
                let mut words = 0u32;
                let mut buf = Vec::new();
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        Message::Binary(data) => {
                            buf.extend_from_slice(&data);
                            while let Ok((frame, consumed)) = parse_frame(&buf) {
                                buf.drain(..consumed);
                                if frame.is_audio() {
                                    words += 1;
                                    let event = LiveEvent::PartialText {
                                        stream_id: String::new(),
                                        channel: 0,
                                        text: format!("word-{words}"),
                                        ts: 0.0,
                                        word_refs: None,
                                    };
                                    let json = serde_json::to_string(&event).unwrap();
                                    if ws.send(Message::Text(json)).await.is_err() {
                                        return;
                                    }
                                }
                                if frame.is_end_of_stream() {
                                    let event = LiveEvent::FinalText {
                                        stream_id: String::new(),
                                        channel: 0,
                                        text: format!("word-{words} final"),
                                        ts: 0.0,
                                        word_refs: None,
                                    };
                                    let json = serde_json::to_string(&event).unwrap();
                                    let _ = ws.send(Message::Text(json)).await;
                                    let _ = ws.close(None).await;
                                    return;
                                }
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });
    format!("ws://{addr}")
}

struct TestServer {
    addr: String,
    _dir: tempfile::TempDir,
    _state: Arc<AppState>,
}

impl TestServer {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

async fn setup(fallback_url: String) -> TestServer {
    set_auth_secret();
    let dir = tempfile::tempdir().unwrap();
    let config = LiveGatewayConfig {
        port: 0,
        redis_url: "redis://127.0.0.1:6379/".to_string(),
        shared_volume_root: dir.path().to_string_lossy().to_string(),
        live: LiveConfig {
            model_router: live_gateway::model_router::ModelRouterConfig {
                fallback_url,
                ..Default::default()
            },
            ..Default::default()
        },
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
        _dir: dir,
        _state: state,
    }
}

/// Events collected from the client WebSocket (acks ignored).
#[derive(Debug, Default)]
struct Collected {
    turn_starts: Vec<LiveEvent>,
    partials: Vec<String>,
    finals: Vec<String>,
    turn_ends: u32,
}

async fn collect_events(
    ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Collected {
    let mut collected = Collected::default();
    loop {
        let msg = match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            _ => break,
        };
        let Message::Text(text) = msg else {
            break;
        };
        let Ok(event) = serde_json::from_str::<LiveEvent>(&text) else {
            continue;
        };
        match event {
            LiveEvent::TurnStart { .. } => collected.turn_starts.push(event),
            LiveEvent::PartialText { text, .. } => collected.partials.push(text),
            LiveEvent::FinalText { text, .. } => collected.finals.push(text),
            LiveEvent::TurnEnd { .. } => {
                collected.turn_ends += 1;
                break;
            }
            _ => {}
        }
    }
    collected
}

#[tokio::test]
async fn live_turn_pipeline_relays_partial_and_final_to_client() {
    let fallback_url = spawn_mock_model().await;
    let server = setup(fallback_url).await;
    let base_url = server.base_url();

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
    let token = body["access_token"].as_str().unwrap().to_string();

    let url = format!(
        "ws://{}/v1/live-sessions/{session_id}/stream?access_token={token}",
        server.addr
    );
    let (mut ws, _resp) = tokio_tungstenite::connect_async(url).await.unwrap();

    // Drain the initial ack.
    let _ = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .ok();

    // Speech, then silence to end the turn.
    let mut seq = 0u32;
    for _ in 0..SPEECH_CHUNKS {
        let payload = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_chunk_frame(
            seq,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();
        seq += 1;
    }
    for _ in 0..SILENCE_CHUNKS {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_chunk_frame(
            seq,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();
        seq += 1;
    }

    let collected = collect_events(&mut ws).await;

    assert_eq!(
        collected.turn_starts.len(),
        1,
        "exactly one turn_start, got {collected:?}"
    );
    assert!(
        !collected.partials.is_empty(),
        "partial text streamed to client, got {collected:?}"
    );
    assert!(
        collected.partials.iter().all(|p| p.starts_with("word-")),
        "partials carry model text, got {collected:?}"
    );
    assert_eq!(
        collected.finals.len(),
        1,
        "exactly one final_text, got {collected:?}"
    );
    assert!(
        collected.finals[0].ends_with("final"),
        "final text delivered at turn end, got {collected:?}"
    );
    assert_eq!(collected.turn_ends, 1, "turn_end emitted");
}
