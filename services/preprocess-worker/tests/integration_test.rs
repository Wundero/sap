use redis::aio::ConnectionManager;
use redis::cmd;
use redis::streams::StreamReadReply;
use sap_audio::io;
use sap_queue::messages::{DiarizeMessage, PreprocessMessage, TranscribeMessage};
use sap_queue::streams::{Q_DIARIZE, Q_PREPROCESS, Q_TRANSCRIBE_PRIMARY};
use sap_redis::consumer::StreamConsumer;
use sap_redis::producer::StreamProducer;

/// Connect to the local test Redis instance.
async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

/// Read the next message from a stream using a fresh consumer group.
async fn read_one(conn: &mut ConnectionManager, stream: &str, group: &str) -> Option<StreamReadReply> {
    let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "reader")
        .await
        .expect("consumer");
    consumer.next_message(2000).await.expect("read")
}

/// Parse a message from a StreamReadReply as T.
fn parse_msg<T: serde::de::DeserializeOwned>(reply: &StreamReadReply) -> T {
    let entry = &reply.keys[0].ids[0];
    let data: String = entry.get("data").expect("data field");
    serde_json::from_str(&data).expect("deserialize")
}

/// Clean up Redis keys after a test.
async fn clean(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap_or(());
    }
}

#[tokio::test]
async fn handler_detects_speech_writes_segments_and_fans_out() {
    // Given: synthetic WAV with audible sine wave
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);

    // Create the audio file directory and write the WAV
    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");
    let samples = io::generate_sine_wave(440.0, 16000, 0.5);
    io::write_wav(&audio_path, &samples, 16000).expect("write wav");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
    };

    // Redis connections
    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // When: process the message
    let result = preprocess_worker::handler::process(
        msg,
        shared_volume,
        &mut producer,
        &mut conn,
    )
    .await;

    // Then: handler succeeded
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    // Then: VAD detected speech, segments written
    let segments_dir = format!("{}/{}/segments", shared_volume, job_id);
    let seg_files: Vec<_> = std::fs::read_dir(&segments_dir)
        .expect("segments dir exists")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map_or(false, |ext| ext == "wav"))
        .collect();
    assert!(
        !seg_files.is_empty(),
        "expected at least one segment WAV in {segments_dir}, got none"
    );

    // Then: job hash updated
    let job_key = format!("job:{}", job_id);
    let preprocess_done: String = cmd("HGET")
        .arg(&job_key)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget preprocess_done");
    assert_eq!(preprocess_done, "true");

    let segment_count: String = cmd("HGET")
        .arg(&job_key)
        .arg("segment_count")
        .query_async(&mut conn)
        .await
        .expect("hget segment_count");
    let count: usize = segment_count.parse().expect("segment_count is integer");
    assert_eq!(count, seg_files.len());

    // Then: downstream messages enqueued on q:diarize
    let diarize_reply = read_one(
        &mut conn,
        Q_DIARIZE,
        "test_diarize_speech",
    )
    .await
    .expect("diarize message");
    let diarize_msg: DiarizeMessage = parse_msg(&diarize_reply);
    assert_eq!(diarize_msg.job_id, job_id);
    assert_eq!(diarize_msg.audio_path, audio_path);

    // Then: downstream messages enqueued on q:transcribe-primary
    let transcribe_reply = read_one(
        &mut conn,
        Q_TRANSCRIBE_PRIMARY,
        "test_transcribe_speech",
    )
    .await
    .expect("transcribe message");
    let transcribe_msg: TranscribeMessage = parse_msg(&transcribe_reply);
    assert_eq!(transcribe_msg.job_id, job_id);
    assert_eq!(transcribe_msg.audio_path, audio_path);

    // Cleanup Redis keys
    clean(
        &mut conn,
        &[
            Q_DIARIZE,
            Q_TRANSCRIBE_PRIMARY,
            Q_PREPROCESS,
            &job_key,
        ],
    )
    .await;
}

#[tokio::test]
async fn handler_silence_produces_zero_segments_still_fans_out() {
    // Given: silent audio
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);

    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");
    let silence = io::generate_silence(16000, 0.5);
    io::write_wav(&audio_path, &silence, 16000).expect("write wav");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
    };

    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // When
    let result = preprocess_worker::handler::process(msg, shared_volume, &mut producer, &mut conn).await;

    // Then: handler succeeded
    assert!(result.is_ok(), "handler returned error: {:?}", result.err());

    // Then: zero segments detected, segment_count=0 in hash
    let job_key = format!("job:{}", job_id);
    let preprocess_done: String = cmd("HGET")
        .arg(&job_key)
        .arg("preprocess_done")
        .query_async(&mut conn)
        .await
        .expect("hget preprocess_done");
    assert_eq!(preprocess_done, "true");

    let segment_count: String = cmd("HGET")
        .arg(&job_key)
        .arg("segment_count")
        .query_async(&mut conn)
        .await
        .expect("hget segment_count");
    assert_eq!(segment_count, "0");

    // Then: downstream messages STILL enqueued (0 segments is valid)
    let diarize_reply = read_one(&mut conn, Q_DIARIZE, "test_diarize_silence")
        .await
        .expect("diarize message");
    let diarize_msg: DiarizeMessage = parse_msg(&diarize_reply);
    assert_eq!(diarize_msg.job_id, job_id);

    let transcribe_reply = read_one(
        &mut conn,
        Q_TRANSCRIBE_PRIMARY,
        "test_transcribe_silence",
    )
    .await
    .expect("transcribe message");
    let transcribe_msg: TranscribeMessage = parse_msg(&transcribe_reply);
    assert_eq!(transcribe_msg.job_id, job_id);

    clean(
        &mut conn,
        &[
            Q_DIARIZE,
            Q_TRANSCRIBE_PRIMARY,
            &job_key,
        ],
    )
    .await;
}
