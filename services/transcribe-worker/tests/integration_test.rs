//! Integration tests for transcribe-worker — fan-in logic and stub result storage.

use redis::aio::ConnectionManager;
use redis::{AsyncCommands, cmd};
use sap_core::types::JobId;
use sap_queue::messages::{AlignMergeMessage, TranscribeMessage};
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;

mod handler {
    // Re-export the handler from the binary crate so tests can call it.
    // In a real binary crate, `src/handler.rs` is a private module. Tests under
    // `tests/` cannot import from the binary crate directly. Instead we inline
    // the handler logic in a small test-support module OR expose it via a lib.
    //
    // For this integration test we call `transcribe_worker::handler::process`.
    // The binary crate must expose `handler` as a public module via a `lib.rs`
    // OR we use the `[[test]]` harness with `harness = false` and `extern crate`.
    //
    // Strategy: the transcribe-worker crate will have a `lib.rs` that re-exports
    // the handler for testing. The binary main.rs remains the entry point.
    //
    // This import will work once lib.rs exists.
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

async fn read_stream_messages(
    conn: &mut ConnectionManager,
    stream: &str,
    count: usize,
) -> Vec<AlignMergeMessage> {
    let reply: redis::streams::StreamReadReply = conn
        .xread_options(&[stream], &["0"], &redis::streams::StreamReadOptions::default().count(count))
        .await
        .unwrap();
    let mut msgs = Vec::new();
    for key in &reply.keys {
        for entry in &key.ids {
            let data: Option<String> = entry.get("data");
            if let Some(data) = data {
                if let Ok(msg) = serde_json::from_str::<AlignMergeMessage>(&data) {
                    msgs.push(msg);
                }
            }
        }
    }
    msgs
}

#[tokio::test]
async fn test_fanin_diarize_first_then_transcribe_triggers_once() {
    // Given: diarize already completed (diarize_done = "1")
    // When: transcribe handler processes message
    // Then: Q_ALIGN_MERGE has exactly 1 entry with correct job_id

    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let mut conn = get_test_conn().await;
    // Clean upstream: purge any leftover entries from parallel tests
    let _: () = cmd("DEL").arg(Q_ALIGN_MERGE).query_async(&mut conn).await.unwrap();

    // Pre-set diarize_done to simulate diarize completing first
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .expect("hset diarize_done");

    let msg = TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: None,
    };

    // When: process transcribe message
    let mut handler_conn = conn.clone();
    handler::process(msg, &mut handler_conn)
        .await
        .expect("process");

    // Then: exactly one message on downstream
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one downstream entry expected, got {len}");

    let msgs = read_stream_messages(&mut conn, Q_ALIGN_MERGE, 1).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].job_id, job_id);

    // Cleanup
    cleanup_keys(
        &mut conn,
        &[job_key, Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn test_fanin_transcribe_first_then_diarize_triggers_once() {
    // Given: transcribe handler runs first (diarize not done yet)
    // When: diarize completes (simulated via FanInGate)
    // Then: Q_ALIGN_MERGE has exactly 1 entry

    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let mut conn = get_test_conn().await;
    let _: () = cmd("DEL").arg(Q_ALIGN_MERGE).query_async(&mut conn).await.unwrap();

    let msg = TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: None,
    };

    // When: transcribe handler runs (diarize_done not set)
    let mut handler_conn = conn.clone();
    handler::process(msg, &mut handler_conn)
        .await
        .expect("process transcribe");

    // Then: no downstream message yet (diarize not done)
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 0, "no downstream entry before diarize completes");

    // When: simulate diarize completing via FanInGate
    let mut gate = FanInGate::new(conn.clone());
    let triggered = gate
        .check_and_enqueue(
            &job_id_str,
            "diarize",
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await
        .expect("fanin diarize");
    assert!(triggered, "diarize should trigger downstream");

    // Then: exactly one downstream entry
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one downstream entry after both complete");

    let msgs = read_stream_messages(&mut conn, Q_ALIGN_MERGE, 1).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].job_id, job_id);

    // Cleanup
    cleanup_keys(
        &mut conn,
        &[job_key, Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn test_fanin_double_transcribe_idempotent() {
    // Given: diarize already completed
    // When: transcribe handler runs twice (simulating redelivery)
    // Then: only one downstream message, second call is a no-op

    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let mut conn = get_test_conn().await;
    let _: () = cmd("DEL").arg(Q_ALIGN_MERGE).query_async(&mut conn).await.unwrap();

    // Pre-set diarize_done
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .expect("hset diarize_done");

    let msg1 = TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: None,
    };

    // First call — should trigger downstream
    let mut handler_conn = conn.clone();
    handler::process(msg1.clone(), &mut handler_conn)
        .await
        .expect("process transcribe first time");

    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "first transcribe triggers downstream");

    // Second call (simulating redelivery) — must NOT trigger again
    let msg2 = TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: None,
    };
    // Verify msg2 is equivalent for the same job
    let _ = msg2;

    let mut handler_conn2 = conn.clone();
    handler::process(msg1, &mut handler_conn2)
        .await
        .expect("process transcribe second time");

    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "second transcribe is idempotent — still exactly one entry");

    // Cleanup
    cleanup_keys(
        &mut conn,
        &[job_key, Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn test_stub_transcription_result_stored_in_job_hash() {
    // Given: a TranscribeMessage for a new job
    // When: transcribe handler processes it
    // Then: job hash contains transcription_result with correct JSON shape

    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let mut conn = get_test_conn().await;
    let _: () = cmd("DEL").arg(Q_ALIGN_MERGE).query_async(&mut conn).await.unwrap();

    let msg = TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: Some(vec!["meeting".into(), "decision".into()]),
    };

    let mut handler_conn = conn.clone();
    handler::process(msg, &mut handler_conn)
        .await
        .expect("process");

    // Read transcription_result from job hash
    let result: String = conn
        .hget(&job_key, "transcription_result")
        .await
        .expect("hget transcription_result");

    let parsed: serde_json::Value =
        serde_json::from_str(&result).expect("parse transcription_result JSON");

    // Verify required fields and shape
    assert_eq!(parsed["text"], "stub transcript");
    assert_eq!(parsed["language"], "en");

    let tokens = &parsed["tokens"];
    assert!(tokens.is_array(), "tokens should be array");
    let tokens_arr = tokens.as_array().expect("tokens array");
    assert_eq!(tokens_arr.len(), 2);
    assert_eq!(tokens_arr[0]["text"], "stub");
    assert!((tokens_arr[0]["confidence"].as_f64().expect("f64") - 0.99).abs() < f64::EPSILON);
    assert_eq!(tokens_arr[1]["text"], "transcript");

    let segments = &parsed["segments"];
    assert!(segments.is_array(), "segments should be array");
    let segments_arr = segments.as_array().expect("segments array");
    assert_eq!(segments_arr.len(), 1);
    assert_eq!(segments_arr[0]["text"], "stub transcript");
    assert!((segments_arr[0]["start"].as_f64().expect("f64") - 0.0).abs() < f64::EPSILON);
    assert!((segments_arr[0]["end"].as_f64().expect("f64") - 1.0).abs() < f64::EPSILON);

    // Cleanup
    cleanup_keys(
        &mut conn,
        &[job_key, Q_ALIGN_MERGE.to_string()],
    )
    .await;
}
