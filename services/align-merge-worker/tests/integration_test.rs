//! Integration tests for align-merge-worker.
//!
//! Uses real Redis. Run with `--test-threads=1`.

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::Segment;
use sap_queue::messages::{AlignMergeMessage, EscalateReconcileMessage};
use sap_queue::streams::Q_ESCALATE_RECONCILE;

fn align_msg(job_id: uuid::Uuid) -> AlignMergeMessage {
    AlignMergeMessage {
        job_id: sap_core::types::JobId(job_id),
        usage_context: Default::default(),
        usage: Default::default(),
    }
}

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
    let job_id = uuid::Uuid::new_v4();
    let job_key = format!("job:{job_id}");

    // Given: populated job hash with diarization + transcription + SNR + request
    let diarization_json = r#"[
        {"start": 0.0, "end": 2.0, "speaker": "SPEAKER_00"},
        {"start": 2.0, "end": 4.0, "speaker": "SPEAKER_01"}
    ]"#;
    let transcription_json = r#"{
        "segments": [
            {"segment_id": 0, "start": 0.2, "end": 0.4, "text": "hello", "language": "en", "avg_confidence": 0.9},
            {"segment_id": 1, "start": 2.2, "end": 2.4, "text": "world", "language": "en", "avg_confidence": 0.8}
        ],
        "dominant_language": "en"
    }"#;
    let request_json = r#"{"audio_path": "/tmp/test.wav", "escalation_width": 1}"#;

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
    cmd("HSET")
        .arg(&job_key)
        .arg("segment:0:snr")
        .arg("10.5")
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(&job_key)
        .arg("segment:1:snr")
        .arg("8.2")
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(&job_key)
        .arg("request_json")
        .arg(request_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();

    // When: handler called
    align_merge_worker::handler::handle_merge(&mut conn, align_msg(job_id))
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

    assert_eq!(
        segments.len(),
        2,
        "should produce one segment per non-empty turn"
    );

    let seg = &segments[0];
    assert!((seg.start - 0.0).abs() < 0.001, "first turn start");
    assert!((seg.end - 2.0).abs() < 0.001, "first turn end");
    assert_eq!(seg.speaker.cluster_id, "SPEAKER_00");
    assert_eq!(seg.language, "en");
    assert_eq!(seg.text, "hello");
    assert!((seg.confidence - 0.9).abs() < 0.001, "confidence");
    assert_eq!(seg.snr, Some(10.5), "snr read from segment:0:snr");
    assert!(!seg.escalated, "escalated should be false");
    assert!(
        seg.agreement_score.is_none(),
        "agreement_score should be None"
    );
    assert!(
        !seg.flagged_for_review,
        "flagged_for_review should be false"
    );
    assert!(seg.hypotheses.is_none(), "hypotheses should be None");

    let seg = &segments[1];
    assert!((seg.start - 2.0).abs() < 0.001, "second turn start");
    assert!((seg.end - 4.0).abs() < 0.001, "second turn end");
    assert_eq!(seg.speaker.cluster_id, "SPEAKER_01");
    assert_eq!(seg.text, "world");
    assert!((seg.confidence - 0.8).abs() < 0.001, "confidence");
    assert_eq!(seg.snr, Some(8.2), "snr read from segment:1:snr");

    // Then: Q_ESCALATE_RECONCILE enqueued with width passthrough
    let data = read_stream_message(&mut conn, Q_ESCALATE_RECONCILE)
        .await
        .expect("escalate-reconcile message should be enqueued");
    let escalate_msg: EscalateReconcileMessage =
        serde_json::from_str(&data).expect("should deserialize EscalateReconcileMessage");
    assert_eq!(
        uuid::Uuid::from(escalate_msg.job_id),
        job_id,
        "job_id should match"
    );
    assert_eq!(
        escalate_msg.escalation_width, 1,
        "escalation_width should passthrough from request_json"
    );
    assert!(escalate_msg.escalation_threshold.is_none());
    assert!(escalate_msg.qa_flag_threshold.is_none());

    // Cleanup
    cleanup(&mut conn, &[&job_key, Q_ESCALATE_RECONCILE]).await;
}

#[tokio::test]
async fn test_merge_empty_diarization_no_crash() {
    let mut conn = get_test_conn().await;
    let job_id = uuid::Uuid::new_v4();
    let job_key = format!("job:{job_id}");

    // Given: empty diarization turns + empty transcription segments
    let diarization_json = "[]";
    let transcription_json = r#"{"segments": [], "dominant_language": "en"}"#;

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
    align_merge_worker::handler::handle_merge(&mut conn, align_msg(job_id))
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
    assert!(
        segments.is_empty(),
        "empty diarization should produce empty segments"
    );

    // Then: Q_ESCALATE_RECONCILE still enqueued (pipeline continues)
    let data = read_stream_message(&mut conn, Q_ESCALATE_RECONCILE)
        .await
        .expect("escalate-reconcile should be enqueued even for empty segments");
    let escalate_msg: EscalateReconcileMessage =
        serde_json::from_str(&data).expect("should deserialize EscalateReconcileMessage");
    assert_eq!(
        escalate_msg.escalation_width, 0,
        "absent request_json defaults width to 0"
    );

    // Cleanup
    cleanup(&mut conn, &[&job_key, Q_ESCALATE_RECONCILE]).await;
}
