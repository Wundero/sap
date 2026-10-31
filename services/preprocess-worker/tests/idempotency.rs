use redis::aio::ConnectionManager;
use redis::cmd;
use sap_audio::io;
use sap_core::types::{JobId, KeytermEntry, SpeakerCountRange};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::{DiarizeMessage, PreprocessMessage, TranscribeMessage};
use sap_queue::streams::{Q_DIARIZE, Q_TRANSCRIBE_PRIMARY};
use sap_redis::producer::StreamProducer;

/// Connect to the local test Redis instance.
async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

/// Seed the job hash with a `request_json` matching what the gateway stores.
async fn seed_request_json(
    conn: &mut ConnectionManager,
    job_id: JobId,
    audio_path: &str,
    num_speakers: u32,
    keyterms: &[&str],
) {
    let json = serde_json::json!({
        "audio_path": audio_path,
        "num_speakers": { "min": num_speakers, "max": num_speakers },
        "keyterms": keyterms,
    });
    let _: () = cmd("HSET")
        .arg(format!("job:{job_id}"))
        .arg("request_json")
        .arg(json.to_string())
        .query_async(conn)
        .await
        .expect("seed request_json");
}

/// Clean up Redis keys after a test.
async fn clean(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap_or(());
    }
}

/// Read the most recent message payloads from a stream (newest first).
async fn read_stream_data(conn: &mut ConnectionManager, stream: &str, count: usize) -> Vec<String> {
    let raw: redis::Value = cmd("XREVRANGE")
        .arg(stream)
        .arg("+")
        .arg("-")
        .arg("COUNT")
        .arg(count)
        .query_async(conn)
        .await
        .expect("xrevrange");
    let redis::Value::Bulk(entries) = raw else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| {
            let redis::Value::Bulk(parts) = entry else {
                return None;
            };
            let Some(redis::Value::Bulk(fields)) = parts.get(1) else {
                return None;
            };
            fields.chunks(2).find_map(|kv| match kv {
                [redis::Value::Data(key), redis::Value::Data(value)] if key == b"data" => {
                    Some(String::from_utf8_lossy(value).into_owned())
                }
                _ => None,
            })
        })
        .collect()
}

#[tokio::test]
async fn test_idempotent_handler_skips_work_on_redelivery() {
    // Given: synthetic WAV with speech-like audio
    let job_id = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let shared_volume = tmp.path().to_str().expect("utf8 path");
    let audio_path = format!("{}/{}/original.wav", shared_volume, job_id);

    std::fs::create_dir_all(format!("{}/{}", shared_volume, job_id)).expect("create job dir");
    let samples = io::generate_speech_like(16000, 0.5);
    io::write_wav(&audio_path, &samples, 16000).expect("write wav");

    let msg = PreprocessMessage {
        job_id,
        audio_path: audio_path.clone(),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    let mut conn = redis_conn().await;
    let mut producer = StreamProducer::new(conn.clone());

    // Given: gateway stored the request params in the job hash
    seed_request_json(&mut conn, job_id, &audio_path, 2, &["alpha", "beta"]).await;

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
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "wav"))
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

    // Then: per-segment bounds and SNR still present after redelivery
    let segment_count: String = cmd("HGET")
        .arg(&job_key)
        .arg("segment_count")
        .query_async(&mut conn)
        .await
        .expect("hget segment_count");
    let count: usize = segment_count.parse().expect("segment_count is integer");
    assert!(count > 0, "expected segments for speech-like audio");
    for n in 0..count {
        for field in ["start", "end", "snr"] {
            let field_key = format!("segment:{n}:{field}");
            let value: String = cmd("HGET")
                .arg(&job_key)
                .arg(&field_key)
                .query_async(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("hget {field_key}: {e}"));
            value
                .parse::<f64>()
                .unwrap_or_else(|e| panic!("{field_key} is f64: {e}"));
        }
    }

    // Then: Q_DIARIZE has 2 messages for this job (one from each call), both carrying params
    let diarize_payloads = read_stream_data(&mut conn, Q_DIARIZE, 10).await;
    let ours: Vec<DiarizeMessage> = diarize_payloads
        .iter()
        .map(|data| serde_json::from_str(data).expect("deserialize diarize"))
        .filter(|m: &DiarizeMessage| m.job_id == job_id)
        .collect();
    assert!(
        ours.len() >= 2,
        "expected >= 2 diarize messages for this job, got {}",
        ours.len()
    );
    for m in &ours {
        assert_eq!(
            m.num_speakers,
            Some(SpeakerCountRange {
                min: Some(2),
                max: Some(2)
            }),
            "diarize fan-out must carry num_speakers from request_json"
        );
    }

    // Then: Q_TRANSCRIBE_PRIMARY has 2 messages for this job (one from each call), both carrying keyterms
    let transcribe_payloads = read_stream_data(&mut conn, Q_TRANSCRIBE_PRIMARY, 10).await;
    let ours: Vec<TranscribeMessage> = transcribe_payloads
        .iter()
        .map(|data| serde_json::from_str(data).expect("deserialize transcribe"))
        .filter(|m: &TranscribeMessage| m.job_id == job_id)
        .collect();
    assert!(
        ours.len() >= 2,
        "expected >= 2 transcribe messages for this job, got {}",
        ours.len()
    );
    for m in &ours {
        assert_eq!(
            m.keyterms,
            Some(vec![
                KeytermEntry::Plain("alpha".into()),
                KeytermEntry::Plain("beta".into())
            ]),
            "transcribe fan-out must carry keyterms from request_json"
        );
        assert_eq!(m.prompt, None);
    }

    // Cleanup
    clean(&mut conn, &[Q_DIARIZE, Q_TRANSCRIBE_PRIMARY, &job_key]).await;
}

#[tokio::test]
async fn test_different_job_runs_normally() {
    // Given: job A
    let job_a = sap_core::types::JobId::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("utf8 path");

    let path_a = format!("{}/{}/original.wav", sv, job_a);
    std::fs::create_dir_all(format!("{}/{}", sv, job_a)).expect("create job A dir");
    let samples = io::generate_speech_like(16000, 0.5);
    io::write_wav(&path_a, &samples, 16000).expect("write wav A");

    let msg_a = PreprocessMessage {
        job_id: job_a,
        audio_path: path_a,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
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
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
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
