//! Align-merge handler: reads diarization + transcription results,
//! merges into Segments, stores in job hash, enqueues next stage.

use crate::merge::{self, DiarizationTurn, SegmentTranscript, TranscriptionResult};
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::TranscriptionRequest;
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::{AlignMergeMessage, EscalateReconcileMessage};
use sap_queue::streams::Q_ESCALATE_RECONCILE;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use std::time::Instant;
use tracing::{Instrument, info};

/// Read a string field from the job hash, or `None` if unset.
async fn hget_string(
    conn: &mut ConnectionManager,
    key: &str,
    field: &str,
) -> anyhow::Result<Option<String>> {
    Ok(cmd("HGET")
        .arg(key)
        .arg(field)
        .query_async::<_, Option<String>>(conn)
        .await?)
}

/// Read the `escalation_width` from the stored `request_json`, defaulting to 0
/// when the field is absent or unparseable.
async fn read_escalation_width(conn: &mut ConnectionManager, job_key: &str) -> anyhow::Result<u8> {
    let raw = hget_string(conn, job_key, "request_json").await?;
    Ok(match raw {
        Some(s) => serde_json::from_str::<TranscriptionRequest>(&s)
            .map(|r| r.escalation_width.unwrap_or(0))
            .unwrap_or(0),
        None => 0,
    })
}

/// Read the SNR (dB) for a VAD segment from the job hash.
async fn read_segment_snr(
    conn: &mut ConnectionManager,
    job_key: &str,
    segment_id: usize,
) -> anyhow::Result<Option<f64>> {
    let field = format!("segment:{segment_id}:snr");
    let raw = hget_string(conn, job_key, &field).await?;
    Ok(raw.and_then(|s| s.parse::<f64>().ok()))
}

/// Enqueue an [`EscalateReconcileMessage`] to `Q_ESCALATE_RECONCILE`.
async fn enqueue_escalate(
    conn: &mut ConnectionManager,
    job_id: &str,
    escalation_width: u8,
    usage_context: &UsageContext,
    usage: &UsageAccumulator,
) -> anyhow::Result<()> {
    let msg = EscalateReconcileMessage {
        job_id: sap_core::types::JobId(
            uuid::Uuid::parse_str(job_id).unwrap_or_else(|_| uuid::Uuid::nil()),
        ),
        escalation_width,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: usage_context.clone(),
        usage: usage.clone(),
    };
    let mut producer = StreamProducer::new(conn.clone());
    producer.enqueue(Q_ESCALATE_RECONCILE, &msg).await?;
    Ok(())
}

/// Handle an align-merge message for a given job.
///
/// Reads `diarization_result`, `transcription_result`, and per-segment SNR
/// fields from the job hash, merges them into [`sap_core::types::Segment`]s,
/// stores the result via [`JobState::append_segments`], and enqueues an
/// [`EscalateReconcileMessage`] to `Q_ESCALATE_RECONCILE`.
///
/// Idempotent: if `align_merge_done` is already `"1"`, the merge is skipped and
/// only the escalate-reconcile message is re-enqueued.
///
/// The incoming message's `usage_context`/`usage` (merged diarize+transcribe
/// usage, plus this stage's `align_merge` duration) is forwarded on the
/// escalate-reconcile message.
///
/// # Errors
///
/// Returns an error if any Redis operation fails or if stored data cannot be
/// deserialized.
pub async fn handle_merge(
    conn: &mut ConnectionManager,
    msg: AlignMergeMessage,
) -> anyhow::Result<()> {
    let start = Instant::now();
    let job_id = msg.job_id.to_string();
    let ctx = msg.usage_context.clone();
    let span = sap_otel::span("align_merge", &job_id, &ctx);

    async move {
        let job_key = format!("job:{job_id}");

        // Idempotency guard: already merged → only re-enqueue next stage.
        if hget_string(conn, &job_key, "align_merge_done")
            .await?
            .as_deref()
            == Some("1")
        {
            info!(
                job_id = %job_id,
                "align-merge already done, re-enqueuing escalate-reconcile"
            );
            let width = read_escalation_width(conn, &job_key).await?;
            let mut usage = msg.usage.clone();
            let elapsed = start.elapsed();
            usage.record_stage("align_merge", elapsed);
            sap_otel::usage_meter().record_stage(
                &job_id,
                &msg.usage_context,
                "align_merge",
                elapsed,
            );
            enqueue_escalate(conn, &job_id, width, &msg.usage_context, &usage).await?;
            return Ok(());
        }

        // Diarization turns (bare JSON array).
        let turns: Vec<DiarizationTurn> =
            match hget_string(conn, &job_key, "diarization_result").await? {
                Some(raw) => serde_json::from_str(&raw)?,
                None => Vec::new(),
            };

        // Transcript segments, with SNR filled from per-segment job-hash fields.
        let mut transcripts: Vec<SegmentTranscript> =
            match hget_string(conn, &job_key, "transcription_result").await? {
                Some(raw) => serde_json::from_str::<TranscriptionResult>(&raw)?.segments,
                None => Vec::new(),
            };
        for transcript in &mut transcripts {
            transcript.snr = read_segment_snr(conn, &job_key, transcript.segment_id).await?;
        }

        let segments = merge::merge(&turns, &transcripts);
        info!(
            job_id = %job_id,
            segment_count = segments.len(),
            "merged segments from diarization and transcription"
        );

        let mut state = JobState::new(conn.clone());
        state.append_segments(&job_id, &segments).await?;

        let width = read_escalation_width(conn, &job_key).await?;
        let mut usage = msg.usage.clone();
        let elapsed = start.elapsed();
        usage.record_stage("align_merge", elapsed);
        sap_otel::usage_meter().record_stage(&job_id, &msg.usage_context, "align_merge", elapsed);
        enqueue_escalate(conn, &job_id, width, &msg.usage_context, &usage).await?;
        info!(job_id = %job_id, "enqueued escalate-reconcile message");

        state.hsetnx_done(&job_id, "align_merge").await?;

        Ok(())
    }
    .instrument(span)
    .await
}
