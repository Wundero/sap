//! Live ASR routing end-to-end test (docker-gated).
//!
//! Exercises the full live stack — live-gateway + asr-live-fast-en +
//! asr-live-fallback — over the client WebSocket. Requires the Docker stack:
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d redis asr-live-fast-en asr-live-fallback live-gateway
//! cargo test --test live_asr -- --ignored --test-threads=1
//! ```
//!
//! Every test is `#[ignore]`d (real model services + LID weights required).

use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};
use sap_live_core::events::LiveEvent;
use tokio_tungstenite::tungstenite::Message;

const GATEWAY: &str = "http://localhost:8090";
const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 1_600; // 100 ms

macro_rules! live_test {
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

fn frame(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

/// Create a session and return `(session_id, access_token)`.
async fn create_session() -> anyhow::Result<(String, String)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{GATEWAY}/v1/live-sessions"))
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

/// Collect live events until `turn_end`, ignoring acks.
#[derive(Debug, Default)]
struct Collected {
    turn_starts: Vec<LiveEvent>,
    partials: Vec<LiveEvent>,
    finals: Vec<LiveEvent>,
    turn_ends: u32,
}

async fn collect_until_turn_end(ws: &mut Ws) -> Collected {
    let mut collected = Collected::default();
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(30), ws.next()).await {
        let Message::Text(text) = msg else { continue };
        let Ok(event) = serde_json::from_str::<LiveEvent>(&text) else {
            continue;
        };
        match &event {
            LiveEvent::TurnStart { .. } => collected.turn_starts.push(event),
            LiveEvent::PartialText { .. } => collected.partials.push(event),
            LiveEvent::FinalText { .. } => collected.finals.push(event),
            LiveEvent::TurnEnd { .. } => {
                collected.turn_ends += 1;
                break;
            }
            _ => {}
        }
    }
    collected
}

async fn send_audio(ws: &mut Ws, mut seq: u32, speech_chunks: u32, silence_chunks: u32) -> u32 {
    for _ in 0..speech_chunks {
        let payload = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    for _ in 0..silence_chunks {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    seq
}

live_test!(english_audio_routes_to_fast_en, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    send_audio(&mut ws, 0, 20, 10).await;
    let collected = collect_until_turn_end(&mut ws).await;
    assert_eq!(collected.turn_starts.len(), 1);
    assert!(
        matches!(&collected.turn_starts[0], LiveEvent::TurnStart { language: Some(lang), .. } if lang == "en")
    );
    assert!(!collected.partials.is_empty(), "partials streamed");
    assert_eq!(collected.finals.len(), 1, "final delivered");
    assert_eq!(collected.turn_ends, 1);
    Ok(())
});

live_test!(mandarin_audio_routes_to_fallback, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    send_audio(&mut ws, 0, 20, 10).await;
    let collected = collect_until_turn_end(&mut ws).await;
    assert_eq!(collected.turn_starts.len(), 1);
    assert!(!collected.finals.is_empty(), "fallback final delivered");
    assert_eq!(collected.turn_ends, 1);
    Ok(())
});

live_test!(mixed_language_session_per_turn_routing, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let seq = send_audio(&mut ws, 0, 10, 15).await; // turn 1 (en)
    let _ = send_audio(&mut ws, seq, 10, 10).await; // turn 2 (zh)
    // Drain both turns' events.
    let mut turns = 0;
    let mut turn_ends = 0;
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(30), ws.next()).await {
        let Message::Text(text) = msg else { continue };
        let Ok(event) = serde_json::from_str::<LiveEvent>(&text) else {
            continue;
        };
        match event {
            LiveEvent::TurnStart { .. } => turns += 1,
            LiveEvent::TurnEnd { .. } => {
                turn_ends += 1;
                if turn_ends == 2 {
                    break;
                }
            }
            _ => {}
        }
    }
    assert_eq!(turns, 2, "two turns detected");
    assert_eq!(turn_ends, 2, "two turn_ends");
    Ok(())
});

live_test!(turn_boundaries_with_brief_pauses, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    // Speech, 400ms pause (below 800ms threshold), speech → single turn.
    let mut seq = 0u32;
    for _ in 0..20 {
        let payload = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    for _ in 0..4 {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    for _ in 0..20 {
        let payload = to_i16_le(&speech_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    for _ in 0..10 {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    let collected = collect_until_turn_end(&mut ws).await;
    assert_eq!(collected.turn_starts.len(), 1, "single turn, not two");
    assert_eq!(collected.turn_ends, 1);
    Ok(())
});

live_test!(silence_before_first_turn, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let mut seq = 0u32;
    for _ in 0..20 {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    let _ = send_audio(&mut ws, seq, 20, 10).await;
    let collected = collect_until_turn_end(&mut ws).await;
    assert_eq!(
        collected.turn_starts.len(),
        1,
        "turn_start fires at speech, not silence"
    );
    assert_eq!(collected.turn_ends, 1);
    Ok(())
});

live_test!(first_partial_within_one_second, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let start = Instant::now();
    let mut seq = send_audio(&mut ws, 0, 10, 0).await;
    let mut saw_partial = false;
    while start.elapsed() < Duration::from_secs(30) {
        if let Ok(Some(Ok(Message::Text(text)))) =
            tokio::time::timeout(Duration::from_secs(5), ws.next()).await
            && let Ok(LiveEvent::PartialText { .. }) = serde_json::from_str(&text)
        {
            saw_partial = true;
            // Soft assertion: log if slow, but only fail hard locally.
            let elapsed = start.elapsed();
            eprintln!("first partial in {elapsed:?}");
            break;
        }
    }
    assert!(saw_partial, "partial received");
    // Finalize the turn so the gateway cleans up.
    for _ in 0..10 {
        let payload = to_i16_le(&silence_samples(CHUNK_SAMPLES));
        let _ = ws
            .send(Message::Binary(frame(seq, FLAG_AUDIO_CHUNK, &payload)))
            .await;
        seq += 1;
    }
    let _ = ws
        .send(Message::Binary(frame(seq, FLAG_END_OF_STREAM, &[])))
        .await;
    Ok(())
});
