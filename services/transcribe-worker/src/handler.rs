//! Transcribe handler — stub transcription with fan-in gate logic.

use anyhow::Result;
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use sap_queue::messages::TranscribeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;
use tracing::info;

/// Process a transcribe message: store stub transcription result in job hash,
/// then perform fan-in check with the diarize stage. If both stages are done,
/// enqueue an [`AlignMergeMessage`] onto the downstream queue exactly once.
///
/// Idempotency: if `transcribe_done` is already set in the job hash, the stub
/// transcription is skipped. The fan-in gate is still called so that exactly-once
/// semantics are preserved on redelivery (FanInGate uses HSETNX internally).
pub async fn process(msg: TranscribeMessage, conn: &mut ConnectionManager) -> Result<()> {
    let job_key = format!("job:{}", msg.job_id);
    let job_id_str = msg.job_id.to_string();

    let done: Option<String> = conn.hget(&job_key, "transcribe_done").await?;
    if done.as_deref() == Some("1") {
        info!(job_id = %job_id_str, "transcribe already done, skipping stub");
        FanInGate::new(conn.clone())
            .check_and_enqueue(
                &job_id_str,
                "transcribe",
                &["diarize", "transcribe"],
                Q_ALIGN_MERGE,
            )
            .await?;
        return Ok(());
    }

    // Stub transcription result
    let stub = serde_json::json!({
        "text": "stub transcript",
        "tokens": [
            {"text": "stub", "confidence": 0.99},
            {"text": "transcript", "confidence": 0.99}
        ],
        "language": "en",
        "segments": [
            {"start": 0.0, "end": 1.0, "text": "stub transcript"}
        ]
    });

    // Store transcription result in job hash
    redis::cmd("HSET")
        .arg(&job_key)
        .arg("transcription_result")
        .arg(serde_json::to_string(&stub)?)
        .query_async::<_, ()>(conn)
        .await?;

    FanInGate::new(conn.clone())
        .check_and_enqueue(
            &job_id_str,
            "transcribe",
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await?;

    redis::cmd("HSETNX")
        .arg(&job_key)
        .arg("transcribe_done")
        .arg("1")
        .query_async::<_, u32>(conn)
        .await?;

    Ok(())
}
