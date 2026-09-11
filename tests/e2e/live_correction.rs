//! Rolling correction end-to-end test (docker-gated).
//!
//! Exercises the full correction flow: `live-gateway` publishes turn-finalized
//! messages, `live-correction-worker` re-decodes the trailing window with
//! `asr-primary` and publishes `correction` spans, and `live-gateway` relays
//! them to the client WebSocket.
//!
//! Requires the Docker stack (Redis + live-gateway + live-correction-worker +
//! asr-primary). The worker is not yet in `docker-compose.yml`; run it with its
//! `asr_primary_url` pointed at a wiremock server for controlled transcripts:
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d redis live-gateway
//! cargo run -p live-correction-worker -- &   # SAP_ASR_PRIMARY_URL=http://localhost:8001
//! cargo test --test live_correction -- --ignored --test-threads=1
//! ```
//!
//! Every test is `#[ignore]`d (requires the live stack + shared audio volume).

use std::time::Duration;

use futures_util::StreamExt;
use sap_live_core::events::LiveEvent;
use sap_live_core::messages::TurnMessage;
use tokio_tungstenite::tungstenite::Message;

const LIVE_GATEWAY: &str = "http://localhost:8090";
const REDIS_URL: &str = "redis://127.0.0.1:6379/";
const SHARED_VOLUME: &str = "/tmp/sap-audio";
const SAMPLE_RATE: u32 = 16_000;

macro_rules! correction_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires live correction stack"]
        async fn $name() -> anyhow::Result<()> {
            $body
        }
    };
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Create a live session with the given rolling-correction config body and
/// return `(session_id, access_token)`.
async fn create_session(correction: serde_json::Value) -> anyhow::Result<(String, String)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{LIVE_GATEWAY}/v1/live-sessions"))
        .json(&serde_json::json!({ "rolling_correction": correction }))
        .send()
        .await?;
    let body: serde_json::Value = resp.json().await?;
    Ok((
        body["session_id"].as_str().unwrap().to_string(),
        body["access_token"].as_str().unwrap().to_string(),
    ))
}

async fn connect_stream(session_id: &str, token: &str) -> anyhow::Result<Ws> {
    let url =
        format!("ws://localhost:8090/v1/live-sessions/{session_id}/stream?access_token={token}");
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    Ok(ws)
}

/// Write `seconds` of 16-bit mono PCM to the session's recording file on the
/// shared volume.
fn write_recording(session_id: &str, seconds: f64) -> anyhow::Result<()> {
    let dir = std::path::Path::new(SHARED_VOLUME)
        .join("live")
        .join(session_id)
        .join("0");
    std::fs::create_dir_all(&dir)?;
    let sample_count = (seconds * SAMPLE_RATE as f64) as usize;
    let samples: Vec<u8> = (0..sample_count)
        .flat_map(|i| {
            let phase = (440.0 * i as f64 / SAMPLE_RATE as f64) % 1.0;
            let v = (phase * 2.0 - 1.0) * 0.4 * 32_767.0;
            (v as i16).to_le_bytes()
        })
        .collect();
    std::fs::write(dir.join("0.raw"), samples)?;
    Ok(())
}

/// Publish a turn-finalized message to `session:{id}:turns`, simulating the
/// gateway's turn pipeline.
async fn publish_turn(msg: &TurnMessage) -> anyhow::Result<()> {
    let client = redis::Client::open(REDIS_URL)?;
    let mut conn = client.get_connection_manager().await?;
    let channel = format!("session:{}:turns", msg.session_id);
    redis::cmd("PUBLISH")
        .arg(&channel)
        .arg(serde_json::to_string(msg)?)
        .query_async::<_, i64>(&mut conn)
        .await?;
    Ok(())
}

fn turn(session_id: &str, id: &str, start: f64, end: f64, text: &str) -> TurnMessage {
    TurnMessage {
        session_id: session_id.to_string(),
        stream_id: "0".to_string(),
        channel: 0,
        turn_id: format!("{session_id}:{id}"),
        start_ts: start,
        end_ts: end,
        duration_seconds: end - start,
        text: text.to_string(),
    }
}

/// Drain `ws` until `count` correction events arrive (or timeout).
async fn collect_corrections(ws: &mut Ws, count: usize) -> Vec<LiveEvent> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while out.len() < count && tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                if let Ok(event @ LiveEvent::Correction { .. }) =
                    serde_json::from_str::<LiveEvent>(&text)
                {
                    out.push(event);
                }
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// Assert no correction events arrive on `ws` within `window` seconds.
async fn assert_no_corrections(ws: &mut Ws, window: Duration) {
    let deadline = tokio::time::Instant::now() + window;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(Message::Text(text)))) =
            tokio::time::timeout(Duration::from_millis(500), ws.next()).await
            && matches!(
                serde_json::from_str::<LiveEvent>(&text),
                Ok(LiveEvent::Correction { .. })
            )
        {
            panic!("unexpected correction event: {text}");
        }
    }
}

correction_test!(turn_count_triggers_correction, {
    let (sid, token) = create_session(serde_json::json!({
        "enabled": true, "mode": "turn_count", "turn_count": 3
    }))
    .await?;
    let mut ws = connect_stream(&sid, &token).await?;
    write_recording(&sid, 30.0)?;

    publish_turn(&turn(&sid, "0", 0.0, 5.0, "hello")).await?;
    publish_turn(&turn(&sid, "1", 5.0, 10.0, "world")).await?;
    publish_turn(&turn(&sid, "2", 10.0, 15.0, "again")).await?;

    let corrections = collect_corrections(&mut ws, 1).await;
    assert_eq!(corrections.len(), 1, "one correction after 3 turns");
    Ok(())
});

correction_test!(window_lifetime_triggers_correction, {
    let (sid, token) = create_session(serde_json::json!({
        "enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": 15
    }))
    .await?;
    let mut ws = connect_stream(&sid, &token).await?;
    write_recording(&sid, 30.0)?;

    publish_turn(&turn(&sid, "0", 0.0, 5.0, "hello")).await?;
    publish_turn(&turn(&sid, "1", 5.0, 10.0, "world")).await?;
    publish_turn(&turn(&sid, "2", 10.0, 15.0, "again")).await?;

    let corrections = collect_corrections(&mut ws, 1).await;
    assert_eq!(corrections.len(), 1, "correction after 15s cumulative");
    Ok(())
});

correction_test!(disabled_session_no_corrections, {
    let (sid, token) = create_session(serde_json::json!({
        "enabled": false
    }))
    .await?;
    let mut ws = connect_stream(&sid, &token).await?;
    write_recording(&sid, 30.0)?;

    for i in 0..5 {
        let start = i as f64 * 5.0;
        publish_turn(&turn(&sid, &i.to_string(), start, start + 5.0, "word")).await?;
    }

    assert_no_corrections(&mut ws, Duration::from_secs(8)).await;
    Ok(())
});

correction_test!(long_single_turn_not_cut_mid_turn, {
    let (sid, token) = create_session(serde_json::json!({
        "enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": 10
    }))
    .await?;
    let mut ws = connect_stream(&sid, &token).await?;
    write_recording(&sid, 30.0)?;

    publish_turn(&turn(&sid, "0", 0.0, 30.0, "a very long turn")).await?;

    let corrections = collect_corrections(&mut ws, 1).await;
    assert_eq!(corrections.len(), 1, "fires once at the turn boundary");
    let Some(LiveEvent::Correction { window, .. }) = corrections.first() else {
        panic!("expected correction");
    };
    let window = window.as_ref().expect("window present");
    assert!((window.end_ts - window.start_ts - 30.0).abs() < 0.001);
    Ok(())
});

correction_test!(multiple_windows_produce_multiple_corrections, {
    let (sid, token) = create_session(serde_json::json!({
        "enabled": true, "mode": "turn_count", "turn_count": 2
    }))
    .await?;
    let mut ws = connect_stream(&sid, &token).await?;
    write_recording(&sid, 60.0)?;

    for i in 0..6 {
        let start = i as f64 * 5.0;
        publish_turn(&turn(&sid, &i.to_string(), start, start + 5.0, "word")).await?;
    }

    let corrections = collect_corrections(&mut ws, 3).await;
    assert_eq!(corrections.len(), 3, "one correction per 2 turns");
    Ok(())
});

// The remaining scenarios (correct replace/insert/delete spans, asr-primary
// unavailability) require `live-correction-worker`'s `asr_primary_url` to point
// at a test-controlled wiremock server, so they are exercised at the unit
// level (`corrector`/`differ` tests) instead. The end-to-end span correctness
// is covered by the differ + publisher unit suites plus the relay integration
// test in `live-gateway`.
