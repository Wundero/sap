use redis::aio::ConnectionManager;
use redis::cmd;
use redis::AsyncCommands;
use redis::streams::StreamReadReply;
use sap_audio::io;
use sap_queue::messages::PreprocessMessage;
use sap_queue::streams::{Q_DIARIZE, Q_TRANSCRIBE_PRIMARY};
use sap_redis::producer::StreamProducer;

/// Connect to the local test Redis instance.
async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client.get_connection_manager().await.expect("connection manager")
}

/// Clean up Redis keys after a test.
async fn clean(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap_or(());
    }
}

/// Read one message from a stream using XREAD (not consumer-group).
async fn read_stream_messages(
    conn: &mut ConnectionManager,
    stream: &str,
    count: usize,
) -> StreamReadReply {
    use redis::streams::StreamReadOptions;

    let opts = StreamReadOptions::default().count(count);
    conn.xread_options::<_, _, StreamReadReply>(&[stream], &["0-0"], &opts)
        .await
        .expect("xread")
}

#[tokio::test]
async fn test_idempotent_handler_skips_work_on_redelivery() {
    // Given: synthetic WAV with audible sine wave
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);

    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");
    let samples = io::generate_sine_wave(440.0, 16000, 0.5);
    io::write_wav(&audio_path, &samples, 16000).expect("write wav");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
    };

    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // When: first process call
    let result1 =
        preprocess_worker::handler::process(msg.clone(), shared_volume, &mut producer, &mut conn)
            .await;

    // Then: handler succeeded
    assert!(
        result1.is_ok(),
        "first handler returned error: {:?}",
        result1.err()
    );

    // Then: preprocess_done set to "1"
    let job_key = format!("job:{}", job_id);
    let preprocess_done: String = cmd("HGET")
        .arg(&job_key)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget preprocess_done");
    assert_eq!(preprocess_done, "1");

    // Then: segment files created
    let segments_dir = format!("{}/{}/segments", shared_volume, job_id);
    let seg_files: Vec<_> = std::fs::read_dir(&segments_dir)
        .expect("segments dir exists")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map_or(false, |ext| ext == "wav"))
        .collect();
    assert!(
        !seg_files.is_empty(),
        "expected at least one segment WAV in {segments_dir}"
    );

    // When: second process call with same message (simulating redelivery)
    let result2 =
        preprocess_worker::handler::process(msg, shared_volume, &mut producer, &mut conn).await;

    // Then: handler still returns Ok (skips work, fans out)
    assert!(
        result2.is_ok(),
        "second handler returned error: {:?}",
        result2.err()
    );

    // Then: preprocess_done still "1" (HSETNX was a no-op)
    let done_again: String = cmd("HGET")
        .arg(&job_key)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget preprocess_done after redelivery");
    assert_eq!(done_again, "1");

    // Then: Q_DIARIZE has 2 messages (one from each call)
    let diarize_reply = read_stream_messages(&mut conn, Q_DIARIZE, 10).await;
    let diarize_count = diarize_reply.keys.first().map_or(0, |k| k.ids.len());
    assert!(
        diarize_count >= 2,
        "expected >= 2 diarize messages, got {diarize_count}"
    );

    // Then: Q_TRANSCRIBE_PRIMARY has 2 messages (one from each call)
    let transcribe_reply = read_stream_messages(&mut conn, Q_TRANSCRIBE_PRIMARY, 10).await;
    let transcribe_count = transcribe_reply.keys.first().map_or(0, |k| k.ids.len());
    assert!(
        transcribe_count >= 2,
        "expected >= 2 transcribe messages, got {transcribe_count}"
    );

    // Cleanup
    clean(
        &mut conn,
        &[Q_DIARIZE, Q_TRANSCRIBE_PRIMARY, &job_key],
    )
    .await;
}

#[tokio::test]
async fn test_different_job_runs_normally() {
    // Given: job A
    let job_a = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("utf8 path");

    let path_a = format!("{}/{}/original.wav", sv, job_a);
    std::fs::create_dir_all(format!("{}/{}", sv, job_a)).expect("create job A dir");
    let samples = io::generate_sine_wave(440.0, 16000, 0.5);
    io::write_wav(&path_a, &samples, 16000).expect("write wav A");

    let msg_a = PreprocessMessage {
        job_id: job_a,
        audio_path: path_a,
    };

    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // When: process job A → succeeds normally
    let result_a = preprocess_worker::handler::process(msg_a, sv, &mut producer, &mut conn).await;
    assert!(
        result_a.is_ok(),
        "job A returned error: {:?}",
        result_a.err()
    );

    let key_a = format!("job:{}", job_a);
    let done_a: String = cmd("HGET")
        .arg(&key_a)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget job A");
    assert_eq!(done_a, "1");

    // Given: job B (different job)
    let job_b = sap_core::types::JobId::new();
    let path_b = format!("{}/{}/original.wav", sv, job_b);
    std::fs::create_dir_all(format!("{}/{}", sv, job_b)).expect("create job B dir");
    io::write_wav(&path_b, &samples, 16000).expect("write wav B");

    let msg_b = PreprocessMessage {
        job_id: job_b,
        audio_path: path_b,
    };

    // When: process job B → succeeds normally (not short-circuited by A's done flag)
    let result_b = preprocess_worker::handler::process(msg_b, sv, &mut producer, &mut conn).await;
    assert!(
        result_b.is_ok(),
        "job B returned error: {:?}",
        result_b.err()
    );

    let key_b = format!("job:{}", job_b);
    let done_b: String = cmd("HGET")
        .arg(&key_b)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget job B");
    assert_eq!(done_b, "1");

    // Cleanup
    clean(&mut conn, &[&key_a, &key_b]).await;
}
