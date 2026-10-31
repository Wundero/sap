//! Idempotency tests for the escalate-reconcile worker.
//!
//! Requires a local Redis at `redis://127.0.0.1:6379`. Run with
//! `--test-threads=1` because the tests share Redis stream keys.

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{Hypothesis, JobId, Segment, SpeakerCluster};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_model::asr_secondary::HttpAsrSecondaryClient;
use sap_model::asr_tertiary::SherpaOnnxTertiaryClient;
use sap_queue::messages::{EscalateReconcileMessage, SpeakerLabelMessage};
use sap_queue::streams::{Q_ESCALATE_RECONCILE, Q_SPEAKER_LABEL};
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;

async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

fn escalated_segment() -> Segment {
    Segment {
        start: 1.25,
        end: 3.5,
        speaker: SpeakerCluster {
            cluster_id: "spk_01".into(),
            label: Some("SPEAKER_01".into()),
            confidence: Some(0.92),
        },
        language: "en".into(),
        text: "let us discuss the roadmap".into(),
        confidence: 0.71,
        escalated: true,
        escalation_failed: false,
        snr: None,
        agreement_score: Some(0.4),
        flagged_for_review: true,
        hypotheses: Some(vec![
            Hypothesis {
                model: "primary".into(),
                text: "let us discuss the roadmap".into(),
                confidence: 0.71,
            },
            Hypothesis {
                model: "secondary".into(),
                text: "let's discuss the roadmap".into(),
                confidence: 0.55,
            },
        ]),
        contested_spans: None,
        channel: None,
        keyterms: None,
    }
}

async fn read_one(conn: &mut ConnectionManager, stream: &str, group: &str) -> String {
    let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "reader")
        .await
        .expect("consumer");
    let reply = consumer
        .next_message(2000)
        .await
        .expect("read")
        .expect("message present");
    reply.keys[0].ids[0]
        .get::<String>("data")
        .expect("data field")
}

async fn clean(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap_or(());
    }
}

#[tokio::test]
async fn test_idempotent_handler_skips_clearing_on_redelivery() {
    let job_id = JobId::new();
    let original = escalated_segment();
    let mut conn = redis_conn().await;
    let mut job_state = JobState::new(conn.clone());
    job_state
        .append_segments(&job_id.to_string(), std::slice::from_ref(&original))
        .await
        .expect("seed segments");

    // width=0 never calls the clients, so dummy base URLs are safe.
    let client = HttpAsrSecondaryClient::new("http://127.0.0.1:9".into());
    let tertiary = SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into());
    let shared_volume = "/tmp/unused-escalate-volume";

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 0,
        escalation_threshold: Some(0.05),
        qa_flag_threshold: Some(0.70),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // First call: normal processing
    let result = escalate_reconcile_worker::handler::process(
        &conn,
        msg.clone(),
        &client,
        &tertiary,
        shared_volume,
    )
    .await;
    assert!(result.is_ok(), "first call failed: {:?}", result.err());

    // Segments cleared
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments after first call");
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].escalated, "escalated cleared by first call");

    // Q_SPEAKER_LABEL has 1 message
    let data1 = read_one(&mut conn, Q_SPEAKER_LABEL, "test_idem_s1").await;
    let label1: SpeakerLabelMessage = serde_json::from_str(&data1).expect("deserialize");
    assert_eq!(label1.job_id, job_id);

    // Re-populate with escalated segment (simulates re-delivery)
    let escalated2 = escalated_segment();
    job_state
        .append_segments(&job_id.to_string(), std::slice::from_ref(&escalated2))
        .await
        .expect("append escalated segment for re-delivery");

    // Second call: guard fires, skips clearing
    let result2 = escalate_reconcile_worker::handler::process(
        &conn,
        msg.clone(),
        &client,
        &tertiary,
        shared_volume,
    )
    .await;
    assert!(result2.is_ok(), "second call failed: {:?}", result2.err());

    // Segments NOT re-cleared — second segment keeps escalate fields
    let stored2 = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments after second call");
    assert_eq!(stored2.len(), 2, "two segments after append");
    assert!(!stored2[0].escalated, "first segment already cleared");
    assert!(
        stored2[1].escalated,
        "guard prevented re-clearing: second segment still escalated"
    );
    assert!(
        stored2[1].agreement_score.is_some(),
        "agreement_score preserved by guard"
    );
    assert!(
        stored2[1].flagged_for_review,
        "flagged_for_review preserved by guard"
    );
    assert!(
        stored2[1].hypotheses.is_some(),
        "hypotheses preserved by guard"
    );

    // Q_SPEAKER_LABEL has 2nd message (harmless duplicate)
    let data2 = read_one(&mut conn, Q_SPEAKER_LABEL, "test_idem_s2").await;
    let label2: SpeakerLabelMessage = serde_json::from_str(&data2).expect("deserialize");
    assert_eq!(label2.job_id, job_id);

    // Cleanup
    clean(
        &mut conn,
        &[
            Q_SPEAKER_LABEL,
            Q_ESCALATE_RECONCILE,
            &format!("job:{job_id}"),
        ],
    )
    .await;
}
