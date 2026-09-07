//! Fallback-ingest chunk flow end-to-end test (docker-gated).
//!
//! Exercises the server-side HTTP fallback ingest path against the live
//! stack: session creation via live-gateway, framed chunk uploads with Bearer
//! auth, watermark acks, contiguous flush to the shared volume, out-of-order
//! reordering, duplicate idempotency, session cross-check rejection, and
//! invalid-token rejection.
//!
//! Deployment requirements (all `#[ignore]`d — run explicitly):
//!
//! ```bash
//! # live-gateway:
//! SAP_AUTH_SECRET=<64-hex-chars> \
//!   docker compose -f docker/docker-compose.yml up -d live-gateway
//!
//! # fallback-ingest (same secret, audio root readable by the test process):
//! SAP_AUTH_SECRET=<same-64-hex-chars> PORT=3200 AUDIO_ROOT=/tmp/sap-audio \
//!   cargo run -p fallback-ingest
//!
//! # the test process reads the same shared volume:
//! AUDIO_ROOT=/tmp/sap-audio \
//!   cargo test --test live_full_cycle -- --ignored --test-threads=1
//! ```
//!
//! Both services must share the same `SAP_AUTH_SECRET` so tokens minted by
//! live-gateway validate in fallback-ingest, and the test process must be
//! able to read `<AUDIO_ROOT>/live/{session_id}/recording.raw` — the file
//! fallback-ingest appends flushed chunks to. The test defaults `AUDIO_ROOT`
//! to `/tmp/sap-audio` when the env var is unset.

use sap_live_core::chunk::FLAG_AUDIO_CHUNK;

const GATEWAY: &str = "http://localhost:8090";
const FALLBACK_INGEST: &str = "http://localhost:3200";

macro_rules! fallback_cycle_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires live-gateway + fallback-ingest (docker compose up)"]
        async fn $name() -> anyhow::Result<()> {
            $body
        }
    };
}

struct Session {
    session_id: String,
    access_token: String,
}

async fn create_session() -> anyhow::Result<Session> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{GATEWAY}/v1/live-sessions"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    let body: serde_json::Value = resp.json().await?;
    Ok(Session {
        session_id: body["session_id"].as_str().unwrap().to_string(),
        access_token: body["access_token"].as_str().unwrap().to_string(),
    })
}

/// Build a chunk frame: `[seq u32 BE][payload_len u32 BE][flags][payload]`.
fn frame(seq: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(FLAG_AUDIO_CHUNK);
    out.extend_from_slice(payload);
    out
}

fn recording_path(session_id: &str) -> std::path::PathBuf {
    let root = std::env::var("AUDIO_ROOT").unwrap_or_else(|_| "/tmp/sap-audio".to_string());
    std::path::PathBuf::from(root)
        .join("live")
        .join(session_id)
        .join("recording.raw")
}

async fn post_chunk(
    session_id: &str,
    token: &str,
    body: Vec<u8>,
) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{FALLBACK_INGEST}/v1/fallback-ingest/{session_id}/chunks"
        ))
        .bearer_auth(token)
        .body(body)
        .send()
        .await?;
    let status = resp.status();
    let body = resp.json().await.unwrap_or(serde_json::json!({}));
    Ok((status, body))
}

// Scenario 1 — in-order chunks flush contiguously; the watermark advances
// 1..10 and recording.raw holds all 10 payloads in order.
fallback_cycle_test!(fallback_ingest_chunk_flow, {
    let session = create_session().await?;

    for seq in 0..10_u32 {
        let (status, body) = post_chunk(
            &session.session_id,
            &session.access_token,
            frame(seq, &seq.to_be_bytes()),
        )
        .await?;
        assert_eq!(
            status,
            reqwest::StatusCode::OK,
            "chunk {seq} rejected: {body}"
        );
        assert_eq!(body["ack"], true);
        assert_eq!(body["watermark"].as_u64(), Some(u64::from(seq) + 1));
    }

    let recording = tokio::fs::read(recording_path(&session.session_id)).await?;
    let expected: Vec<u8> = (0..10_u32).flat_map(u32::to_be_bytes).collect();
    assert_eq!(
        recording, expected,
        "recording.raw must hold chunks 0..9 in order"
    );
    Ok(())
});

// Scenario 2 — out-of-order chunks are reordered before the contiguous flush.
fallback_cycle_test!(fallback_ingest_out_of_order, {
    let session = create_session().await?;

    for seq in (0..10_u32).rev() {
        let (status, body) = post_chunk(
            &session.session_id,
            &session.access_token,
            frame(seq, &seq.to_be_bytes()),
        )
        .await?;
        assert_eq!(
            status,
            reqwest::StatusCode::OK,
            "chunk {seq} rejected: {body}"
        );
    }

    let recording = tokio::fs::read(recording_path(&session.session_id)).await?;
    let expected: Vec<u8> = (0..10_u32).flat_map(u32::to_be_bytes).collect();
    assert_eq!(
        recording, expected,
        "recording.raw must hold chunks in seq order 0..9"
    );
    Ok(())
});

// Scenario 3 — a duplicate sequence index is skipped idempotently: the first
// payload wins and the duplicate never reaches the recording.
fallback_cycle_test!(fallback_ingest_duplicate_idempotent, {
    let session = create_session().await?;

    for seq in 0..=5_u32 {
        let (status, _) = post_chunk(
            &session.session_id,
            &session.access_token,
            frame(seq, &seq.to_be_bytes()),
        )
        .await?;
        assert_eq!(status, reqwest::StatusCode::OK);
    }
    // Re-send seq 5 with a poisoned payload; it must be dropped.
    let poisoned = [0xEE_u8; 4];
    let (status, _) = post_chunk(
        &session.session_id,
        &session.access_token,
        frame(5, &poisoned),
    )
    .await?;
    assert_eq!(status, reqwest::StatusCode::OK);

    let recording = tokio::fs::read(recording_path(&session.session_id)).await?;
    let expected: Vec<u8> = (0..=5_u32).flat_map(u32::to_be_bytes).collect();
    assert_eq!(
        recording, expected,
        "seq 5 payload must appear exactly once"
    );
    Ok(())
});

// Scenario 4 — a token minted for session A is refused on session B's URL.
fallback_cycle_test!(fallback_ingest_wrong_session_id_401, {
    let session_a = create_session().await?;
    let session_b = create_session().await?;

    let (status, body) = post_chunk(
        &session_b.session_id,
        &session_a.access_token,
        frame(0, &0_u32.to_be_bytes()),
    )
    .await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthorized");
    assert_eq!(body["reason"], "session_id_mismatch");
    Ok(())
});

// Scenario 5 — an invalid Bearer token is rejected with 401. Uses a
// deterministic `bogus` token instead of waiting out the deployment's TTL.
fallback_cycle_test!(fallback_ingest_auth_token_expired_401, {
    let session = create_session().await?;

    let (status, body) =
        post_chunk(&session.session_id, "bogus", frame(0, &0_u32.to_be_bytes())).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "unauthorized");
    Ok(())
});
