//! Diarize message handler — stub diarization with fan-in logic.

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::cmd;
use redis::AsyncCommands;
use sap_queue::messages::DiarizeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;
use serde::Serialize;
use tracing::{debug, info};

/// A single diarization turn produced by the stub.
#[derive(Debug, Serialize)]
struct DiarizationTurn {
    start: f64,
    end: f64,
    speaker: String,
}

/// Process an incoming `DiarizeMessage`:
///
/// 1. Read the audio file duration via `hound`.
/// 2. Create a stub diarization result with one turn (`SPEAKER_00`).
/// 3. Store the result in the job hash.
/// 4. Check the fan-in gate: if `transcribe` is also done, enqueue `q:align-merge`.
pub async fn process(
    msg: DiarizeMessage,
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

    // 1. Read audio duration
    let duration = read_audio_duration(&msg.audio_path)
        .with_context(|| format!("failed to read audio duration from {}", msg.audio_path))?;
    debug!(job_id = %job_id_str, duration, "audio duration read");

    // 2. Create stub diarization result (store turns array, not wrapper object)
    let turns = vec![DiarizationTurn {
        start: 0.0,
        end: duration,
        speaker: "SPEAKER_00".into(),
    }];
    let stub_json = serde_json::to_string(&turns).context("serialize stub diarization result")?;

    // 3. Store diarization result in job hash
    cmd("HSET")
        .arg(&job_key)
        .arg("diarization_result")
        .arg(&stub_json)
        .query_async::<_, i64>(conn)
        .await
        .context("HSET diarization_result")?;
    info!(job_id = %job_id_str, "stored stub diarization result");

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

    // Mark diarize done for idempotency guard
    conn.hset_nx::<_, _, _, u32>(&job_key, "diarize_done", "1")
        .await
        .context("hsetnx diarize_done")?;

    Ok(())
}

/// Read the duration in seconds of a WAV file using `hound`.
fn read_audio_duration(path: &str) -> Result<f64> {
    let reader = hound::WavReader::open(path).context("open WAV file")?;
    let spec = reader.spec();
    let num_samples = reader.len();
    let duration = num_samples as f64 / f64::from(spec.sample_rate);
    Ok(duration)
}
