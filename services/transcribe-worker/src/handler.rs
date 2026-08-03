//! Transcribe handler — stub transcription with fan-in gate logic.

use anyhow::Result;
use redis::aio::ConnectionManager;
use sap_queue::messages::TranscribeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;

/// Process a transcribe message: store stub transcription result in job hash,
/// then perform fan-in check with the diarize stage. If both stages are done,
/// enqueue an [`AlignMergeMessage`] onto the downstream queue exactly once.
pub async fn process(msg: TranscribeMessage, conn: &mut ConnectionManager) -> Result<()> {
    let job_key = format!("job:{}", msg.job_id);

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

    // Fan-in check: mark transcribe_done, check if both stages complete
    FanInGate::new(conn.clone())
        .check_and_enqueue(
            &msg.job_id.to_string(),
            "transcribe",
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await?;

    Ok(())
}
