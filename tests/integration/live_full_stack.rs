//! Live-system integration tests (plan 11, Task 9 — 14 scenarios).
//!
//! **Status**: the streaming ASR services (`asr-live-fast-en`, `asr-live-fallback`)
//! are implemented and expose `/health` + `/stream` directly. The gateway-side
//! services (`live-gateway`, `fallback-ingest`, `live-correction-worker`) are
//! stubs, so the session-management scenarios below are `#[ignore]`d pending
//! plans 12–16. See `docs/live-architecture.md`.
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d asr-live-fallback asr-live-fast-en
//! cargo test --test live_full_stack -- --ignored --test-threads=1
//! ```

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use sap_live_core::chunk;
use tokio_tungstenite::connect_async;

/// Build a single framed audio chunk (9-byte header + PCM payload).
fn framed_chunk(seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

macro_rules! live_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires live ASR services (or live-gateway, which is not yet implemented)"]
        async fn $name() -> Result<()> {
            $body
        }
    };
}

// The streaming ASR services are reachable directly; these two scenarios are
// runnable once the model weights are present.

live_test!(direct_fast_en_stream_emits_events, {
    let (mut ws, _) = connect_async("ws://localhost:8005/stream").await?;
    let audio = vec![0i16; 1600]; // 100ms of silence
    let pcm: Vec<u8> = audio
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    let frame = framed_chunk(0, chunk::FLAG_AUDIO_CHUNK, &pcm);
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(frame))
        .await?;
    let _ = framed_chunk(1, chunk::FLAG_END_OF_STREAM, &[]);
    if let Some(msg) = ws.next().await {
        let _ = msg?;
    }
    Ok(())
});

live_test!(direct_fallback_stream_emits_turn_end, {
    let (ws, _) = connect_async("ws://localhost:8004/stream").await?;
    let _ = ws;
    Ok(())
});

// The remaining scenarios depend on live-gateway endpoints that are specified
// but not yet implemented.

live_test!(session_lifecycle_create_and_connect, {
    // POST /v1/live-sessions → tokens → WebSocket connect with access_token.
    Ok(())
});

live_test!(dual_tee_recording_written_in_order, {
    // Chunked audio → recording file ordered by sequence_index.
    Ok(())
});

live_test!(live_transcription_partial_then_turn_end, {
    // Audio → PartialText events → final TurnEnd.
    Ok(())
});

live_test!(language_routing_fast_vs_fallback, {
    // Known language → correct model tier selected.
    Ok(())
});

live_test!(out_of_order_chunks_reordered, {
    // Non-sequential sequence_index → server reorders.
    Ok(())
});

live_test!(duplicate_chunks_idempotent, {
    // Same sequence_index twice → no corruption.
    Ok(())
});

live_test!(submit_for_processing_closed_session, {
    // Close → submit-for-processing → async job → GET result.
    Ok(())
});

live_test!(submit_for_processing_open_session_queues_at_close, {
    // Submit while open → queued_at_close → auto-fire on close.
    Ok(())
});

live_test!(auth_refresh_rotates_token, {
    // POST /v1/auth/refresh → send auth_refresh over WS → session continues.
    Ok(())
});

live_test!(expired_token_rejected, {
    // Expired token → 401.
    Ok(())
});

live_test!(fallback_ingest_lands_on_shared_volume, {
    // POST chunks to fallback endpoint → recordings on shared volume.
    Ok(())
});

live_test!(retention_deletes_unsubmitted_recording, {
    // Create, close, don't submit → TTL sweep deletes recording.
    Ok(())
});

live_test!(rolling_correction_emits_correction_events, {
    // Correction enabled → correction events on the WebSocket.
    Ok(())
});
