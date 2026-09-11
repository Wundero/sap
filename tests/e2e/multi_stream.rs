//! Multi-stream / multi-channel live-gateway end-to-end test (docker-gated).
//!
//! Exercises the full live stack — live-gateway + asr-live-fast-en +
//! asr-live-fallback — over the client WebSocket, verifying the Phase 19
//! multi-stream surface: per-session stream-id assignment, stereo channel
//! recording, per-channel turn independence, V1 frame back-compat, event
//! attribution, and cross-stream receive-time alignment. Requires the Docker
//! stack:
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d redis asr-live-fast-en asr-live-fallback live-gateway
//! cargo test --test multi_stream -- --ignored --test-threads=1
//! ```
//!
//! Every test is `#[ignore]`d (real model services + LID weights required).
//! Recording files and `manifest.json` live on the Docker `sap_audio` volume
//! (`/tmp/sap-audio` inside `sap-live-gateway`); tests read them back via
//! `docker exec`. The async pipeline result is not asserted here — the submit
//! response and Redis job record prove the manifest hand-off succeeded.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM, FLAG_HAS_CHANNEL};
use sap_live_core::events::LiveEvent;
use tokio_tungstenite::tungstenite::Message;

const LIVE_GATEWAY: &str = "http://localhost:8090";
const REDIS_URL: &str = "redis://127.0.0.1:6379/";
const GATEWAY_CONTAINER: &str = "sap-live-gateway";
const SHARED_VOLUME: &str = "/tmp/sap-audio";
const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 1_600; // 100 ms
const SPEECH_CHUNKS: u32 = 20; // 2 s
const SILENCE_CHUNKS: u32 = 10; // 1 s (turn ends after 800 ms)

macro_rules! multi_stream_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires live ASR stack (docker compose up)"]
        async fn $name() -> anyhow::Result<()> {
            $body
        }
    };
}

/// Sawtooth that the VAD reliably classifies as speech.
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
fn frame(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

/// Build a V2 frame carrying an explicit `channel_index` byte (10-byte header).
fn channel_frame(seq: u32, channel: u8, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags | FLAG_HAS_CHANNEL);
    out.push(channel);
    out.extend_from_slice(payload);
    out
}

/// Create a session and return `(session_id, access_token)`.
async fn create_session() -> anyhow::Result<(String, String)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{LIVE_GATEWAY}/v1/live-sessions"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    let body: serde_json::Value = resp.json().await?;
    Ok((
        body["session_id"].as_str().unwrap().to_string(),
        body["access_token"].as_str().unwrap().to_string(),
    ))
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_stream(session_id: &str, token: &str) -> anyhow::Result<Ws> {
    let url =
        format!("ws://localhost:8090/v1/live-sessions/{session_id}/stream?access_token={token}");
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    Ok(ws)
}

/// Read the connection-scoped `stream_ack`, returning the assigned `stream_id`.
async fn read_stream_ack(ws: &mut Ws) -> anyhow::Result<String> {
    loop {
        let msg = match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            _ => anyhow::bail!("stream closed before stream_ack"),
        };
        let Message::Text(text) = msg else {
            continue;
        };
        if let Ok(LiveEvent::StreamAck { stream_id, .. }) = serde_json::from_str(&text) {
            return Ok(stream_id);
        }
    }
}

/// Submit a session for processing and return `(status, body)`.
async fn submit(
    session_id: &str,
    token: &str,
    body: serde_json::Value,
) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{LIVE_GATEWAY}/v1/live-sessions/{session_id}/submit-for-processing"
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let body = resp.json().await?;
    Ok((status, body))
}

/// Read the async pipeline job record hash from Redis.
async fn read_job_record(job_id: &str) -> anyhow::Result<HashMap<String, String>> {
    let client = redis::Client::open(REDIS_URL)?;
    let mut conn = client.get_connection_manager().await?;
    let record = redis::cmd("HGETALL")
        .arg(format!("job:{job_id}"))
        .query_async(&mut conn)
        .await?;
    Ok(record)
}

/// Read a session recording manifest from the gateway container's shared volume.
fn read_manifest(session_id: &str) -> anyhow::Result<serde_json::Value> {
    let path = format!("{SHARED_VOLUME}/live/{session_id}/manifest.json");
    let output = std::process::Command::new("docker")
        .args(["exec", GATEWAY_CONTAINER, "cat", &path])
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "docker exec cat failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Turn events collected from a client WebSocket, tagged with origin.
#[derive(Debug, Default)]
struct TurnSummary {
    starts: Vec<(String, u8)>,
    ends: Vec<(String, u8)>,
    partials: Vec<(String, u8)>,
    finals: Vec<(String, u8)>,
}

impl TurnSummary {
    fn push(&mut self, event: LiveEvent) -> bool {
        match event {
            LiveEvent::TurnStart {
                stream_id, channel, ..
            } => self.starts.push((stream_id, channel)),
            LiveEvent::PartialText {
                stream_id, channel, ..
            } => self.partials.push((stream_id, channel)),
            LiveEvent::FinalText {
                stream_id, channel, ..
            } => self.finals.push((stream_id, channel)),
            LiveEvent::TurnEnd {
                stream_id, channel, ..
            } => {
                self.ends.push((stream_id, channel));
                return true;
            }
            _ => {}
        }
        false
    }
}

/// Collect turn events until the first `turn_end` (or timeout).
async fn collect_until_turn_end(ws: &mut Ws) -> TurnSummary {
    let mut summary = TurnSummary::default();
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(30), ws.next()).await {
        let Message::Text(text) = msg else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<LiveEvent>(&text) else {
            continue;
        };
        if summary.push(event) {
            break;
        }
    }
    summary
}

async fn send_speech(ws: &mut Ws, mut seq: u32, channel: Option<u8>) -> u32 {
    for _ in 0..SPEECH_CHUNKS {
        let payload = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        let data = match channel {
            Some(channel) => channel_frame(seq, channel, FLAG_AUDIO_CHUNK, &payload),
            None => frame(seq, FLAG_AUDIO_CHUNK, &payload),
        };
        let _ = ws.send(Message::Binary(data)).await;
        seq += 1;
    }
    seq
}

async fn send_silence(ws: &mut Ws, mut seq: u32, channel: Option<u8>) -> u32 {
    for _ in 0..SILENCE_CHUNKS {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let data = match channel {
            Some(channel) => channel_frame(seq, channel, FLAG_AUDIO_CHUNK, &payload),
            None => frame(seq, FLAG_AUDIO_CHUNK, &payload),
        };
        let _ = ws.send(Message::Binary(data)).await;
        seq += 1;
    }
    seq
}

async fn close_stream(ws: &mut Ws, seq: u32, channel: Option<u8>) {
    let data = match channel {
        Some(channel) => channel_frame(seq, channel, FLAG_END_OF_STREAM, &[]),
        None => frame(seq, FLAG_END_OF_STREAM, &[]),
    };
    let _ = ws.send(Message::Binary(data)).await;
    let _ = ws.close(None).await;
}

multi_stream_test!(two_concurrent_mono_streams, {
    let (sid, token) = create_session().await?;
    let mut a = connect_stream(&sid, &token).await?;
    let mut b = connect_stream(&sid, &token).await?;
    let id_a = read_stream_ack(&mut a).await?;
    let id_b = read_stream_ack(&mut b).await?;
    assert_eq!(id_a, "0");
    assert_eq!(id_b, "1");

    // Each stream drives its own turn independently within the shared session.
    let seq_a = send_speech(&mut a, 0, None).await;
    let seq_a = send_silence(&mut a, seq_a, None).await;
    let turn_a = collect_until_turn_end(&mut a).await;
    assert!(
        turn_a.starts.iter().any(|(s, _)| s == "0"),
        "stream 0 produced a turn: {turn_a:?}"
    );

    let seq_b = send_speech(&mut b, 0, None).await;
    let seq_b = send_silence(&mut b, seq_b, None).await;
    let turn_b = collect_until_turn_end(&mut b).await;
    assert!(
        turn_b.starts.iter().any(|(s, _)| s == "1"),
        "stream 1 produced a turn: {turn_b:?}"
    );

    close_stream(&mut a, seq_a, None).await;
    close_stream(&mut b, seq_b, None).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (status, body) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    assert_eq!(body["status"].as_str().unwrap(), "queued_immediate");
    let job_id = body["job_id"].as_str().unwrap().to_string();

    let record = read_job_record(&job_id).await?;
    assert_eq!(
        record.get("source").map(String::as_str),
        Some("live_session")
    );
    assert_eq!(
        record.get("session_id").map(String::as_str),
        Some(sid.as_str())
    );
    assert!(
        record.contains_key("manifest_path"),
        "job record carries the recording manifest: {record:?}"
    );
    Ok(())
});

multi_stream_test!(one_stereo_stream, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    assert_eq!(read_stream_ack(&mut ws).await?, "0");

    // Speech on both channels, interleaved, then silence on both to end turns.
    let mut seq0 = 0u32;
    let mut seq1 = 0u32;
    for _ in 0..SPEECH_CHUNKS {
        let payload = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(channel_frame(
                seq0,
                0,
                FLAG_AUDIO_CHUNK,
                &payload,
            )))
            .await;
        seq0 += 1;
        let _ = ws
            .send(Message::Binary(channel_frame(
                seq1,
                1,
                FLAG_AUDIO_CHUNK,
                &payload,
            )))
            .await;
        seq1 += 1;
    }
    for _ in 0..SILENCE_CHUNKS {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(channel_frame(
                seq0,
                0,
                FLAG_AUDIO_CHUNK,
                &payload,
            )))
            .await;
        seq0 += 1;
        let _ = ws
            .send(Message::Binary(channel_frame(
                seq1,
                1,
                FLAG_AUDIO_CHUNK,
                &payload,
            )))
            .await;
        seq1 += 1;
    }

    // Drain until both channels have ended their turn.
    let mut seen_ch0_end = false;
    let mut seen_ch1_end = false;
    let mut starts = Vec::new();
    while !(seen_ch0_end && seen_ch1_end) {
        let msg = match tokio::time::timeout(Duration::from_secs(30), ws.next()).await {
            Ok(Some(Ok(msg))) => msg,
            _ => break,
        };
        let Message::Text(text) = msg else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<LiveEvent>(&text) else {
            continue;
        };
        match event {
            LiveEvent::TurnStart { channel, .. } => starts.push(channel),
            LiveEvent::TurnEnd { channel, .. } => {
                if channel == 0 {
                    seen_ch0_end = true;
                } else if channel == 1 {
                    seen_ch1_end = true;
                }
            }
            _ => {}
        }
    }
    assert!(
        starts.contains(&0) && starts.contains(&1),
        "both channels produced turns: {starts:?}"
    );

    close_stream(&mut ws, seq0, Some(0)).await;
    let _ = ws
        .send(Message::Binary(channel_frame(
            seq1,
            1,
            FLAG_END_OF_STREAM,
            &[],
        )))
        .await;
    let _ = ws.close(None).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (status, body) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    let job_id = body["job_id"].as_str().unwrap().to_string();
    let record = read_job_record(&job_id).await?;
    assert!(
        record.contains_key("manifest_path"),
        "manifest handed off: {record:?}"
    );
    Ok(())
});

multi_stream_test!(channel_independence_speech_on_a_silence_on_b, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let _ = read_stream_ack(&mut ws).await?;

    let mut seq0 = 0u32;
    let mut seq1 = 0u32;
    for _ in 0..SPEECH_CHUNKS {
        let speech = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(channel_frame(
                seq0,
                0,
                FLAG_AUDIO_CHUNK,
                &speech,
            )))
            .await;
        seq0 += 1;
        let silence = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(channel_frame(
                seq1,
                1,
                FLAG_AUDIO_CHUNK,
                &silence,
            )))
            .await;
        seq1 += 1;
    }
    let seq0 = send_silence(&mut ws, seq0, Some(0)).await;
    let turn = collect_until_turn_end(&mut ws).await;
    assert!(
        turn.starts.iter().any(|(_, c)| *c == 0),
        "channel 0 emitted a turn: {turn:?}"
    );
    assert!(
        !turn.starts.iter().any(|(_, c)| *c == 1),
        "channel 1 emitted no turn: {turn:?}"
    );

    close_stream(&mut ws, seq0, Some(0)).await;
    let _ = ws
        .send(Message::Binary(channel_frame(
            seq1,
            1,
            FLAG_END_OF_STREAM,
            &[],
        )))
        .await;
    let _ = ws.close(None).await;
    Ok(())
});

multi_stream_test!(backward_compat_v1_frame_parses_as_channel_zero, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    assert_eq!(read_stream_ack(&mut ws).await?, "0");

    let seq = send_speech(&mut ws, 0, None).await;
    let seq = send_silence(&mut ws, seq, None).await;
    let turn = collect_until_turn_end(&mut ws).await;
    assert!(
        turn.starts.iter().any(|(s, c)| s == "0" && *c == 0),
        "V1 frame attributed to stream 0 channel 0: {turn:?}"
    );

    close_stream(&mut ws, seq, None).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (status, body) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(
        status,
        reqwest::StatusCode::ACCEPTED,
        "V1 session submits cleanly"
    );
    let job_id = body["job_id"].as_str().unwrap().to_string();
    let record = read_job_record(&job_id).await?;
    assert!(
        record.contains_key("manifest_path"),
        "manifest written for V1 session"
    );
    Ok(())
});

multi_stream_test!(cross_stream_alignment_offsets_relative_to_earliest, {
    let (sid, token) = create_session().await?;
    let mut a = connect_stream(&sid, &token).await?;
    assert_eq!(read_stream_ack(&mut a).await?, "0");
    let _ = send_speech(&mut a, 0, None).await;

    // Stream B joins ~1.5 s later; its track offset must reflect the gap.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut b = connect_stream(&sid, &token).await?;
    assert_eq!(read_stream_ack(&mut b).await?, "1");
    let seq_b = send_speech(&mut b, 0, None).await;

    close_stream(&mut a, SPEECH_CHUNKS, None).await;
    close_stream(&mut b, seq_b, None).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let manifest = read_manifest(&sid)?;
    let streams = manifest["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2, "manifest has two streams");
    let offset_a = streams[0]["channels"][0]["start_offset_seconds"]
        .as_f64()
        .unwrap();
    let offset_b = streams[1]["channels"][0]["start_offset_seconds"]
        .as_f64()
        .unwrap();
    let diff = (offset_b - offset_a).abs();
    assert!(
        (1.0..=2.0).contains(&diff),
        "stream B offset ≈1.5 s after stream A, got {diff:.3} s"
    );
    Ok(())
});

multi_stream_test!(event_attribution_carries_stream_and_channel, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    assert_eq!(read_stream_ack(&mut ws).await?, "0");

    // Speech on channel 1 only; every event must be tagged stream 0, channel 1.
    let seq = send_speech(&mut ws, 0, Some(1)).await;
    let _ = send_silence(&mut ws, seq, Some(1)).await;
    let turn = collect_until_turn_end(&mut ws).await;

    assert!(!turn.starts.is_empty(), "at least one turn_start: {turn:?}");
    for (stream, channel) in turn.starts.iter().chain(&turn.ends) {
        assert_eq!(stream, "0", "event stream_id matches connection");
        assert_eq!(*channel, 1, "event channel matches source track");
    }
    for (stream, channel) in &turn.partials {
        assert_eq!(stream, "0");
        assert_eq!(*channel, 1);
    }
    for (stream, channel) in &turn.finals {
        assert_eq!(stream, "0");
        assert_eq!(*channel, 1);
    }
    assert!(!turn.partials.is_empty(), "partial text relayed: {turn:?}");
    assert!(!turn.finals.is_empty(), "final text relayed: {turn:?}");

    close_stream(&mut ws, SILENCE_CHUNKS, Some(1)).await;
    Ok(())
});
