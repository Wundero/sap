/// Integration tests for diarize-worker handler against a mock diarization
/// service (wiremock) and real Redis.
///
/// Requires Redis at 127.0.0.1:6379. Run with `--test-threads=1` because tests
/// share the `q:align-merge` stream.
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, SpeakerCountRange};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_model::diarization::HttpDiarizationClient;
use sap_queue::messages::{DiarizeChannel, DiarizeMessage};
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::fanin::FanInGate;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

/// Clean the shared downstream queue before a test to prevent cross-test
/// interference.
async fn clean_downstream(conn: &mut ConnectionManager) {
    let _: () = cmd("DEL")
        .arg(Q_ALIGN_MERGE)
        .query_async(conn)
        .await
        .unwrap();
}

/// Two-turn response body used by the default mock.
fn two_speaker_turns() -> serde_json::Value {
    serde_json::json!([
        { "start": 0.0, "end": 1.0, "speaker": "speaker_00" },
        { "start": 1.0, "end": 2.0, "speaker": "speaker_01" }
    ])
}

/// Start a mock diarization service answering `POST /diarize` with the given
/// turns. The server handle must stay alive for the duration of the test.
async fn start_mock_service(turns: serde_json::Value) -> (MockServer, HttpDiarizationClient) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": turns
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());
    (server, client)
}

#[tokio::test]
async fn process_stores_turns_sets_flags_and_triggers_fanin() {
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

    let (_server, client) = start_mock_service(two_speaker_turns()).await;

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2),
        }),
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process");

    // Then: diarization_result is the bare turns array (not wrapped in {turns:...})
    let result_json = hget(&mut conn, &job_id_str, "diarization_result")
        .await
        .expect("diarization_result stored");
    let turns: Vec<serde_json::Value> = serde_json::from_str(&result_json).expect("valid JSON");
    assert_eq!(turns.len(), 2, "two turns stored");
    assert!(
        (turns[0]["start"].as_f64().expect("start is f64") - 0.0).abs() < f64::EPSILON,
        "start is 0.0"
    );
    assert!(
        (turns[0]["end"].as_f64().expect("end is f64") - 1.0).abs() < f64::EPSILON,
        "end is 1.0"
    );
    assert_eq!(turns[0]["speaker"], "speaker_00");
    assert_eq!(turns[1]["speaker"], "speaker_01");

    // Then: detected_speaker_count is the unique speaker count
    let count = hget(&mut conn, &job_id_str, "detected_speaker_count").await;
    assert_eq!(count.as_deref(), Some("2"), "two unique speakers");

    // Then: diarize_done flag set
    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag.as_deref(), Some("1"), "diarize_done flag present");

    // Then: fan-in enqueued exactly one align-merge entry
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one align-merge entry");

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}

#[tokio::test]
async fn single_speaker_detected_count_is_one() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    let turns = serde_json::json!([
        { "start": 0.0, "end": 1.0, "speaker": "speaker_00" }
    ]);
    let (_server, client) = start_mock_service(turns).await;

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process");

    let count = hget(&mut conn, &job_id_str, "detected_speaker_count").await;
    assert_eq!(count.as_deref(), Some("1"), "one unique speaker");

    cleanup(&mut conn, &[format!("job:{job_id_str}")]).await;
}

#[tokio::test]
async fn three_speakers_detected_count_is_three() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    let turns = serde_json::json!([
        { "start": 0.0, "end": 1.0, "speaker": "speaker_00" },
        { "start": 1.0, "end": 2.0, "speaker": "speaker_01" },
        { "start": 2.0, "end": 3.0, "speaker": "speaker_02" },
        { "start": 3.0, "end": 4.0, "speaker": "speaker_01" }
    ]);
    let (_server, client) = start_mock_service(turns).await;

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process");

    let count = hget(&mut conn, &job_id_str, "detected_speaker_count").await;
    assert_eq!(count.as_deref(), Some("3"), "three unique speakers");

    cleanup(&mut conn, &[format!("job:{job_id_str}")]).await;
}

#[tokio::test]
async fn num_speakers_range_passed_as_min_and_max_headers() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    // Mock only matches when both bound headers equal "2" — a missing or
    // wrong header yields 404 and the handler returns Err.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .and(header("X-Min-Speakers", "2"))
        .and(header("X-Max-Speakers", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": two_speaker_turns()
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2),
        }),
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process with matching headers");

    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag.as_deref(), Some("1"), "diarize_done flag present");

    cleanup(&mut conn, &[format!("job:{job_id_str}")]).await;
}

#[tokio::test]
async fn min_only_range_passes_only_min_header() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .and(header("X-Min-Speakers", "2"))
        .and(|request: &wiremock::Request| !request.headers.contains_key("x-max-speakers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": two_speaker_turns()
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: Some(SpeakerCountRange {
            min: Some(2),
            max: None,
        }),
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process with min-only header");

    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag.as_deref(), Some("1"), "diarize_done flag present");

    cleanup(&mut conn, &[format!("job:{job_id_str}")]).await;
}

#[tokio::test]
async fn max_only_range_passes_only_max_header() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .and(header("X-Max-Speakers", "4"))
        .and(|request: &wiremock::Request| !request.headers.contains_key("x-min-speakers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": two_speaker_turns()
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: Some(SpeakerCountRange {
            min: None,
            max: Some(4),
        }),
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process with max-only header");

    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag.as_deref(), Some("1"), "diarize_done flag present");

    cleanup(&mut conn, &[format!("job:{job_id_str}")]).await;
}

#[tokio::test]
async fn no_range_passes_no_speaker_headers() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .and(|request: &wiremock::Request| {
            !request.headers.contains_key("x-min-speakers")
                && !request.headers.contains_key("x-max-speakers")
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": two_speaker_turns()
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process without speaker headers");

    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag.as_deref(), Some("1"), "diarize_done flag present");

    cleanup(&mut conn, &[format!("job:{job_id_str}")]).await;
}

#[tokio::test]
async fn service_error_fails_job_without_completing() {
    let (_dir, audio_path) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;
    clean_downstream(&mut conn).await;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());

    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Then: job fails, nothing completed
    let result = diarize_worker::handler::process(msg, &client, &mut conn).await;
    assert!(result.is_err(), "handler returns Err on service 503");

    let done_flag = hget(&mut conn, &job_id_str, "diarize_done").await;
    assert_eq!(done_flag, None, "diarize_done not set on failure");
    let stored = hget(&mut conn, &job_id_str, "diarization_result").await;
    assert_eq!(stored, None, "diarization_result not stored on failure");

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

    let (_server, client) = start_mock_service(two_speaker_turns()).await;

    // When: diarize handler runs first
    let msg = DiarizeMessage {
        job_id,
        audio_path,
        num_speakers: None,
        channels: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process");

    // After diarize alone: no downstream yet
    let len_after_diarize = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len_after_diarize, 0, "no downstream after diarize alone");

    // Then: simulate transcribe completing via FanInGate
    let mut gate = FanInGate::new(conn.clone());
    let triggered = gate
        .check_and_enqueue(
            &job_id_str,
            "transcribe",
            &UsageContext::default(),
            &UsageAccumulator::default(),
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
async fn multi_channel_message_diarizes_each_channel_independently() {
    let (_dir0, ch0) = write_test_wav(0.2);
    let (_dir1, ch1) = write_test_wav(0.2);
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let mut conn = get_test_conn().await;
    clean_downstream(&mut conn).await;

    // Mock returns one speaker turn per request; the handler must call it
    // once per channel.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/diarize"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "turns": [ { "start": 0.0, "end": 1.0, "speaker": "speaker_00" } ]
        })))
        .mount(&server)
        .await;
    let client = HttpDiarizationClient::new(server.uri());

    let msg = DiarizeMessage {
        job_id,
        audio_path: ch0.clone(),
        num_speakers: None,
        channels: Some(vec![
            DiarizeChannel {
                audio_path: ch0,
                num_speakers: Some(SpeakerCountRange {
                    min: Some(1),
                    max: Some(1),
                }),
            },
            DiarizeChannel {
                audio_path: ch1,
                num_speakers: Some(SpeakerCountRange {
                    min: Some(2),
                    max: Some(2),
                }),
            },
        ]),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    diarize_worker::handler::process(msg, &client, &mut conn)
        .await
        .expect("handler process");

    // Then: one diarization call per channel, with per-channel headers.
    let requests = server.received_requests().await.expect("received requests");
    assert_eq!(requests.len(), 2, "one diarization call per channel");
    assert_eq!(
        requests[0]
            .headers
            .get("x-min-speakers")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        requests[0]
            .headers
            .get("x-max-speakers")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        requests[1]
            .headers
            .get("x-min-speakers")
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    assert_eq!(
        requests[1]
            .headers
            .get("x-max-speakers")
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );

    // Then: stored turns are channel-tagged and namespaced.
    let result_json = hget(&mut conn, &job_id_str, "diarization_result")
        .await
        .expect("diarization_result stored");
    let turns: Vec<serde_json::Value> = serde_json::from_str(&result_json).expect("valid JSON");
    assert_eq!(turns.len(), 2, "two turns aggregated across channels");
    assert_eq!(turns[0]["speaker"], "ch0_speaker_00");
    assert_eq!(turns[0]["channel"], 0);
    assert_eq!(turns[1]["speaker"], "ch1_speaker_00");
    assert_eq!(turns[1]["channel"], 1);

    // Then: detected_speaker_count counts the two distinct namespaced speakers.
    let count = hget(&mut conn, &job_id_str, "detected_speaker_count").await;
    assert_eq!(count.as_deref(), Some("2"));

    cleanup(
        &mut conn,
        &[format!("job:{job_id_str}"), Q_ALIGN_MERGE.to_string()],
    )
    .await;
}
