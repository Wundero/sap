//! Align-merge handler: reads diarization + transcription results,
//! merges into Segments, stores in job hash, enqueues next stage.

use crate::merge::{self, DiarizationTurn, StubTranscript};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use redis::cmd;
use sap_queue::messages::EscalateReconcileMessage;
use sap_queue::streams::Q_ESCALATE_RECONCILE;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use tracing::info;

/// Handle an align-merge message for a given job.
///
/// Reads `diarization_result` and `transcription_result` from the job hash,
/// parses them, merges into `Vec<Segment>`, stores the result via
/// [`JobState::append_segments`], and enqueues an
/// [`EscalateReconcileMessage`] to `Q_ESCALATE_RECONCILE`.
///
/// # Errors
///
/// Returns an error if any Redis operation fails or if stored data cannot
/// be deserialized.
pub async fn handle_merge(
    conn: &mut ConnectionManager,
    job_id: &str,
) -> anyhow::Result<()> {
    let job_key = format!("job:{job_id}");

    let done: Option<String> = conn.hget(&job_key, "align_merge_done").await?;
    if done.as_deref() == Some("1") {
        info!(
            job_id = %job_id,
            "align-merge already done, skipping merge"
        );
        let escalate_msg = EscalateReconcileMessage {
            job_id: sap_core::types::JobId(
                uuid::Uuid::parse_str(job_id).unwrap_or_else(|_| uuid::Uuid::nil()),
            ),
            escalation_width: 0,
            escalation_threshold: None,
            qa_flag_threshold: None,
        };
        let mut producer = StreamProducer::new(conn.clone());
        producer
            .enqueue(Q_ESCALATE_RECONCILE, &escalate_msg)
            .await?;
        return Ok(());
    }

    // Read diarization_result from job hash
    let diarization_raw: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("diarization_result")
        .query_async(conn)
        .await?;

    // Read transcription_result from job hash
    let transcription_raw: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("transcription_result")
        .query_async(conn)
        .await?;

    // Parse diarization turns
    let diarization_turns: Vec<DiarizationTurn> = match diarization_raw {
        Some(ref raw) => serde_json::from_str(raw)?,
        None => Vec::new(),
    };

    // Parse stub transcript
    let transcript: StubTranscript = match transcription_raw {
        Some(ref raw) => serde_json::from_str(raw)?,
        None => StubTranscript {
            text: String::new(),
            language: "en".into(),
            segments: Vec::new(),
        },
    };

    // Merge into segments
    let segments = merge::merge_segments(&diarization_turns, &transcript);
    let segment_count = segments.len();
    info!(
        job_id = %job_id,
        segment_count = segment_count,
        "merged segments from diarization and transcription"
    );

    // Store segments in job hash
    let mut state = JobState::new(conn.clone());
    state.append_segments(job_id, &segments).await?;

    // Enqueue next stage
    let escalate_msg = EscalateReconcileMessage {
        job_id: sap_core::types::JobId(
            uuid::Uuid::parse_str(job_id).unwrap_or_else(|_| uuid::Uuid::nil()),
        ),
        escalation_width: 0,
        escalation_threshold: None,
        qa_flag_threshold: None,
    };

    let mut producer = StreamProducer::new(conn.clone());
    producer
        .enqueue(Q_ESCALATE_RECONCILE, &escalate_msg)
        .await?;

    info!(
        job_id = %job_id,
        "enqueued escalate-reconcile message"
    );

    state.hsetnx_done(job_id, "align_merge").await?;

    Ok(())
}
