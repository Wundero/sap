//! Speaker-label passthrough handler.
//!
//! This phase implements the null-label passthrough: when no
//! [`SpeakerSource`] is configured the handler clears every segment's
//! speaker label and confidence (preserving the `cluster_id` assigned by
//! diarization), then forwards the job to the finalize queue.

use redis::aio::ConnectionManager;
use redis::cmd;
use redis::AsyncCommands;
use sap_core::types::Segment;
use sap_queue::messages::{FinalizeMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_FINALIZE;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use tracing::{debug, info};

/// Process a [`SpeakerLabelMessage`].
///
/// When `speaker_source` is `None`:
/// 1. Reads all segments from the job hash.
/// 2. Sets `speaker.label` and `speaker.confidence` to `None` on every
///    segment, leaving `speaker.cluster_id` untouched.
/// 3. Writes the updated segments back to the job hash.
/// 4. Reads the job's `webhook_url`.
/// 5. Enqueues a [`FinalizeMessage`] on [`Q_FINALIZE`].
///
/// A configured speaker source is not handled in this phase; the job is
/// still forwarded so the pipeline does not stall.
pub async fn handle(
    mut conn: ConnectionManager,
    msg: &SpeakerLabelMessage,
) -> anyhow::Result<()> {
    let job_id = msg.job_id.to_string();
    let job_key = format!("job:{job_id}");

    // Idempotency guard: if already processed, skip label clearing but still
    // forward to finalize so the pipeline does not stall on redelivery.
    let done: Option<String> = conn.hget(&job_key, "speaker_label_done").await?;
    if done.as_deref() == Some("1") {
        info!(
            job_id = %job_id,
            "speaker-label already done, skipping label clearing"
        );
        let mut producer = StreamProducer::new(conn.clone());
        let webhook_url: Option<String> = cmd("HGET")
            .arg(&job_key)
            .arg("webhook_url")
            .query_async(&mut conn)
            .await?;
        producer
            .enqueue(
                Q_FINALIZE,
                &FinalizeMessage {
                    job_id: msg.job_id,
                    webhook_url,
                },
            )
            .await?;
        return Ok(());
    }

    let mut state = JobState::new(conn.clone());
    let mut producer = StreamProducer::new(conn.clone());

    if msg.speaker_source.is_none() {
        let mut segments: Vec<Segment> = state.get_segments(&job_id).await?;
        for segment in &mut segments {
            segment.speaker.label = None;
            segment.speaker.confidence = None;
        }
        let json = serde_json::to_string(&segments)?;
        cmd("HSET")
            .arg(&job_key)
            .arg("segments")
            .arg(&json)
            .query_async::<_, i64>(&mut conn)
            .await?;
        debug!(
            job_id = %job_id,
            count = segments.len(),
            "cleared speaker labels (passthrough)"
        );
    }

    let webhook_url: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("webhook_url")
        .query_async(&mut conn)
        .await?;

    producer
        .enqueue(
            Q_FINALIZE,
            &FinalizeMessage {
                job_id: msg.job_id,
                webhook_url,
            },
        )
        .await?;

    // Mark speaker-label phase as done so redelivery is a no-op.
    cmd("HSETNX")
        .arg(&job_key)
        .arg("speaker_label_done")
        .arg("1")
        .query_async::<_, ()>(&mut conn)
        .await?;

    Ok(())
}
