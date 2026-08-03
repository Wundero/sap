//! Integration tests for the escalate-reconcile worker (width=0 passthrough).
//!
//! Requires a local Redis at `redis://127.0.0.1:6379`.

use redis::aio::ConnectionManager;
use redis::cmd;
use redis::streams::StreamReadReply;
use sap_core::types::{Hypothesis, JobId, Segment, SpeakerCluster};
use sap_queue::messages::{EscalateReconcileMessage, SpeakerLabelMessage};
use sap_queue::streams::{Q_ESCALATE_RECONCILE, Q_SPEAKER_LABEL};
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;

/// Connect to the local test Redis instance.
async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

/// Build a segment with escalate fields populated (the state align-merge leaves behind).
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
    }
}

/// Read the next message from a stream using a fresh consumer group.
async fn read_one(
    conn: &mut ConnectionManager,
    stream: &str,
    group: &str,
) -> StreamReadReply {
    let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "reader")
        .await
        .expect("consumer");
    consumer
        .next_message(2000)
        .await
        .expect("read")
        .expect("message present")
}

/// Clean up Redis keys after a test.
async fn clean(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap_or(());
    }
}

#[tokio::test]
async fn width_zero_clears_escalate_fields_and_fans_out() {
    // Given: a job hash populated with escalated segments
    let job_id = JobId::new();
    let original = escalated_segment();
    let mut conn = redis_conn().await;
    let mut job_state = JobState::new(conn.clone());
    job_state
        .append_segments(&job_id.to_string(), std::slice::from_ref(&original))
        .await
        .expect("seed segments");

    // Given: an escalate-reconcile message with width=0
    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 0,
        escalation_threshold: Some(0.05),
        qa_flag_threshold: Some(0.70),
    };

    // When: handler processes it
    let result = escalate_reconcile_worker::handler::process(&conn, &msg).await;

    // Then: handler succeeded
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    // Then: segments in job hash have escalate fields cleared
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read back segments");
    assert_eq!(stored.len(), 1, "one segment preserved");
    let seg = &stored[0];
    assert!(!seg.escalated, "escalated cleared");
    assert_eq!(seg.agreement_score, None, "agreement_score cleared");
    assert!(!seg.flagged_for_review, "flagged_for_review cleared");
    assert_eq!(seg.hypotheses, None, "hypotheses cleared");

    // Then: original data preserved
    assert_eq!(seg.start, original.start, "start preserved");
    assert_eq!(seg.end, original.end, "end preserved");
    assert_eq!(seg.speaker, original.speaker, "speaker preserved");
    assert_eq!(seg.language, original.language, "language preserved");
    assert_eq!(seg.text, original.text, "text preserved");
    assert_eq!(seg.confidence, original.confidence, "confidence preserved");

    // Then: q:speaker-label enqueued with speaker_source None
    let reply = read_one(&mut conn, Q_SPEAKER_LABEL, "test_width_zero_speaker").await;
    let entry = &reply.keys[0].ids[0];
    let data: String = entry.get("data").expect("data field");
    let label_msg: SpeakerLabelMessage = serde_json::from_str(&data).expect("deserialize");
    assert_eq!(label_msg.job_id, job_id);
    assert_eq!(label_msg.speaker_source, None, "no speaker source in passthrough");

    // Cleanup
    clean(&mut conn, &[Q_SPEAKER_LABEL, Q_ESCALATE_RECONCILE, &format!("job:{job_id}")]).await;
}
