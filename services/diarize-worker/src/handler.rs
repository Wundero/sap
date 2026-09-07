//! Diarize message handler — real diarization via HTTP client with fan-in logic.

use std::collections::HashSet;

use anyhow::{Context, Result};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_model::diarization::{DiarizationClient, DiarizationTurn};
use sap_queue::messages::DiarizeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;
use tracing::{debug, info};

/// Process an incoming `DiarizeMessage`:
///
/// 1. Idempotency guard: if `diarize_done == "1"`, skip the model call but
///    still run the fan-in gate.
/// 2. Read the full raw audio bytes from `audio_path` (fatal on failure).
/// 3. Diarize via the injected `DiarizationClient` (fatal on failure).
/// 4. Store `diarization_result` (bare turns array) and
///    `detected_speaker_count` in the job hash.
/// 5. Check the fan-in gate: if `transcribe` is also done, enqueue
///    `q:align-merge`.
/// 6. Mark `diarize_done` for idempotency.
pub async fn process(
    msg: DiarizeMessage,
    client: &dyn DiarizationClient,
    conn: &mut ConnectionManager,
) -> Result<()> {
    let job_id_str = msg.job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    // Idempotency guard: check diarize_done
    let done: Option<String> = conn
        .hget(&job_key, "diarize_done")
        .await
        .context("check diarize_done")?;
    if done.as_deref() == Some("1") {
        info!(job_id = %job_id_str, "diarize already done, skipping model call");
        // Still run FanInGate — HSETNX handles exactly-once
        let mut gate = FanInGate::new(conn.clone());
        gate.check_and_enqueue(
            &job_id_str,
            "diarize",
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await
        .context("fanin check_and_enqueue (idempotent)")?;
        return Ok(());
    }

    // 1. Read full raw audio bytes — fatal for diarization
    let audio_bytes = std::fs::read(&msg.audio_path)
        .with_context(|| format!("failed to read audio from {}", msg.audio_path))?;
    debug!(job_id = %job_id_str, bytes = audio_bytes.len(), "audio bytes read");

    // 2. Diarize via model service — fatal on failure
    let turns = client
        .diarize(
            &audio_bytes,
            msg.num_speakers.as_ref().and_then(|r| r.min),
            msg.num_speakers.as_ref().and_then(|r| r.max),
        )
        .await
        .map_err(|e| anyhow::anyhow!("diarization failed: {e}"))?;
    info!(job_id = %job_id_str, turns = turns.len(), "diarization complete");

    // 3. Store result (bare turns array) and detected speaker count
    let turns_json = serde_json::to_string(&turns).context("serialize diarization result")?;
    cmd("HSET")
        .arg(&job_key)
        .arg("diarization_result")
        .arg(&turns_json)
        .query_async::<_, i64>(conn)
        .await
        .context("HSET diarization_result")?;

    let speaker_count = unique_speaker_count(&turns);
    cmd("HSET")
        .arg(&job_key)
        .arg("detected_speaker_count")
        .arg(speaker_count.to_string())
        .query_async::<_, i64>(conn)
        .await
        .context("HSET detected_speaker_count")?;
    info!(job_id = %job_id_str, speaker_count, "stored diarization result");

    // 4. Fan-in gate check
    let mut gate = FanInGate::new(conn.clone());
    let triggered = gate
        .check_and_enqueue(
            &job_id_str,
            "diarize",
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await
        .context("fanin check_and_enqueue")?;

    if triggered {
        info!(job_id = %job_id_str, "fan-in triggered: enqueued q:align-merge");
    } else {
        debug!(job_id = %job_id_str, "fan-in not yet complete: waiting for transcribe");
    }

    // 5. Mark diarize done for idempotency guard
    conn.hset_nx::<_, _, _, u32>(&job_key, "diarize_done", "1")
        .await
        .context("hsetnx diarize_done")?;

    Ok(())
}

/// Count the number of unique speaker labels across the turns.
fn unique_speaker_count(turns: &[DiarizationTurn]) -> usize {
    turns
        .iter()
        .map(|turn| turn.speaker.as_str())
        .collect::<HashSet<_>>()
        .len()
}
