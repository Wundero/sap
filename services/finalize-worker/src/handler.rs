//! Finalize handler: assembles `TranscriptResult`, stores it, publishes
//! via pub/sub, fires a best-effort webhook delivery, and enqueues
//! `q:enrollment-update` for high-confidence in-cluster speaker matches.

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, Segment, SpeakerSource, TranscriptResult, TranscriptionRequest};
use sap_queue::messages::{EnrollmentUpdateMessage, FinalizeMessage, SpeakerMatchRecord};
use sap_queue::streams::Q_ENROLLMENT_UPDATE;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use sap_redis::pubsub::CompletionBridge;
use tracing::{debug, info, warn};

/// Default enrollment confidence floor used when the request does not override it.
const DEFAULT_ENROLLMENT_CONFIDENCE_FLOOR: f64 = 0.95;

/// Process a [`FinalizeMessage`] and complete the job.
///
/// 1. Read segments from `JobState`
/// 2. Assemble [`TranscriptResult`] (dominant language, duration)
/// 3. Store result + set status to `"completed"`
/// 4. Publish via [`CompletionBridge`]
/// 5. Spawn webhook delivery (fire-and-forget)
///
/// # Errors
///
/// Returns an error if segment reads, result storage, or pub/sub publish
/// fails. Webhook failure is logged but never propagated.
pub async fn handle(
    conn: ConnectionManager,
    redis_url: &str,
    msg: &FinalizeMessage,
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

    let mut segments = state.get_segments(&job_id_str).await?;
    debug!(job_id = %job_id_str, count = segments.len(), "read segments for finalize");

    // Post-processing pass 1 of 4: request find/replace (§12.3). Tolerant to
    // a missing or malformed `request_json` — treated as no find/replace,
    // mirroring the all-defaults behavior of other post-processing passes.
    let request_json: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("request_json")
        .query_async(&mut conn.clone())
        .await?;
    if let Some(request_json) = request_json {
        find_replace_pass(&request_json, &mut segments);
    }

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

    Ok(())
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
                },
            )
            .await?;
    }
    Ok(())
}

/// Apply the request's `find_replace` directives to `segments` (§12.3).
///
/// Malformed JSON, a missing request, or an absent `find_replace` list is a
/// no-op, mirroring the all-defaults behavior of other post-processing
/// passes.
fn find_replace_pass(request_json: &str, segments: &mut [Segment]) {
    let Ok(request) = serde_json::from_str::<TranscriptionRequest>(request_json) else {
        return;
    };
    let Some(entries) = request.find_replace.as_deref() else {
        return;
    };
    crate::find_replace::apply_find_replace(segments, Some(entries));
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

    fn seg_text(lang: &str, text: &str) -> Segment {
        let mut segment = seg(lang);
        segment.text = text.to_string();
        segment
    }

    #[test]
    fn find_replace_pass_applies_request_entries() {
        // Given a request carrying a find/replace directive
        let request_json = r#"{"audio_path":"x","find_replace":[{"key":"acme","value":"ACME Corp","replace":true}]}"#;
        let mut segments = vec![seg_text("en", "hello acme here")];
        // When the pass runs
        find_replace_pass(request_json, &mut segments);
        // Then the segment text is rewritten and the match recorded
        assert_eq!(segments[0].text, "hello ACME Corp here");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!(keyterms.len(), 1);
        assert_eq!(keyterms[0].key, "acme");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (6, 10));
    }

    #[test]
    fn find_replace_pass_tolerates_malformed_json() {
        let mut segments = vec![seg_text("en", "keep me")];
        // When fed invalid JSON
        find_replace_pass("{not json", &mut segments);
        // Then segments are untouched
        assert_eq!(segments[0].text, "keep me");
        assert!(segments[0].keyterms.is_none());
    }

    #[test]
    fn find_replace_pass_noop_without_find_replace() {
        // Given a request without find_replace entries
        let request_json = r#"{"audio_path":"x"}"#;
        let mut segments = vec![seg_text("en", "keep me")];
        // When the pass runs
        find_replace_pass(request_json, &mut segments);
        // Then segments are untouched
        assert_eq!(segments[0].text, "keep me");
        assert!(segments[0].keyterms.is_none());
    }
}
