//! Escalate-reconcile handler: passthrough for `escalation_width == 0`.
//!
//! Includes an idempotency guard so re-delivery of an already-processed job
//! skips segment clearing while still fanning out a [`SpeakerLabelMessage`].

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::Segment;
use sap_queue::messages::{EscalateReconcileMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_SPEAKER_LABEL;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use tracing::info;

/// Process one escalate-reconcile message.
///
/// When `escalation_width == 0` the pipeline runs in passthrough mode:
/// segments are read from the job hash, all escalate-reconcile fields are
/// cleared (`escalated=false`, `agreement_score=None`,
/// `flagged_for_review=false`, `hypotheses=None`), the full segment list is
/// written back, and a [`SpeakerLabelMessage`] is enqueued on
/// [`Q_SPEAKER_LABEL`] with no speaker source.
///
/// An idempotency guard checks the `escalate_reconcile_done` flag before
/// clearing. If already set the handler still enqueues a downstream message
/// (harmless duplicate) so the pipeline does not stall, but skips the
/// segment-clearing work.
///
/// # Errors
///
/// Returns an error if reading segments, storing them, or enqueueing the
/// downstream message fails.
pub async fn process(
    conn: &ConnectionManager,
    msg: &EscalateReconcileMessage,
) -> Result<()> {
    let job_id = msg.job_id.to_string();

    let mut guard_state = JobState::new(conn.clone());
    let done: Option<String> = guard_state
        .hget(&job_id, "escalate_reconcile_done")
        .await
        .context("read escalate_reconcile_done flag")?;
    if done.as_deref() == Some("1") {
        info!(
            job_id = %job_id,
            "escalate-reconcile already done, skipping clearing"
        );
        let mut producer = StreamProducer::new(conn.clone());
        producer
            .enqueue(
                Q_SPEAKER_LABEL,
                &SpeakerLabelMessage {
                    job_id: msg.job_id,
                    speaker_source: None,
                },
            )
            .await
            .context("enqueue speaker-label (replay)")?;
        return Ok(());
    }

    if msg.escalation_width == 0 {
        let mut job_state = JobState::new(conn.clone());
        let segments = job_state
            .get_segments(&job_id)
            .await
            .context("read segments")?;
        let cleared: Vec<Segment> = segments
            .into_iter()
            .map(|mut segment| {
                segment.escalated = false;
                segment.agreement_score = None;
                segment.flagged_for_review = false;
                segment.hypotheses = None;
                segment
            })
            .collect();

        let json =
            serde_json::to_string(&cleared).context("serialize cleared segments")?;
        let job_key = format!("job:{job_id}");
        let mut write_conn = conn.clone();
        cmd("HSET")
            .arg(&job_key)
            .arg("segments")
            .arg(&json)
            .query_async::<_, i64>(&mut write_conn)
            .await
            .context("store cleared segments")?;
    }

    let mut producer = StreamProducer::new(conn.clone());
    producer
        .enqueue(
            Q_SPEAKER_LABEL,
            &SpeakerLabelMessage {
                job_id: msg.job_id,
                speaker_source: None,
            },
        )
        .await
        .context("enqueue speaker-label")?;

    let mut done_state = JobState::new(conn.clone());
    done_state
        .hsetnx_done(&job_id, "escalate_reconcile")
        .await
        .context("set escalate_reconcile_done flag")?;

    info!(job_id = %job_id, "escalate-reconcile passthrough complete");
    Ok(())
}
