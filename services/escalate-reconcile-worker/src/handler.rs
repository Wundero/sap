//! Escalate-reconcile handler.
//!
//! Reads segments from the job hash and either clears escalate-reconcile
//! fields (`escalation_width == 0` passthrough) or runs the secondary ASR
//! model on segments that fail the escalation gate (`escalation_width == 1`).
//!
//! An idempotency guard checks the `escalate_reconcile_done` flag before any
//! work. If already set, the handler still enqueues a downstream
//! [`SpeakerLabelMessage`] (harmless duplicate) so the pipeline does not stall,
//! but skips all segment processing.

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{Hypothesis, JobId, Segment, TranscriptionRequest};
use sap_model::asr_secondary::{AsrSecondaryClient, SecondaryTranscriptResult};
use sap_queue::messages::{EscalateReconcileMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_SPEAKER_LABEL;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use tracing::{info, warn};

use crate::gate::{should_escalate, DEFAULT_ESCALATION_THRESHOLD, DEFAULT_SNR_THRESHOLD_DB};
use crate::reconcile::reconcile_confidence_select;

/// Process one escalate-reconcile message.
///
/// # Errors
///
/// Returns an error if reading or storing job state, or enqueueing the
/// downstream message, fails.
pub async fn process(
    conn: &ConnectionManager,
    msg: &EscalateReconcileMessage,
    client: &dyn AsrSecondaryClient,
    shared_volume: &str,
) -> Result<()> {
    let job_id = msg.job_id.to_string();
    let job_key = format!("job:{job_id}");

    let mut guard_state = JobState::new(conn.clone());
    let done: Option<String> = guard_state
        .hget(&job_id, "escalate_reconcile_done")
        .await
        .context("read escalate_reconcile_done flag")?;
    if done.as_deref() == Some("1") {
        info!(
            job_id = %job_id,
            "escalate-reconcile already done, replaying speaker-label"
        );
        enqueue_speaker_label(conn, msg.job_id).await?;
        return Ok(());
    }

    let request_json: Option<String> = guard_state
        .hget(&job_id, "request_json")
        .await
        .context("read request_json")?;
    let (escalation_threshold, snr_threshold) = request_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<TranscriptionRequest>(s).ok())
        .map(|request| {
            (
                request
                    .escalation_threshold
                    .unwrap_or(DEFAULT_ESCALATION_THRESHOLD),
                request.snr_threshold.unwrap_or(DEFAULT_SNR_THRESHOLD_DB),
            )
        })
        .unwrap_or((DEFAULT_ESCALATION_THRESHOLD, DEFAULT_SNR_THRESHOLD_DB));

    let mut job_state = JobState::new(conn.clone());
    let segments = job_state
        .get_segments(&job_id)
        .await
        .context("read segments")?;

    let processed = if msg.escalation_width == 0 {
        segments
            .into_iter()
            .map(|mut segment| {
                segment.escalated = false;
                segment.escalation_failed = false;
                segment.agreement_score = None;
                segment.flagged_for_review = false;
                segment.hypotheses = None;
                segment
            })
            .collect()
    } else {
        let audio_path = format!("{shared_volume}/{job_id}/original.wav");
        let mut out = Vec::with_capacity(segments.len());
        for mut segment in segments {
            if should_escalate(
                segment.confidence,
                segment.snr,
                escalation_threshold,
                snr_threshold,
            ) {
                match transcribe_secondary(client, &audio_path, &segment).await {
                    Ok(secondary) => {
                        segment = reconcile_confidence_select(&segment, &secondary);
                    }
                    Err(err) => {
                        warn!(
                            job_id = %job_id,
                            start = segment.start,
                            error = %err,
                            "secondary transcription failed"
                        );
                        segment.escalated = true;
                        segment.escalation_failed = true;
                        segment.hypotheses = Some(vec![Hypothesis {
                            model: "asr-primary".into(),
                            text: segment.text.clone(),
                            confidence: segment.confidence,
                        }]);
                    }
                }
            } else {
                segment.escalated = false;
                segment.escalation_failed = false;
                segment.agreement_score = None;
                segment.flagged_for_review = false;
                segment.hypotheses = None;
            }
            out.push(segment);
        }
        out
    };

    let json = serde_json::to_string(&processed).context("serialize processed segments")?;
    let mut write_conn = conn.clone();
    cmd("HSET")
        .arg(&job_key)
        .arg("segments")
        .arg(&json)
        .query_async::<_, i64>(&mut write_conn)
        .await
        .context("store processed segments")?;

    enqueue_speaker_label(conn, msg.job_id).await?;

    let mut done_state = JobState::new(conn.clone());
    done_state
        .hsetnx_done(&job_id, "escalate_reconcile")
        .await
        .context("set escalate_reconcile_done flag")?;

    info!(job_id = %job_id, "escalate-reconcile complete");
    Ok(())
}

/// Read the original WAV for a job, slice out one segment, and transcribe it.
async fn transcribe_secondary(
    client: &dyn AsrSecondaryClient,
    audio_path: &str,
    segment: &Segment,
) -> Result<SecondaryTranscriptResult> {
    let audio = sap_audio::io::read_audio(audio_path)
        .map_err(|e| anyhow::anyhow!("read original audio {audio_path}: {e}"))?;
    let total = audio.samples.len();
    let start = ((segment.start * f64::from(audio.sample_rate)) as usize).min(total);
    let end = ((segment.end * f64::from(audio.sample_rate)) as usize).min(total);
    let start = start.min(end);

    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: audio.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer =
            hound::WavWriter::new(&mut cursor, spec).map_err(|e| anyhow::anyhow!("WAV writer: {e}"))?;
        for &sample in &audio.samples[start..end] {
            writer
                .write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .map_err(|e| anyhow::anyhow!("WAV sample write: {e}"))?;
        }
        writer.finalize().map_err(|e| anyhow::anyhow!("WAV finalize: {e}"))?;
    }
    let wav_bytes = cursor.into_inner();

    client
        .transcribe_segment(&wav_bytes, &segment.language)
        .await
        .map_err(anyhow::Error::msg)
}

/// Enqueue a [`SpeakerLabelMessage`] with no speaker source.
async fn enqueue_speaker_label(conn: &ConnectionManager, job_id: JobId) -> Result<()> {
    let mut producer = StreamProducer::new(conn.clone());
    producer
        .enqueue(
            Q_SPEAKER_LABEL,
            &SpeakerLabelMessage {
                job_id,
                speaker_source: None,
            },
        )
        .await
        .context("enqueue speaker-label")?;
    Ok(())
}
