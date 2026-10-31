/// Idempotency tests for diarize-worker handler.
///
/// Requires Redis at 127.0.0.1:6379. Run with `--test-threads=1`.
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::JobId;
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_model::diarization::HttpDiarizationClient;
use sap_queue::messages::DiarizeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
    cmd("XLEN").arg(key).query_async(conn).await.expect("xlen")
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

/// Start a mock diarization service answering `POST /diarize` with a single
/// speaker turn.
async fn start_mock_service() -> (MockServer, HttpDiarizationClient) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": [
                { "start": 0.0, "end": 1.0, "speaker": "speaker_00" }
            ]
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());
    (server, client)
}

#[tokio::test]
async fn test_idempotent_handler_skips_diarization_on_redelivery() {
    let (_dir, audio_path) = write_test_wav(0.3);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    // Clean downstream queue
    let _: () = cmd("DEL")
        .arg(Q_ALIGN_MERGE)
        .query_async(&mut conn)
        .await
        .unwrap();

    let (server, client) = start_mock_service().await;

    // Given: a diarize message
    let msg1 = DiarizeMessage {
        job_id,
        audio_path: audio_path.clone(),
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // When: process runs first time
    diarize_worker::handler::process(msg1, &client, &mut conn)
        .await
        .expect("first process");

    // Then: diarization_result stored
    let result = hget(&mut conn, &job_id_str, "diarization_result").await;
    assert!(
        result.is_some(),
        "diarization_result exists after first run"
    );

    // Then: diarize_done flag set
    let done = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done.as_deref(), Some("1"), "diarize_done flag present");

    // When: same message redelivered (simulating at-least-once)
    let msg2 = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    diarize_worker::handler::process(msg2, &client, &mut conn)
        .await
        .expect("second process (idempotent)");

    // Then: model service called exactly once (redelivery skipped the call)
    let requests = server
        .received_requests()
        .await
        .expect("received requests recorded");
    assert_eq!(requests.len(), 1, "model called exactly once");

    // Then: Q_ALIGN_MERGE has ≤ 1 entry (FanInGate HSETNX prevents double enqueue)
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert!(len <= 1, "redelivery does not double-enqueue: got {len}");

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn test_fanin_idempotent_on_redelivery() {
    let (_dir, audio_path) = write_test_wav(0.3);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    // Clean downstream queue
    let _: () = cmd("DEL")
        .arg(Q_ALIGN_MERGE)
        .query_async(&mut conn)
        .await
        .unwrap();

    // Given: transcribe already done (simulating transcribe completed first)
    let job_key = format!("job:{job_id_str}");
    cmd("HSET")
        .arg(&job_key)
        .arg("transcribe_done")
        .arg("1")
        .query_async::<_, i64>(&mut conn)
        .await
        .expect("hset transcribe_done");

    let (_server, client) = start_mock_service().await;

    // When: diarize runs first time (triggers fanin enqueue)
    let msg1 = DiarizeMessage {
        job_id,
        audio_path: audio_path.clone(),
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    diarize_worker::handler::process(msg1, &client, &mut conn)
        .await
        .expect("first process");

    // Then: exactly one message in q:align-merge
    let len_after_first = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len_after_first, 1, "first run enqueues exactly one");

    // When: same job redelivered (idempotency guard + FanInGate HSETNX)
    let msg2 = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    diarize_worker::handler::process(msg2, &client, &mut conn)
        .await
        .expect("second process (idempotent)");

    // Then: still exactly one message (idempotent)
    let len_after_second = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len_after_second, 1, "redelivery does not double-enqueue");

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}
