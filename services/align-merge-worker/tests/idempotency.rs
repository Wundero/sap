//! Idempotency tests for align-merge-worker handler.
//!
//! Uses real Redis. Run with `--test-threads=1`.

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::Segment;
use sap_queue::messages::AlignMergeMessage;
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

async fn stream_len(conn: &mut ConnectionManager, stream_key: &str) -> i64 {
    cmd("XLEN").arg(stream_key).query_async(conn).await.unwrap()
}

async fn get_segments(conn: &mut ConnectionManager, job_key: &str) -> Vec<Segment> {
    let json: Option<String> = cmd("HGET")
        .arg(job_key)
        .arg("segments")
        .query_async(conn)
        .await
        .unwrap();
    match json {
        Some(s) => serde_json::from_str(&s).unwrap(),
        None => Vec::new(),
    }
}

/// Seed a two-turn, two-segment job hash in the new input formats.
async fn seed_job(conn: &mut ConnectionManager, job_key: &str) {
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
        .arg(job_key)
        .arg("diarization_result")
        .arg(diarization_json)
        .query_async::<_, i64>(conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(job_key)
        .arg("transcription_result")
        .arg(transcription_json)
        .query_async::<_, i64>(conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(job_key)
        .arg("request_json")
        .arg(request_json)
        .query_async::<_, i64>(conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn test_idempotent_handler_skips_merge_on_redelivery() {
    let mut conn = get_test_conn().await;
    let job_id = uuid::Uuid::new_v4();
    let job_key = format!("job:{job_id}");

    seed_job(&mut conn, &job_key).await;

    align_merge_worker::handler::handle_merge(&mut conn, align_msg(job_id))
        .await
        .expect("first handle_merge should succeed");

    let segments1 = get_segments(&mut conn, &job_key).await;
    assert_eq!(segments1.len(), 2, "first call should produce two segments");

    let stream_len1 = stream_len(&mut conn, Q_ESCALATE_RECONCILE).await;
    assert_eq!(
        stream_len1, 1,
        "first call should enqueue one escalate message"
    );

    let done1: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("align_merge_done")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        done1.as_deref(),
        Some("1"),
        "done flag should be set after first call"
    );

    align_merge_worker::handler::handle_merge(&mut conn, align_msg(job_id))
        .await
        .expect("second handle_merge should succeed (idempotent)");

    let segments2 = get_segments(&mut conn, &job_key).await;
    assert_eq!(
        segments2.len(),
        2,
        "second call should not re-append segments"
    );

    let stream_len2 = stream_len(&mut conn, Q_ESCALATE_RECONCILE).await;
    assert_eq!(
        stream_len2, 2,
        "second call should still enqueue escalate message"
    );

    let done2: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("align_merge_done")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(done2.as_deref(), Some("1"), "done flag should remain 1");

    cleanup(&mut conn, &[&job_key, Q_ESCALATE_RECONCILE]).await;
}

#[tokio::test]
async fn test_different_job_runs_normally() {
    let mut conn = get_test_conn().await;

    let done_job = uuid::Uuid::new_v4();
    let done_key = format!("job:{done_job}");

    let fresh_job = uuid::Uuid::new_v4();
    let fresh_key = format!("job:{fresh_job}");

    cmd("HSET")
        .arg(&done_key)
        .arg("align_merge_done")
        .arg("1")
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();

    let diarization_json = r#"[
        {"start": 1.0, "end": 4.0, "speaker": "SPEAKER_00"}
    ]"#;
    let transcription_json = r#"{
        "segments": [
            {"segment_id": 0, "start": 1.5, "end": 2.0, "text": "fresh job transcript", "language": "fr", "avg_confidence": 0.9}
        ],
        "dominant_language": "fr"
    }"#;

    cmd("HSET")
        .arg(&fresh_key)
        .arg("diarization_result")
        .arg(diarization_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();
    cmd("HSET")
        .arg(&fresh_key)
        .arg("transcription_result")
        .arg(transcription_json)
        .query_async::<_, i64>(&mut conn)
        .await
        .unwrap();

    align_merge_worker::handler::handle_merge(&mut conn, align_msg(fresh_job))
        .await
        .expect("fresh job should run full logic");

    let segments = get_segments(&mut conn, &fresh_key).await;
    assert_eq!(segments.len(), 1, "fresh job should produce one segment");
    assert_eq!(
        segments[0].language, "fr",
        "fresh job language should be fr"
    );

    let done_flag: Option<String> = cmd("HGET")
        .arg(&fresh_key)
        .arg("align_merge_done")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        done_flag.as_deref(),
        Some("1"),
        "fresh job should set done flag"
    );

    cleanup(&mut conn, &[&done_key, &fresh_key, Q_ESCALATE_RECONCILE]).await;
}
