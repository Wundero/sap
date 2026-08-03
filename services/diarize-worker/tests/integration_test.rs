/// Integration tests for diarize-worker handler.
///
/// Requires Redis at 127.0.0.1:6379. Run with `--test-threads=1` because tests
/// share the `q:align-merge` stream.
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::JobId;
use sap_queue::messages::DiarizeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;

/// Create a tiny PCM WAV file with the given duration (seconds).
/// Returns a temp dir guard and the file path.
fn write_test_wav(duration_secs: f32) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join("test_audio.wav");
    let path_str = path.to_string_lossy().to_string();

    let sample_rate: u32 = 16000;
    let num_channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let num_samples = (sample_rate as f32 * duration_secs) as u32;

    let spec = hound::WavSpec {
        channels: num_channels,
        sample_rate,
        bits_per_sample,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).expect("create wav writer");
    for i in 0..num_samples {
        let t = i as f32 / sample_rate as f32;
        let sample = (t * 440.0 * std::f32::consts::TAU).sin() * 0.3;
        let amplitude = i16::MAX as f32;
        let s = (sample * amplitude) as i16;
        writer.write_sample(s).expect("write sample");
    }
    writer.finalize().expect("finalize wav");

    (dir, path_str)
}

async fn get_test_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

async fn cleanup(conn: &mut ConnectionManager, keys: &[String]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
    }
}

async fn stream_len(conn: &mut ConnectionManager, key: &str) -> usize {
    cmd("XLEN")
        .arg(key)
        .query_async(conn)
        .await
        .expect("xlen")
}

async fn hget(conn: &mut ConnectionManager, job_id: &str, field: &str) -> Option<String> {
    let key = format!("job:{job_id}");
    cmd("HGET")
        .arg(&key)
        .arg(field)
        .query_async(conn)
        .await
        .expect("hget")
}

/// Clean the shared downstream queue before a test to prevent cross-test
/// interference.
async fn clean_downstream(conn: &mut ConnectionManager) {
    let _: () = cmd("DEL").arg(Q_ALIGN_MERGE).query_async(conn).await.unwrap();
}

#[tokio::test]
async fn handler_stores_stub_diarization_result_with_correct_shape() {
    let (_dir, audio_path) = write_test_wav(0.5);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
    };

    diarize_worker::handler::process(msg, &mut conn)
        .await
        .expect("handler process");

    let result_json = hget(&mut conn, &job_id_str, "diarization_result")
        .await
        .expect("diarization_result stored");
    let parsed: serde_json::Value =
        serde_json::from_str(&result_json).expect("valid JSON");

    let turns = parsed["turns"]
        .as_array()
        .expect("turns is array");
    assert_eq!(turns.len(), 1, "one turn for stub");
    let turn = &turns[0];
    assert!(
        (turn["start"].as_f64().expect("start is f64") - 0.0).abs() < f64::EPSILON,
        "start is 0.0"
    );
    let end = turn["end"].as_f64().expect("end is f64");
    assert!(end > 0.0, "end > 0");
    assert!(end < 1.0, "end < 1s for 0.5s audio");
    assert_eq!(
        turn["speaker"].as_str().expect("speaker is string"),
        "SPEAKER_00"
    );

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}")],
    )
    .await;
}

#[tokio::test]
async fn fanin_transcribe_first_then_diarize_enqueues_once() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;
    clean_downstream(&mut conn).await;

    // Simulate transcribe completing first
    cmd("HSET")
        .arg(format!("job:{job_id_str}"))
        .arg("transcribe_done")
        .arg("1")
        .query_async::<_, i64>(&mut conn)
        .await
        .expect("hset transcribe_done");

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
    };

    // When: diarize handler runs
    diarize_worker::handler::process(msg, &mut conn)
        .await
        .expect("handler process");

    // Then: exactly one message in q:align-merge
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one align-merge entry");

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn fanin_diarize_first_then_transcribe_enqueues_once() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;
    clean_downstream(&mut conn).await;

    // When: diarize handler runs first
    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
    };
    diarize_worker::handler::process(msg, &mut conn)
        .await
        .expect("handler process");

    // After diarize alone: no downstream yet
    let len_after_diarize = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(
        len_after_diarize, 0,
        "no downstream after diarize alone"
    );

    // Then: simulate transcribe completing via FanInGate
    let mut gate = FanInGate::new(conn.clone());
    let triggered = gate
        .check_and_enqueue(
            &job_id_str,
            "transcribe",
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await
        .expect("fanin check");

    assert!(triggered, "fan-in triggered when transcribe completes last");
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one align-merge entry");

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn fanin_double_redelivery_idempotent() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;
    clean_downstream(&mut conn).await;

    // Pre-set transcribe_done
    cmd("HSET")
        .arg(format!("job:{job_id_str}"))
        .arg("transcribe_done")
        .arg("1")
        .query_async::<_, i64>(&mut conn)
        .await
        .expect("hset transcribe_done");

    // When: diarize handler runs twice (simulating redelivery)
    let msg1 = DiarizeMessage {
        job_id,
        audio_path: audio_path.clone(),
        num_speakers: None,
    };
    diarize_worker::handler::process(msg1, &mut conn)
        .await
        .expect("first process");

    let msg2 = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
    };
    diarize_worker::handler::process(msg2, &mut conn)
        .await
        .expect("second process");

    // Then: exactly one message in q:align-merge (idempotent)
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one align-merge entry after redelivery");

    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag.as_deref(), Some("1"), "diarize_done flag present");

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}
