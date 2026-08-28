//! Finalize handler: assembles `TranscriptResult`, stores it, publishes
//! via pub/sub, and fires a best-effort webhook delivery.

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::TranscriptResult;
use sap_queue::messages::FinalizeMessage;
use sap_redis::job_state::JobState;
use sap_redis::pubsub::CompletionBridge;
use tracing::{debug, info};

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

    let segments = state.get_segments(&job_id_str).await?;
    debug!(job_id = %job_id_str, count = segments.len(), "read segments for finalize");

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
