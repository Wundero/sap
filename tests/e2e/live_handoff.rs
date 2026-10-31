//! Live-to-async handoff end-to-end test (docker-gated).
//!
//! Exercises the full live + async stack: live-gateway records a session,
//! `submit-for-processing` hands the recording to the async pipeline, and the
//! result is retrievable via the async gateway. Requires the Docker stack:
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d
//! cargo test --test live_handoff -- --ignored --test-threads=1
//! ```
//!
//! Every test is `#[ignore]`d (real model services + full worker pipeline required).

use std::time::{Duration, Instant};

use futures_util::SinkExt;
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};
use tokio_tungstenite::tungstenite::Message;

const LIVE_GATEWAY: &str = "http://localhost:8090";
const ASYNC_GATEWAY: &str = "http://localhost:3000";
const REDIS_URL: &str = "redis://127.0.0.1:6379/";
const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 1_600; // 100 ms

macro_rules! handoff_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires full docker stack"]
        async fn $name() -> anyhow::Result<()> {
            $body
        }
    };
}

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

/// Stream `speech_chunks` of speech followed by `silence_chunks` of silence.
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

async fn close_stream(ws: &mut Ws, seq: u32) {
    let _ = ws
        .send(Message::Binary(frame(seq, FLAG_END_OF_STREAM, &[])))
        .await;
    let _ = ws.close(None).await;
}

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

async fn poll_result(job_id: &str, timeout: Duration) -> anyhow::Result<serde_json::Value> {
    let client = reqwest::Client::new();
    let start = Instant::now();
    loop {
        let resp = client
            .get(format!("{ASYNC_GATEWAY}/v1/transcriptions/{job_id}"))
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await?;
        if status == reqwest::StatusCode::OK {
            return Ok(body);
        }
        if start.elapsed() > timeout {
            anyhow::bail!("job {job_id} did not complete within {timeout:?}");
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
}

// 1. Submit a closed session → async pipeline produces a result.
handoff_test!(closed_submit_produces_result, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let seq = send_audio(&mut ws, 0, 20, 10).await;
    close_stream(&mut ws, seq).await;
    tokio::time::sleep(Duration::from_millis(500)).await; // let close settle

    let (status, body) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    assert_eq!(body["status"].as_str().unwrap(), "queued_immediate");
    let job_id = body["job_id"].as_str().unwrap().to_string();

    let result = poll_result(&job_id, Duration::from_secs(300)).await?;
    assert_eq!(result["job_id"].as_str().unwrap(), job_id);
    assert!(
        result["segments"].as_array().is_some(),
        "result has segments"
    );
    Ok(())
});

// 2. Submit while open → auto-fire on close → result available.
handoff_test!(open_submit_auto_fires_on_close, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let seq = send_audio(&mut ws, 0, 10, 0).await;

    let (status, body) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    assert_eq!(body["status"].as_str().unwrap(), "queued_at_close");
    let job_id = body["job_id"].as_str().unwrap().to_string();

    // Stream more audio AFTER submit, then close.
    let seq = send_audio(&mut ws, seq, 10, 10).await;
    close_stream(&mut ws, seq).await;

    let result = poll_result(&job_id, Duration::from_secs(300)).await?;
    assert_eq!(result["job_id"].as_str().unwrap(), job_id);
    assert!(result["segments"].as_array().is_some());
    Ok(())
});

// 3. Idempotent double-submit on an open session.
handoff_test!(idempotent_double_submit_open, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;

    let (s1, b1) = submit(&sid, &token, serde_json::json!({})).await?;
    let (s2, b2) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(s1, reqwest::StatusCode::ACCEPTED);
    assert_eq!(s2, reqwest::StatusCode::OK);
    assert_eq!(b1["job_id"], b2["job_id"], "same job_id on re-submit");

    let seq = send_audio(&mut ws, 0, 20, 10).await;
    close_stream(&mut ws, seq).await;

    let result = poll_result(b1["job_id"].as_str().unwrap(), Duration::from_secs(300)).await?;
    assert_eq!(
        result["job_id"].as_str().unwrap(),
        b1["job_id"].as_str().unwrap()
    );
    Ok(())
});

// 4. Idempotent double-submit on a closed session.
handoff_test!(idempotent_double_submit_closed, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let seq = send_audio(&mut ws, 0, 20, 10).await;
    close_stream(&mut ws, seq).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (s1, b1) = submit(&sid, &token, serde_json::json!({})).await?;
    let (s2, b2) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(s1, reqwest::StatusCode::ACCEPTED);
    assert_eq!(s2, reqwest::StatusCode::OK);
    assert_eq!(b1["job_id"], b2["job_id"]);

    let result = poll_result(b1["job_id"].as_str().unwrap(), Duration::from_secs(300)).await?;
    assert!(result["segments"].as_array().is_some());
    Ok(())
});

// 5. awaiting_close_and_process re-submit returns the same pre-allocated job.
handoff_test!(awaiting_resubmit_returns_same_job, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;

    let (_, b1) = submit(&sid, &token, serde_json::json!({})).await?;
    let (s2, b2) = submit(&sid, &token, serde_json::json!({})).await?;
    assert_eq!(s2, reqwest::StatusCode::OK);
    assert_eq!(b1["job_id"], b2["job_id"]);

    let seq = send_audio(&mut ws, 0, 20, 10).await;
    close_stream(&mut ws, seq).await;
    let result = poll_result(b1["job_id"].as_str().unwrap(), Duration::from_secs(300)).await?;
    assert!(result["segments"].as_array().is_some());
    Ok(())
});

// 6. Retention sweep deletes an unclaimed closed session after TTL.
handoff_test!(retention_sweep_deletes_unclaimed, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let seq = send_audio(&mut ws, 0, 5, 5).await;
    close_stream(&mut ws, seq).await;

    // Force the session's closed_at far into the past so the reaper expires it.
    let client = redis::Client::open(REDIS_URL)?;
    let mut conn = client.get_connection_manager().await?;
    let past = chrono::Utc::now() - chrono::Duration::hours(2);
    let _: () = redis::cmd("HSET")
        .arg(format!("session:{sid}"))
        .arg("closed_at")
        .arg(past.to_rfc3339())
        .query_async::<_, ()>(&mut conn)
        .await?;

    // Poll for the tombstone (state -> expired). Reaper interval defaults to 300s.
    let http = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(420);
    let mut expired = false;
    while Instant::now() < deadline {
        let resp = http
            .get(format!("{LIVE_GATEWAY}/v1/live-sessions/{sid}"))
            .send()
            .await?;
        if let Ok(body) = resp.json::<serde_json::Value>().await
            && body["state"].as_str() == Some("expired")
        {
            expired = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert!(expired, "unclaimed closed session should be expired");
    let _ = token;
    Ok(())
});

// 7. Retention sweep does NOT delete a claimed (awaiting) session.
handoff_test!(retention_sweep_preserves_claimed, {
    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let _ = submit(&sid, &token, serde_json::json!({})).await?; // -> awaiting_close_and_process

    // A claimed session is never in `closed` state; the reaper must skip it.
    tokio::time::sleep(Duration::from_secs(10)).await;

    let http = reqwest::Client::new();
    let resp = http
        .get(format!("{LIVE_GATEWAY}/v1/live-sessions/{sid}"))
        .send()
        .await?;
    let body: serde_json::Value = resp.json().await?;
    assert_eq!(
        body["state"].as_str().unwrap(),
        "awaiting_close_and_process",
        "claimed session not expired"
    );

    let seq = send_audio(&mut ws, 0, 20, 10).await;
    close_stream(&mut ws, seq).await;
    Ok(())
});

// 8. Webhook delivery on a live-submitted job.
handoff_test!(webhook_delivery_on_submit, {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let webhook_url = format!("{}/webhook", server.uri());

    let (sid, token) = create_session().await?;
    let mut ws = connect_stream(&sid, &token).await?;
    let seq = send_audio(&mut ws, 0, 20, 10).await;
    close_stream(&mut ws, seq).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let (status, body) = submit(
        &sid,
        &token,
        serde_json::json!({ "webhook_url": webhook_url }),
    )
    .await?;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    let job_id = body["job_id"].as_str().unwrap().to_string();

    let result = poll_result(&job_id, Duration::from_secs(300)).await?;
    assert_eq!(result["job_id"].as_str().unwrap(), job_id);

    // The webhook should have been delivered by finalize-worker.
    let received_requests = server.received_requests().await.unwrap();
    assert!(
        received_requests.iter().any(|r| r.url.path() == "/webhook"),
        "webhook delivered"
    );
    Ok(())
});
