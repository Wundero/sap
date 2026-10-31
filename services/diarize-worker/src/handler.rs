//! Diarize message handler — real diarization via HTTP client with fan-in logic.

use std::collections::HashSet;
use std::time::Instant;

use anyhow::{Context, Result};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_model::diarization::DiarizationClient;
use sap_queue::messages::DiarizeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;
use serde::Serialize;
use tracing::{Instrument, debug, info};

/// A diarization turn as persisted to the job hash's `diarization_result`.
///
/// Single-channel turns omit `channel` entirely (byte-compatible with the
/// pre-multi-channel format); multi-channel turns carry their zero-based
/// channel index.
#[derive(Debug, Clone, Serialize)]
struct StoredTurn {
    start: f64,
    end: f64,
    speaker: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<i32>,
}

/// Process an incoming `DiarizeMessage`:
///
/// 1. Idempotency guard: if `diarize_done == "1"`, skip the model call but
///    still run the fan-in gate.
/// 2. Diarize each channel independently (or the single top-level audio path).
/// 3. Store `diarization_result` (bare turns array) and
///    `detected_speaker_count` in the job hash.
/// 4. Check the fan-in gate: if `transcribe` is also done, enqueue
///    `q:align-merge`.
/// 5. Mark `diarize_done` for idempotency.
pub async fn process(
    mut msg: DiarizeMessage,
    client: &dyn DiarizationClient,
    conn: &mut ConnectionManager,
) -> Result<()> {
    let job_id_str = msg.job_id.to_string();
    let job_key = format!("job:{job_id_str}");
    let stage_start = Instant::now();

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
            &msg.usage_context,
            &msg.usage,
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await
        .context("fanin check_and_enqueue (idempotent)")?;
        return Ok(());
    }

    let span = sap_otel::span("diarize", &job_id_str, &msg.usage_context);
    let work = async {
        // 1. Diarize: per-channel when `msg.channels` is set, else the single
        //    top-level audio path (unchanged single-channel behavior).
        let model_start = Instant::now();
        let (stored_turns, audio_bytes) = diarize(&msg, client).await?;
        let model_elapsed = model_start.elapsed();

        let audio_seconds = stored_turns.iter().map(|turn| turn.end).fold(0.0, f64::max);

        msg.usage
            .record_model("diarization", "", audio_seconds, audio_bytes, model_elapsed);
        sap_otel::usage_meter().record_model(
            &job_id_str,
            &msg.usage_context,
            "diarization",
            "",
            audio_seconds,
            audio_bytes,
            model_elapsed,
        );
        info!(job_id = %job_id_str, turns = stored_turns.len(), "diarization complete");

        // 2. Store result (bare turns array) and detected speaker count
        let turns_json =
            serde_json::to_string(&stored_turns).context("serialize diarization result")?;
        cmd("HSET")
            .arg(&job_key)
            .arg("diarization_result")
            .arg(&turns_json)
            .query_async::<_, i64>(conn)
            .await
            .context("HSET diarization_result")?;

        let speaker_count = unique_speaker_count(&stored_turns);
        cmd("HSET")
            .arg(&job_key)
            .arg("detected_speaker_count")
            .arg(speaker_count.to_string())
            .query_async::<_, i64>(conn)
            .await
            .context("HSET detected_speaker_count")?;
        info!(job_id = %job_id_str, speaker_count, "stored diarization result");

        // 3. Fan-in gate check
        let mut gate = FanInGate::new(conn.clone());
        let triggered = gate
            .check_and_enqueue(
                &job_id_str,
                "diarize",
                &msg.usage_context,
                &msg.usage,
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

        // 4. Mark diarize done for idempotency guard
        conn.hset_nx::<_, _, _, u32>(&job_key, "diarize_done", "1")
            .await
            .context("hsetnx diarize_done")?;

        Ok::<(), anyhow::Error>(())
    };
    work.instrument(span).await?;

    let total_elapsed = stage_start.elapsed();
    msg.usage.record_stage("diarize", total_elapsed);
    sap_otel::usage_meter().record_stage(&job_id_str, &msg.usage_context, "diarize", total_elapsed);

    Ok(())
}

/// Run diarization for a message, producing the stored-turn list and the total
/// audio bytes read.
///
/// When `msg.channels` is `Some`, each channel's WAV is diarized independently
/// and its turns are namespaced `ch{i}_{original}` with `channel = Some(i)`.
/// When `None`, the single `audio_path` is diarized as today, yielding turns
/// with `channel = None`. A failure on any channel fails the whole stage.
async fn diarize(
    msg: &DiarizeMessage,
    client: &dyn DiarizationClient,
) -> Result<(Vec<StoredTurn>, u64)> {
    match &msg.channels {
        Some(channels) => {
            let mut all = Vec::new();
            let mut total_bytes: u64 = 0;
            for (i, channel) in channels.iter().enumerate() {
                let audio_bytes = std::fs::read(&channel.audio_path).with_context(|| {
                    format!("failed to read channel audio from {}", channel.audio_path)
                })?;
                total_bytes += audio_bytes.len() as u64;
                let turns = client
                    .diarize(
                        &audio_bytes,
                        channel.num_speakers.as_ref().and_then(|r| r.min),
                        channel.num_speakers.as_ref().and_then(|r| r.max),
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("diarization failed for channel {i}: {e}"))?;
                for turn in turns {
                    all.push(StoredTurn {
                        start: turn.start,
                        end: turn.end,
                        speaker: format!("ch{i}_{}", turn.speaker),
                        channel: Some(i as i32),
                    });
                }
            }
            Ok((all, total_bytes))
        }
        None => {
            let audio_bytes = std::fs::read(&msg.audio_path)
                .with_context(|| format!("failed to read audio from {}", msg.audio_path))?;
            debug!(bytes = audio_bytes.len(), "audio bytes read");
            let turns = client
                .diarize(
                    &audio_bytes,
                    msg.num_speakers.as_ref().and_then(|r| r.min),
                    msg.num_speakers.as_ref().and_then(|r| r.max),
                )
                .await
                .map_err(|e| anyhow::anyhow!("diarization failed: {e}"))?;
            let total_bytes = audio_bytes.len() as u64;
            Ok((
                turns
                    .into_iter()
                    .map(|turn| StoredTurn {
                        start: turn.start,
                        end: turn.end,
                        speaker: turn.speaker,
                        channel: None,
                    })
                    .collect(),
                total_bytes,
            ))
        }
    }
}

/// Count the number of unique speaker labels across the turns.
fn unique_speaker_count(turns: &[StoredTurn]) -> usize {
    turns
        .iter()
        .map(|turn| turn.speaker.as_str())
        .collect::<HashSet<_>>()
        .len()
}
