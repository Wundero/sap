//! Integration tests for the speaker-label worker passthrough handler.
//!
//! Uses a real Redis (docker compose) to exercise the handler against the
//! job hash and the `q:finalize` stream.

use std::sync::Arc;

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, Segment, SpeakerCluster};
use sap_queue::messages::{FinalizeMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_FINALIZE;
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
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

async fn read_finalize(conn: &mut ConnectionManager) -> FinalizeMessage {
    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_FINALIZE,
        "test-speaker-label-finalize",
        "c1",
    )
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
async fn clears_labels_preserves_clusters_and_forwards_webhook() {
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");
    seed_job(&mut conn, &job_key, true).await;

    // Enqueue through the real producer, then drive the handler directly.
    let mut producer = StreamProducer::new(conn.clone());
    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: None,
        num_speakers: None,
    };
    producer
        .enqueue("q:speaker-label", &msg)
        .await
        .expect("enqueue speaker-label message");
    handler::handle(conn.clone(), &msg, &deps())
        .await
        .expect("handler succeeds");

    // Labels cleared, confidence cleared, cluster_ids preserved, stored back.
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read stored segments");
    assert_eq!(stored.len(), 2, "both segments stored");
    assert!(stored[0].speaker.label.is_none(), "label cleared");
    assert!(stored[0].speaker.confidence.is_none(), "confidence cleared");
    assert!(stored[1].speaker.label.is_none(), "label cleared");
    assert!(stored[1].speaker.confidence.is_none(), "confidence cleared");
    assert_eq!(stored[0].speaker.cluster_id, "spk_0", "cluster preserved");
    assert_eq!(stored[1].speaker.cluster_id, "spk_1", "cluster preserved");

    // q:finalize enqueued with webhook_url propagated from the job hash.
    let finalize = read_finalize(&mut conn).await;
    assert_eq!(finalize.job_id, job_id);
    assert_eq!(
        finalize.webhook_url.as_deref(),
        Some(WEBHOOK),
        "webhook_url propagated"
    );

    cleanup(&mut conn, &[&job_key, "q:speaker-label", Q_FINALIZE]).await;
}

#[tokio::test]
async fn no_webhook_url_means_none_in_finalize_message() {
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");
    seed_job(&mut conn, &job_key, false).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: None,
        num_speakers: None,
    };
    handler::handle(conn.clone(), &msg, &deps())
        .await
        .expect("handler succeeds");

    let finalize = read_finalize(&mut conn).await;
    assert_eq!(finalize.job_id, job_id);
    assert!(finalize.webhook_url.is_none(), "webhook_url stays None");

    cleanup(&mut conn, &[&job_key, Q_FINALIZE]).await;
}
