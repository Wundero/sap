//! Integration tests for align-merge-worker.
//!
//! Uses real Redis. Run with `--test-threads=1`.

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, Segment};
use sap_queue::messages::EscalateReconcileMessage;
use sap_queue::streams::Q_ESCALATE_RECONCILE;

async fn get_test_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
    client.get_connection_manager().await.unwrap()
}

async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
    }
}

/// Read the first pending message from a stream (used to verify enqueue).
async fn read_stream_message(conn: &mut ConnectionManager, stream_key: &str) -> Option<String> {
    let opts = redis::streams::StreamReadOptions::default();
    let reply: redis::streams::StreamReadReply = conn
        .xread_options(&[stream_key], &["0-0"], &opts)
        .await
        .unwrap();
    if reply.keys.is_empty() {
        return None;
    }
    let entry = &reply.keys[0].ids[0];
    let data: String = entry.get("data").unwrap();
    Some(data)
}

#[tokio::test]
async fn test_merge_stores_segments_and_enqueues_next_stage() {
    let mut conn = get_test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");

    // Given: populated job hash with diarization + transcription results
    let diarization_json = r#"[
        {"start": 0.5, "end": 3.2, "speaker": "SPEAKER_00"},
        {"start": 3.5, "end": 7.0, "speaker": "SPEAKER_01"}
    ]"#;
    let transcription_json = r#"{
        "text": "stub transcript text",
        "language": "en",
        "segments": [
            {"start": 0.0, "end": 7.0, "text": "stub transcript text"}
        ]
    }"#;

    cmd("HSET")
        .arg(&job_key)
        .arg("diarization_result")
        .arg(diarization_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(&job_key)
        .arg("transcription_result")
        .arg(transcription_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();

    // When: handler called
    align_merge_worker::handler::handle_merge(&mut conn, &job_id.to_string())
        .await
        .expect("handle_merge should succeed");

    // Then: segments stored in job hash
    let segments_json: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("segments")
        .query_async(&mut conn)
        .await
        .unwrap();
    let segments_json = segments_json.expect("segments should be present in job hash");
    let segments: Vec<Segment> =
        serde_json::from_str(&segments_json).expect("segments should deserialize");

    assert_eq!(segments.len(), 1, "should produce exactly one merged segment");
    let seg = &segments[0];
    assert!((seg.start - 0.5).abs() < 0.001, "start should be 0.5 (first turn start)");
    assert!((seg.end - 7.0).abs() < 0.001, "end should be 7.0 (last turn end)");
    assert_eq!(seg.speaker.cluster_id, "SPEAKER_00");
    assert_eq!(seg.language, "en");
    assert_eq!(seg.text, "stub transcript text");
    assert!((seg.confidence - 0.99).abs() < 0.001, "confidence should be 0.99");
    assert!(!seg.escalated, "escalated should be false");
    assert!(seg.agreement_score.is_none(), "agreement_score should be None");
    assert!(!seg.flagged_for_review, "flagged_for_review should be false");
    assert!(seg.hypotheses.is_none(), "hypotheses should be None");

    // Then: Q_ESCALATE_RECONCILE enqueued with expected message
    let data = read_stream_message(&mut conn, Q_ESCALATE_RECONCILE)
        .await
        .expect("escalate-reconcile message should be enqueued");
    let escalate_msg: EscalateReconcileMessage =
        serde_json::from_str(&data).expect("should deserialize EscalateReconcileMessage");
    assert_eq!(
        uuid::Uuid::from(escalate_msg.job_id),
        uuid::Uuid::from(job_id),
        "job_id should match"
    );
    assert_eq!(escalate_msg.escalation_width, 0);
    assert!(escalate_msg.escalation_threshold.is_none());
    assert!(escalate_msg.qa_flag_threshold.is_none());

    // Cleanup
    cleanup(
        &mut conn,
        &[&job_key, Q_ESCALATE_RECONCILE],
    )
    .await;
}

#[tokio::test]
async fn test_merge_empty_diarization_no_crash() {
    let mut conn = get_test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");

    // Given: empty diarization turns + stub transcript
    let diarization_json = "[]";
    let transcription_json = r#"{
        "text": "stub text",
        "language": "en",
        "segments": []
    }"#;

    cmd("HSET")
        .arg(&job_key)
        .arg("diarization_result")
        .arg(diarization_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(&job_key)
        .arg("transcription_result")
        .arg(transcription_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();

    // When: handler called with empty data
    align_merge_worker::handler::handle_merge(&mut conn, &job_id.to_string())
        .await
        .expect("handle_merge should not crash on empty data");

    // Then: empty segments stored (no crash)
    let segments_json: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("segments")
        .query_async(&mut conn)
        .await
        .unwrap();
    let segments_json = segments_json.expect("segments should be present");
    let segments: Vec<Segment> =
        serde_json::from_str(&segments_json).expect("segments should deserialize");
    assert!(segments.is_empty(), "empty diarization should produce empty segments");

    // Then: Q_ESCALATE_RECONCILE still enqueued (pipeline continues)
    let data = read_stream_message(&mut conn, Q_ESCALATE_RECONCILE)
        .await
        .expect("escalate-reconcile should be enqueued even for empty segments");
    let escalate_msg: EscalateReconcileMessage =
        serde_json::from_str(&data).expect("should deserialize EscalateReconcileMessage");
    assert_eq!(escalate_msg.escalation_width, 0);

    // Cleanup
    cleanup(
        &mut conn,
        &[&job_key, Q_ESCALATE_RECONCILE],
    )
    .await;
}
