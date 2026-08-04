//! Idempotency tests for transcribe-worker — handler skips stub on redelivery.

use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use redis::cmd;
use sap_core::types::JobId;
use sap_queue::messages::TranscribeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;

mod handler {
    pub use transcribe_worker::handler::process;
}

async fn get_test_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

async fn cleanup_keys(conn: &mut ConnectionManager, keys: &[String]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
    }
}

async fn stream_len(conn: &mut ConnectionManager, stream: &str) -> usize {
    cmd("XLEN")
        .arg(stream)
        .query_async(conn)
        .await
        .unwrap_or(0)
}

#[tokio::test]
async fn test_idempotent_handler_skips_transcription_on_redelivery() {
    // Given: diarize already completed
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let mut conn = get_test_conn().await;
    let _: () = cmd("DEL")
        .arg(Q_ALIGN_MERGE)
        .query_async(&mut conn)
        .await
        .unwrap();

    // Pre-set diarize_done so fan-in triggers on first transcribe
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .expect("hset diarize_done");

    let msg = TranscribeMessage {
        job_id,
        audio_path: "/tmp/idem-test.wav".into(),
        keyterms: None,
    };

    // When: first call — transcribe_done not set, stub should be generated
    let mut c1 = conn.clone();
    handler::process(msg.clone(), &mut c1)
        .await
        .expect("process first call");

    // Then: transcription_result stored
    let result1: String = conn
        .hget(&job_key, "transcription_result")
        .await
        .expect("hget transcription_result first call");
    let parsed1: serde_json::Value =
        serde_json::from_str(&result1).expect("parse first result");
    assert_eq!(parsed1["text"], "stub transcript");
    assert_eq!(parsed1["language"], "en");

    // Then: transcribe_done = "1"
    let done1: Option<String> = conn
        .hget(&job_key, "transcribe_done")
        .await
        .expect("hget transcribe_done first call");
    assert_eq!(done1.as_deref(), Some("1"));

    // Then: exactly one downstream entry
    let len1 = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len1, 1, "first call enqueues downstream");

    // When: second call (simulating redelivery) — should skip stub, call FanInGate
    let mut c2 = conn.clone();
    handler::process(msg, &mut c2)
        .await
        .expect("process second call");

    // Then: transcription_result unchanged (stub not regenerated)
    let result2: String = conn
        .hget(&job_key, "transcription_result")
        .await
        .expect("hget transcription_result second call");
    assert_eq!(
        result1, result2,
        "transcription_result unchanged on redelivery"
    );

    // Then: downstream still exactly one entry (FanInGate idempotent)
    let len2 = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len2, 1, "second call does not duplicate downstream entry");

    // Cleanup
    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}
