//! Finalize handler: assembles `TranscriptResult`, stores it, publishes
//! via pub/sub, fires a best-effort webhook delivery, and enqueues
//! `q:enrollment-update` for high-confidence in-cluster speaker matches.

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, SpeakerSource, TranscriptResult, TranscriptionRequest};
use sap_core::usage::{UsageAccumulator, UsageContext, UsageStatus};
use sap_queue::messages::{EnrollmentUpdateMessage, FinalizeMessage, SpeakerMatchRecord};
use sap_queue::streams::Q_ENROLLMENT_UPDATE;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use sap_redis::pubsub::CompletionBridge;
use std::time::Duration;
use tracing::{Instrument, debug, info, warn};

/// Default enrollment confidence floor used when the request does not override it.
const DEFAULT_ENROLLMENT_CONFIDENCE_FLOOR: f64 = 0.95;

/// Process a [`FinalizeMessage`] and complete the job.
///
/// 1. Read segments from `JobState`
/// 2. Assemble [`TranscriptResult`] (dominant language, duration)
/// 3. Store result + set status to `"completed"`
/// 4. Publish via [`CompletionBridge`]
/// 5. Spawn webhook delivery (fire-and-forget)
/// 6. Record usage metrics and, when a [`sap_usage::UsageRecorder`] is
///    supplied, write a `usage_events` row (best-effort)
///
/// # Errors
///
/// Returns an error if segment reads, result storage, or pub/sub publish
/// fails. Webhook and usage-write failures are logged but never propagated.
pub async fn handle(
    conn: ConnectionManager,
    redis_url: &str,
    msg: &FinalizeMessage,
    recorder: Option<&sap_usage::UsageRecorder>,
) -> anyhow::Result<()> {
    let job_id_str = msg.job_id.to_string();
    let span = sap_otel::span("finalize", &job_id_str, &msg.usage_context);
    handle_inner(conn, redis_url, msg, recorder)
        .instrument(span)
        .await
}

async fn handle_inner(
    conn: ConnectionManager,
    redis_url: &str,
    msg: &FinalizeMessage,
    recorder: Option<&sap_usage::UsageRecorder>,
) -> anyhow::Result<()> {
    let job_id_str = msg.job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    // Atomic idempotency guard: HSETNX finalize_done = "1"
    // Returns 1 if newly set (first time), 0 if already existed
    let is_first: u32 = {
        let mut c = conn.clone();
        cmd("HSETNX")
            .arg(&job_key)
            .arg("finalize_done")
            .arg("1")
            .query_async(&mut c)
            .await?
    };

    if is_first == 0 {
        // Already finalized — skip work but still publish pub/sub
        tracing::info!(
            job_id = %job_id_str,
            "finalize already done, skipping result assembly but publishing completion"
        );
        let mut state = JobState::new(conn.clone());
        if let Ok(Some(result)) = state.get_result(&job_id_str).await {
            let mut bridge = CompletionBridge::new(conn.clone(), redis_url);
            bridge.publish_completion(&job_id_str, &result).await?;
        }
        return Ok(());
    }

    let mut state = JobState::new(conn.clone());

    // Total run duration: intake `created_at` wall-clock, else summed stages.
    let created_at: Option<String> = state.hget(&job_id_str, "created_at").await?;
    let total_duration = total_run_duration(created_at.as_deref(), &msg.usage);

    // Terminal status/error, overridden from the job's own state fields.
    let job_status: Option<String> = state.hget(&job_id_str, "status").await?;
    let job_error: Option<String> = state.hget(&job_id_str, "error_message").await?;
    let mut usage = msg.usage.clone();
    match job_status.as_deref() {
        Some("failed") => {
            usage.status = UsageStatus::Failed;
            usage.error_message = job_error;
        }
        Some("cancelled") => usage.status = UsageStatus::Cancelled,
        _ => {}
    }

    let meter = sap_otel::usage_meter();
    meter.record_pipeline_duration(&job_id_str, &msg.usage_context, total_duration);
    if usage.escalations > 0 {
        meter.record_escalations(&job_id_str, &msg.usage_context, usage.escalations);
    }
    if usage.status == UsageStatus::Failed {
        meter.record_failure(&job_id_str, &msg.usage_context);
    }

    let mut segments = state.get_segments(&job_id_str).await?;
    debug!(job_id = %job_id_str, count = segments.len(), "read segments for finalize");

    // Post-processing passes (§12.3–§12.5, §14): premade-mode merge,
    // find/replace, keyterm annotation, and filler filtration. Tolerant to a
    // missing or malformed `request_json` — treated as an all-defaults no-op.
    let request_json: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("request_json")
        .query_async(&mut conn.clone())
        .await?;
    crate::postprocess::postprocess(request_json.as_deref(), &mut segments);

    let dominant_language = compute_dominant_language(&segments);
    let duration_seconds = segments.iter().map(|s| s.end).fold(0.0, f64::max);

    let result = TranscriptResult {
        job_id: msg.job_id,
        segments,
        dominant_language,
        duration_seconds,
        completed_at: chrono::Utc::now(),
    };

    state.set_result(&job_id_str, &result).await?;
    state.set_status(&job_id_str, "completed").await?;

    let mut bridge = CompletionBridge::new(conn.clone(), redis_url);
    bridge.publish_completion(&job_id_str, &result).await?;
    info!(job_id = %job_id_str, "job finalized, completion published");

    if let Some(ref webhook_url) = msg.webhook_url {
        let result_clone = result.clone();
        let url = webhook_url.clone();
        tokio::spawn(async move {
            crate::webhook::deliver_webhook(&url, &result_clone).await;
        });
        debug!(job_id = %job_id_str, url = %webhook_url, "webhook delivery spawned");
    }

    let enroll_conn = conn.clone();
    let enroll_job_id = msg.job_id;
    tokio::spawn(async move {
        if let Err(error) = fire_enrollment_updates(&enroll_conn, &enroll_job_id).await {
            warn!(job_id = %enroll_job_id, %error, "enrollment update enqueue failed");
        }
    });

    if let Some(recorder) = recorder {
        let run_id = uuid::Uuid::parse_str(&job_id_str)?;
        let event = sap_usage::UsageEvent::from_accumulator(
            run_id,
            sap_usage::EventType::Job,
            &msg.usage_context,
            &usage,
            total_duration,
        );
        // `record` already logs a warning and bumps the failure counter on
        // error; a usage-write failure must never fail the finalize stage.
        let _ = recorder.record(&event).await;
    }

    Ok(())
}

fn total_run_duration(created_at: Option<&str>, usage: &UsageAccumulator) -> Duration {
    if let Some(created) = created_at.and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok()) {
        let elapsed = chrono::Utc::now().signed_duration_since(created.with_timezone(&chrono::Utc));
        if let Ok(duration) = elapsed.to_std() {
            return duration;
        }
    }
    usage.stage_durations.values().copied().sum()
}

/// Fire-and-forget enqueue of `q:enrollment-update` messages for in-cluster
/// matches at or above the enrollment confidence floor.
async fn fire_enrollment_updates(conn: &ConnectionManager, job_id: &JobId) -> anyhow::Result<()> {
    let job_key = format!("job:{job_id}");
    let matches_json: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("speaker_matches")
        .query_async(&mut conn.clone())
        .await?;
    let Some(matches_json) = matches_json else {
        return Ok(());
    };
    let Ok(matches) = serde_json::from_str::<Vec<SpeakerMatchRecord>>(&matches_json) else {
        return Ok(());
    };

    let request_json: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("request_json")
        .query_async(&mut conn.clone())
        .await?;
    let floor = request_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<TranscriptionRequest>(s).ok())
        .and_then(|r| r.speaker_source)
        .and_then(|source| match source {
            SpeakerSource::InCluster {
                enrollment_confidence_floor,
                ..
            } => enrollment_confidence_floor,
            _ => None,
        })
        .unwrap_or(DEFAULT_ENROLLMENT_CONFIDENCE_FLOOR);

    let mut producer = StreamProducer::new(conn.clone());
    for record in matches {
        let (Some(speaker_id), Some(segment_audio_path), Some(confidence)) = (
            record.speaker_id,
            record.segment_audio_path,
            record.confidence,
        ) else {
            continue;
        };
        if confidence < floor {
            continue;
        }
        producer
            .enqueue(
                Q_ENROLLMENT_UPDATE,
                &EnrollmentUpdateMessage {
                    job_id: *job_id,
                    speaker_id,
                    segment_audio_path,
                    confidence,
                    usage_context: UsageContext::default(),
                    usage: UsageAccumulator::default(),
                },
            )
            .await?;
    }
    Ok(())
}

/// Return the most common language across segments, or `None` if empty.
fn compute_dominant_language(segments: &[sap_core::types::Segment]) -> Option<String> {
    use std::collections::HashMap;
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for segment in segments {
        *counts.entry(&segment.language).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by_key(|&(_, count)| count)
        .map(|(lang, _)| lang.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_core::types::{Segment, SpeakerCluster};

    fn seg(lang: &str) -> Segment {
        Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: lang.to_string(),
            text: "test".into(),
            confidence: 0.9,
            escalated: false,
            escalation_failed: false,
            snr: None,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        }
    }

    #[test]
    fn dominant_language_picks_most_common() {
        let segments = vec![seg("en"), seg("en"), seg("fr"), seg("en"), seg("es")];
        assert_eq!(compute_dominant_language(&segments).as_deref(), Some("en"));
    }

    #[test]
    fn dominant_language_empty_returns_none() {
        let segments: Vec<Segment> = vec![];
        assert_eq!(compute_dominant_language(&segments), None);
    }

    #[test]
    fn dominant_language_single_segment() {
        let segments = vec![seg("ja")];
        assert_eq!(compute_dominant_language(&segments).as_deref(), Some("ja"));
    }

    #[test]
    fn dominant_language_tie_returns_one() {
        let segments = vec![seg("en"), seg("en"), seg("fr"), seg("fr")];
        let lang = compute_dominant_language(&segments);
        assert!(lang.as_deref() == Some("en") || lang.as_deref() == Some("fr"));
    }
}
