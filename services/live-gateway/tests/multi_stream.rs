//! Multi-stream / multi-channel live-gateway integration test.
//!
//! Runs the live gateway in-process against local Redis and a mock ASR model
//! WebSocket server. Verifies the Phase 19 multi-stream surface: per-session
//! stream-id assignment, stereo channel recording, per-track manifests,
//! channel-independent turn detection, V1 frame back-compat, event
//! attribution, and cross-stream receive-time alignment. Does not require
//! sherpa-onnx or Docker.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM, FLAG_HAS_CHANNEL, parse_frame};
use sap_live_core::events::LiveEvent;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use live_gateway::config::{LiveConfig, LiveGatewayConfig};
use live_gateway::model_router::ModelRouterConfig;
use live_gateway::recorder::RecordingManifest;
use live_gateway::{AppState, build_state, create_router};

const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 1_600; // 100 ms
const SPEECH_CHUNKS: u32 = 20; // 2 s
const SILENCE_CHUNKS: u32 = 10; // 1 s (turn ends after 800 ms)

/// Client-side WebSocket stream type.
type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn set_auth_secret() {
    use std::sync::Once;
    static SET_SECRET: Once = Once::new();
    SET_SECRET.call_once(|| {
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var(
                "SAP_AUTH_SECRET",
                "multi-stream-test-secret-0123456789abcdef01234",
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

/// Build a V1 frame (9-byte header, no channel byte).
fn build_v1_frame(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

/// Build a V2 frame carrying an explicit `channel_index` byte (10-byte header).
fn build_channel_frame(seq: u32, channel: u8, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags | FLAG_HAS_CHANNEL);
    out.push(channel);
    out.extend_from_slice(payload);
    out
}

/// Mock ASR model: emits an accumulating `partial_text` per audio frame and a
/// `final_text` on end-of-stream, then closes. One connection per turn.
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
    dir: tempfile::TempDir,
    _state: Arc<AppState>,
}

impl TestServer {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

async fn setup() -> TestServer {
    set_auth_secret();
    let fallback_url = spawn_mock_model().await;
    let dir = tempfile::tempdir().unwrap();
    let config = LiveGatewayConfig {
        port: 0,
        redis_url: "redis://127.0.0.1:6379/".to_string(),
        shared_volume_root: dir.path().to_string_lossy().to_string(),
        live: LiveConfig {
            model_router: ModelRouterConfig {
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
        dir,
        _state: state,
    }
}

/// Create a session and return `(session_id, access_token)`.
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
    (
        body["session_id"].as_str().unwrap().to_string(),
        body["access_token"].as_str().unwrap().to_string(),
    )
}

async fn connect_stream(addr: &str, session_id: &str, token: &str) -> Ws {
    let url = format!("ws://{addr}/v1/live-sessions/{session_id}/stream?access_token={token}");
    let (ws, _resp) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws
}

/// Read the connection-scoped `stream_ack`, returning the assigned `stream_id`.
async fn read_stream_ack(ws: &mut Ws) -> String {
    for _ in 0..10 {
        let msg = match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            _ => break,
        };
        let Message::Text(text) = msg else {
            continue;
        };
        if let Ok(LiveEvent::StreamAck { stream_id, .. }) = serde_json::from_str(&text) {
            return stream_id;
        }
    }
    panic!("no stream_ack received");
}

/// Close a stream connection, triggering server-side cleanup.
async fn close_stream(ws: &mut Ws) {
    let _ = ws.close(None).await;
}

/// Drain inbound messages until quiet.
///
/// The gateway acks every flushed chunk; draining those acks both confirms the
/// server has processed all sent frames and empties the client receive buffer
/// so the subsequent close sends a graceful FIN rather than a TCP RST (which
/// would discard unread server-bound chunks).
async fn drain_until_quiet(ws: &mut Ws) {
    while let Ok(Some(Ok(_))) = tokio::time::timeout(Duration::from_millis(500), ws.next()).await {}
}

fn track_path(
    dir: &tempfile::TempDir,
    session_id: &str,
    stream: &str,
    channel: u8,
) -> std::path::PathBuf {
    dir.path()
        .join("live")
        .join(session_id)
        .join(stream)
        .join(format!("{channel}.raw"))
}

/// Poll for the session recording manifest after the last stream disconnects.
async fn wait_for_manifest(dir: &tempfile::TempDir, session_id: &str) -> RecordingManifest {
    let path = dir
        .path()
        .join("live")
        .join(session_id)
        .join("manifest.json");
    for _ in 0..100 {
        if let Ok(bytes) = tokio::fs::read(&path).await
            && let Ok(manifest) = serde_json::from_slice(&bytes)
        {
            return manifest;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("manifest not written for session {session_id} within 5s");
}

/// Turn events collected from a client WebSocket, tagged with origin.
#[derive(Debug, Default)]
struct Collected {
    turn_starts: Vec<(String, u8)>,
    partials: Vec<(String, u8, String)>,
    finals: Vec<(String, u8, String)>,
    turn_ends: Vec<(String, u8)>,
}

impl Collected {
    fn push(&mut self, event: LiveEvent) {
        match event {
            LiveEvent::TurnStart {
                stream_id, channel, ..
            } => self.turn_starts.push((stream_id, channel)),
            LiveEvent::PartialText {
                stream_id,
                channel,
                text,
                ..
            } => self.partials.push((stream_id, channel, text)),
            LiveEvent::FinalText {
                stream_id,
                channel,
                text,
                ..
            } => self.finals.push((stream_id, channel, text)),
            LiveEvent::TurnEnd {
                stream_id, channel, ..
            } => self.turn_ends.push((stream_id, channel)),
            _ => {}
        }
    }
}

/// Collect turn events until the first `turn_end` (or timeout).
async fn collect_until_turn_end(ws: &mut Ws) -> Collected {
    let mut collected = Collected::default();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let msg = match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            _ => break,
        };
        let Message::Text(text) = msg else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<LiveEvent>(&text) else {
            continue;
        };
        let is_end = matches!(&event, LiveEvent::TurnEnd { .. });
        collected.push(event);
        if is_end {
            break;
        }
    }
    collected
}

#[tokio::test]
async fn two_connections_receive_distinct_stream_ids() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;

    let mut first = connect_stream(&server.addr, &session_id, &token).await;
    let mut second = connect_stream(&server.addr, &session_id, &token).await;

    let first_id = read_stream_ack(&mut first).await;
    let second_id = read_stream_ack(&mut second).await;

    assert_eq!(first_id, "0", "first connection gets stream 0");
    assert_eq!(second_id, "1", "second connection gets stream 1");
    assert_ne!(first_id, second_id, "stream ids are distinct");

    close_stream(&mut first).await;
    close_stream(&mut second).await;
}

#[tokio::test]
async fn stereo_channels_record_two_files_and_manifest() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;
    let mut ws = connect_stream(&server.addr, &session_id, &token).await;
    let _ack = read_stream_ack(&mut ws).await;

    let ch0_payload = vec![1u8; 100];
    let ch1_payload = vec![2u8; 100];
    let mut seq0 = 0u32;
    let mut seq1 = 0u32;

    for _ in 0..3 {
        ws.send(Message::Binary(build_channel_frame(
            seq0,
            0,
            FLAG_AUDIO_CHUNK,
            &ch0_payload,
        )))
        .await
        .unwrap();
        seq0 += 1;
    }
    for _ in 0..2 {
        ws.send(Message::Binary(build_channel_frame(
            seq1,
            1,
            FLAG_AUDIO_CHUNK,
            &ch1_payload,
        )))
        .await
        .unwrap();
        seq1 += 1;
    }

    ws.send(Message::Binary(build_channel_frame(
        seq0,
        0,
        FLAG_END_OF_STREAM,
        &[],
    )))
    .await
    .unwrap();
    ws.send(Message::Binary(build_channel_frame(
        seq1,
        1,
        FLAG_END_OF_STREAM,
        &[],
    )))
    .await
    .unwrap();
    drain_until_quiet(&mut ws).await;
    close_stream(&mut ws).await;
    drop(ws);

    // The manifest is written only after the session finalizes (last stream
    // disconnect), which guarantees every track file is flushed to disk.
    let manifest = wait_for_manifest(&server.dir, &session_id).await;

    let ch0 = tokio::fs::read(track_path(&server.dir, &session_id, "0", 0))
        .await
        .unwrap();
    let ch1 = tokio::fs::read(track_path(&server.dir, &session_id, "0", 1))
        .await
        .unwrap();
    assert_eq!(ch0, vec![1u8; 300], "channel 0 payloads recorded verbatim");
    assert_eq!(ch1, vec![2u8; 200], "channel 1 payloads recorded verbatim");

    assert_eq!(manifest.session_id, session_id);
    assert_eq!(manifest.streams.len(), 1, "one stream in manifest");
    let stream = &manifest.streams[0];
    assert_eq!(stream.stream_id, "0");
    assert_eq!(stream.channels.len(), 2, "two channels in the stream");
    assert_eq!(stream.channels[0].channel, 0);
    assert_eq!(stream.channels[1].channel, 1);
    assert_eq!(
        stream.channels[0].file,
        format!("live/{session_id}/0/0.raw")
    );
    assert_eq!(
        stream.channels[1].file,
        format!("live/{session_id}/0/1.raw")
    );
}

#[tokio::test]
async fn two_streams_record_two_tracks() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;

    let mut first = connect_stream(&server.addr, &session_id, &token).await;
    let mut second = connect_stream(&server.addr, &session_id, &token).await;
    assert_eq!(read_stream_ack(&mut first).await, "0");
    assert_eq!(read_stream_ack(&mut second).await, "1");

    let payload = vec![7u8; 64];
    first
        .send(Message::Binary(build_channel_frame(
            0,
            0,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();
    second
        .send(Message::Binary(build_channel_frame(
            0,
            0,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();

    first
        .send(Message::Binary(build_channel_frame(
            1,
            0,
            FLAG_END_OF_STREAM,
            &[],
        )))
        .await
        .unwrap();
    second
        .send(Message::Binary(build_channel_frame(
            1,
            0,
            FLAG_END_OF_STREAM,
            &[],
        )))
        .await
        .unwrap();
    drain_until_quiet(&mut first).await;
    drain_until_quiet(&mut second).await;
    close_stream(&mut first).await;
    close_stream(&mut second).await;
    drop(first);
    drop(second);

    let manifest = wait_for_manifest(&server.dir, &session_id).await;

    assert!(track_path(&server.dir, &session_id, "0", 0).exists());
    assert!(track_path(&server.dir, &session_id, "1", 0).exists());

    assert_eq!(manifest.streams.len(), 2, "two streams in manifest");
    let ids: Vec<&str> = manifest
        .streams
        .iter()
        .map(|s| s.stream_id.as_str())
        .collect();
    assert_eq!(ids, vec!["0", "1"]);
}

#[tokio::test]
async fn channel_independence_speech_only_on_channel_zero() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;
    let mut ws = connect_stream(&server.addr, &session_id, &token).await;
    let _ack = read_stream_ack(&mut ws).await;

    // Speech on channel 0, silence on channel 1 (interleaved), then silence on
    // channel 0 to end its turn.
    for seq in 0..SPEECH_CHUNKS {
        let speech = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_channel_frame(
            seq,
            0,
            FLAG_AUDIO_CHUNK,
            &speech,
        )))
        .await
        .unwrap();
        let silence = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_channel_frame(
            seq,
            1,
            FLAG_AUDIO_CHUNK,
            &silence,
        )))
        .await
        .unwrap();
    }
    for seq0 in (SPEECH_CHUNKS..).take(SILENCE_CHUNKS as usize) {
        let silence = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_channel_frame(
            seq0,
            0,
            FLAG_AUDIO_CHUNK,
            &silence,
        )))
        .await
        .unwrap();
    }

    let collected = collect_until_turn_end(&mut ws).await;

    assert!(
        collected
            .turn_starts
            .iter()
            .any(|(_, channel)| *channel == 0),
        "channel 0 produced a turn_start: {collected:?}"
    );
    assert!(
        !collected
            .turn_starts
            .iter()
            .any(|(_, channel)| *channel == 1),
        "channel 1 produced no turn_start: {collected:?}"
    );
    assert!(
        collected.turn_ends.iter().any(|(_, channel)| *channel == 0),
        "channel 0 turn ended: {collected:?}"
    );

    close_stream(&mut ws).await;
}

#[tokio::test]
async fn v1_frame_back_compat_records_channel_zero() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;
    let mut ws = connect_stream(&server.addr, &session_id, &token).await;
    let _ack = read_stream_ack(&mut ws).await;

    let payload = vec![9u8; 80];
    for seq in 0..4u32 {
        ws.send(Message::Binary(build_v1_frame(
            seq,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();
    }
    ws.send(Message::Binary(build_v1_frame(4, FLAG_END_OF_STREAM, &[])))
        .await
        .unwrap();
    drain_until_quiet(&mut ws).await;
    close_stream(&mut ws).await;
    drop(ws);

    let manifest = wait_for_manifest(&server.dir, &session_id).await;

    let content = tokio::fs::read(track_path(&server.dir, &session_id, "0", 0))
        .await
        .unwrap();
    assert_eq!(
        content,
        vec![9u8; 320],
        "V1 frames recorded under channel 0"
    );

    assert_eq!(manifest.streams.len(), 1);
    assert_eq!(manifest.streams[0].channels.len(), 1);
    assert_eq!(manifest.streams[0].channels[0].channel, 0);
}

#[tokio::test]
async fn event_attribution_tags_stream_and_channel() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;
    let mut ws = connect_stream(&server.addr, &session_id, &token).await;
    let ack = read_stream_ack(&mut ws).await;
    assert_eq!(ack, "0");

    // Speech on channel 1 only; every event must be tagged stream "0", channel 1.
    let mut seq = 0u32;
    for _ in 0..SPEECH_CHUNKS {
        let speech = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_channel_frame(
            seq,
            1,
            FLAG_AUDIO_CHUNK,
            &speech,
        )))
        .await
        .unwrap();
        seq += 1;
    }
    for _ in 0..SILENCE_CHUNKS {
        let silence = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        ws.send(Message::Binary(build_channel_frame(
            seq,
            1,
            FLAG_AUDIO_CHUNK,
            &silence,
        )))
        .await
        .unwrap();
        seq += 1;
    }

    let collected = collect_until_turn_end(&mut ws).await;

    assert!(
        !collected.turn_starts.is_empty(),
        "at least one turn_start: {collected:?}"
    );
    for (stream, channel) in &collected.turn_starts {
        assert_eq!(stream, &ack, "turn_start stream_id matches connection");
        assert_eq!(*channel, 1, "turn_start channel matches source track");
    }
    for (stream, channel, text) in &collected.partials {
        assert_eq!(stream, &ack, "partial stream_id matches connection");
        assert_eq!(*channel, 1, "partial channel matches source track");
        assert!(
            text.starts_with("word-"),
            "partial carries model text: {text}"
        );
    }
    assert!(
        !collected.finals.is_empty(),
        "final text relayed: {collected:?}"
    );
    for (stream, channel, _) in &collected.finals {
        assert_eq!(stream, &ack, "final stream_id matches connection");
        assert_eq!(*channel, 1, "final channel matches source track");
    }
    assert!(
        !collected.turn_ends.is_empty(),
        "turn_end relayed: {collected:?}"
    );
    for (stream, channel) in &collected.turn_ends {
        assert_eq!(stream, &ack, "turn_end stream_id matches connection");
        assert_eq!(*channel, 1, "turn_end channel matches source track");
    }

    close_stream(&mut ws).await;
}

#[tokio::test]
async fn cross_stream_alignment_offsets_relative_to_earliest() {
    let server = setup().await;
    let base_url = server.base_url();
    let (session_id, token) = create_session(&base_url).await;

    // Stream A arrives first and records the session epoch.
    let mut stream_a = connect_stream(&server.addr, &session_id, &token).await;
    assert_eq!(read_stream_ack(&mut stream_a).await, "0");
    let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
    stream_a
        .send(Message::Binary(build_channel_frame(
            0,
            0,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();

    // Stream B arrives ~1.5 s later.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut stream_b = connect_stream(&server.addr, &session_id, &token).await;
    assert_eq!(read_stream_ack(&mut stream_b).await, "1");
    stream_b
        .send(Message::Binary(build_channel_frame(
            0,
            0,
            FLAG_AUDIO_CHUNK,
            &payload,
        )))
        .await
        .unwrap();

    close_stream(&mut stream_a).await;
    close_stream(&mut stream_b).await;
    drop(stream_a);
    drop(stream_b);

    let manifest = wait_for_manifest(&server.dir, &session_id).await;
    assert_eq!(manifest.streams.len(), 2);
    let offset_a = manifest.streams[0].channels[0].start_offset_seconds;
    let offset_b = manifest.streams[1].channels[0].start_offset_seconds;
    let diff = (offset_b - offset_a).abs();
    assert!(
        (1.1..=1.9).contains(&diff),
        "stream B offset ≈1.5 s after stream A, got {diff:.3} s (a={offset_a:.3}, b={offset_b:.3})"
    );
}
