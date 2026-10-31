//! Idempotency tests for the speaker-label handler.
//!
//! Verifies that the `speaker_label_done` flag prevents re-processing on
//! redelivery while still forwarding to the finalize queue.

use std::sync::Arc;

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, Segment, SpeakerCluster};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::{FinalizeMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_FINALIZE;
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;
use speaker_label_worker::embedding::MockEmbeddingExtractor;
use speaker_label_worker::handler::{self, SpeakerLabelConfig, SpeakerLabelDeps};

fn deps() -> SpeakerLabelDeps {
    SpeakerLabelDeps {
        embedding: Arc::new(MockEmbeddingExtractor),
        pool: None,
        config: SpeakerLabelConfig::default(),
    }
}

const WEBHOOK: &str = "https://hooks.example.com/callback";

async fn test_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379").expect("open redis client");
    client
        .get_connection_manager()
        .await
        .expect("get connection manager")
}

fn segment_with_label(cluster_id: &str, label: &str, confidence: f64) -> Segment {
    Segment {
        start: 0.0,
        end: 1.2,
        speaker: SpeakerCluster {
            cluster_id: cluster_id.to_string(),
            label: Some(label.to_string()),
            confidence: Some(confidence),
        },
        language: "en".into(),
        text: "hello world".into(),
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

async fn seed_job(conn: &mut ConnectionManager, job_key: &str, with_webhook: bool) {
    let segments = vec![
        segment_with_label("spk_0", "Alice", 0.95),
        segment_with_label("spk_1", "Bob", 0.91),
    ];
    let json = serde_json::to_string(&segments).expect("serialize segments");
    let mut request = cmd("HSET");
    request.arg(job_key).arg("segments").arg(&json);
    if with_webhook {
        request.arg("webhook_url").arg(WEBHOOK);
    }
    let _: i64 = request.query_async(conn).await.expect("seed job hash");
}

/// Re-seed only the segments field (preserves `speaker_label_done`).
async fn reseed_segments(
    conn: &mut ConnectionManager,
    job_key: &str,
    label_0: &str,
    label_1: &str,
) {
    let segments = vec![
        segment_with_label("spk_0", label_0, 0.80),
        segment_with_label("spk_1", label_1, 0.70),
    ];
    let json = serde_json::to_string(&segments).expect("serialize segments");
    let _: i64 = cmd("HSET")
        .arg(job_key)
        .arg("segments")
        .arg(&json)
        .query_async(conn)
        .await
        .expect("reseed segments");
}

async fn read_finalize(conn: &mut ConnectionManager, consumer_num: u8) -> FinalizeMessage {
    let consumer_name = format!("test-idempotency-{consumer_num}");
    let mut consumer = StreamConsumer::new(conn.clone(), Q_FINALIZE, "c1", &consumer_name)
        .await
        .expect("create finalize consumer");
    let reply = consumer
        .next_message(2000)
        .await
        .expect("read finalize stream")
        .expect("finalize message enqueued");
    let entry = &reply.keys[0].ids[0];
    let data: String = entry.get("data").expect("data field");
    let finalize: FinalizeMessage =
        serde_json::from_str(&data).expect("deserialize finalize message");
    consumer
        .ack_message(&entry.id)
        .await
        .expect("ack finalize message");
    finalize
}

async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
    for key in keys {
        let _: () = cmd("DEL")
            .arg(key)
            .query_async(conn)
            .await
            .expect("del key");
    }
}

#[tokio::test]
async fn test_idempotent_handler_skips_label_clearing_on_redelivery() {
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");

    // ------------------------------------------------------------------
    // First call: handler clears labels and marks done.
    // ------------------------------------------------------------------
    seed_job(&mut conn, &job_key, true).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: None,
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    handler::handle(conn.clone(), msg.clone(), &deps())
        .await
        .expect("first handle succeeds");

    // Labels cleared, clusters preserved.
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read stored segments after first handle");
    assert_eq!(stored.len(), 2);
    assert!(
        stored[0].speaker.label.is_none(),
        "label cleared on first pass"
    );
    assert!(
        stored[0].speaker.confidence.is_none(),
        "confidence cleared on first pass"
    );
    assert_eq!(stored[0].speaker.cluster_id, "spk_0");
    assert_eq!(stored[1].speaker.cluster_id, "spk_1");

    // One finalize message enqueued.
    let finalize1 = read_finalize(&mut conn, 1).await;
    assert_eq!(finalize1.job_id, job_id);
    assert_eq!(finalize1.webhook_url.as_deref(), Some(WEBHOOK));

    // ------------------------------------------------------------------
    // Simulate redelivery: re-seed segments with different labels, then
    // call handler again. The guard must skip label clearing this time.
    // ------------------------------------------------------------------
    reseed_segments(&mut conn, &job_key, "Charlie", "Diana").await;

    handler::handle(conn.clone(), msg, &deps())
        .await
        .expect("second handle succeeds (idempotent)");

    let stored2 = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read stored segments after second handle");
    assert_eq!(stored2.len(), 2);
    // Labels MUST NOT be cleared – the guard skipped the clearing logic.
    assert_eq!(
        stored2[0].speaker.label.as_deref(),
        Some("Charlie"),
        "label preserved (guard blocked re-clearing)"
    );
    assert!(
        stored2[0].speaker.confidence.is_some(),
        "confidence preserved"
    );
    assert_eq!(
        stored2[1].speaker.label.as_deref(),
        Some("Diana"),
        "label preserved (guard blocked re-clearing)"
    );

    // Second finalize message enqueued (forwarded regardless).
    let finalize2 = read_finalize(&mut conn, 2).await;
    assert_eq!(finalize2.job_id, job_id);
    assert_eq!(finalize2.webhook_url.as_deref(), Some(WEBHOOK));

    cleanup(&mut conn, &[&job_key, Q_FINALIZE]).await;
}
