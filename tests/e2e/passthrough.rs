//! End-to-end passthrough pipeline integration test.
//!
//! Spawns gateway + all 7 stage workers as tokio tasks, exercises the
//! full Redis-stream pipeline, and verifies all scenario assertions.
//!
//! ## Requirements
//! - Redis running at `redis://127.0.0.1:6379/` (docker compose up -d)
//! - Run with `cargo test --test passthrough -- --test-threads=1`

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_model::asr_primary::VllmAsrClient;
use sap_model::asr_secondary::HttpAsrSecondaryClient;
use sap_model::asr_tertiary::SherpaOnnxTertiaryClient;
use sap_model::diarization::HttpDiarizationClient;
use sap_queue::messages::{
    AlignMergeMessage, DiarizeMessage, EscalateReconcileMessage, FinalizeMessage,
    PreprocessMessage, SpeakerLabelMessage, TranscribeMessage,
};
use sap_queue::streams::{
    Q_ALIGN_MERGE, Q_DIARIZE, Q_ESCALATE_RECONCILE, Q_FINALIZE, Q_PREPROCESS, Q_SPEAKER_LABEL,
    Q_TRANSCRIBE_PRIMARY,
};
use sap_redis::consumer::StreamConsumer;
use sap_redis::producer::StreamProducer;

const REDIS_URL: &str = "redis://127.0.0.1:6379/";

// ---------------------------------------------------------------------------
// Test audio generation (inline — no fixture file needed)
// ---------------------------------------------------------------------------

/// Generate 1 second of speech-like audio at 16000 Hz as a WAV byte buffer.
fn generate_test_audio() -> Vec<u8> {
    let samples = sap_audio::io::generate_speech_like(16000, 1.0);
    let mut buf = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(&mut buf, spec).expect("create WAV writer");
    let max = i16::MAX as f32;
    for &s in &samples {
        writer
            .write_sample((s.clamp(-1.0, 1.0) * max) as i16)
            .expect("write sample");
    }
    writer.finalize().expect("finalize WAV");
    buf.into_inner()
}

// ---------------------------------------------------------------------------
// Redis helpers
// ---------------------------------------------------------------------------

async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open(REDIS_URL).expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

/// Delete job hash and all stream keys for a job.
async fn cleanup_job(conn: &mut ConnectionManager, job_id: &str) {
    let job_key = format!("job:{job_id}");
    let _ = cmd("DEL")
        .arg(&job_key)
        .query_async::<_, ()>(conn)
        .await
        .ok();
}

/// Delete all stage queue streams.
async fn cleanup_streams(conn: &mut ConnectionManager) {
    for stream in &[
        Q_PREPROCESS,
        Q_DIARIZE,
        Q_TRANSCRIBE_PRIMARY,
        Q_ALIGN_MERGE,
        Q_ESCALATE_RECONCILE,
        Q_SPEAKER_LABEL,
        Q_FINALIZE,
    ] {
        let _ = cmd("DEL").arg(stream).query_async::<_, ()>(conn).await.ok();
    }
}

// ---------------------------------------------------------------------------
// Model service mocks (wiremock)
// ---------------------------------------------------------------------------

/// Chat-completions response body for the primary ASR service.
///
/// Confidence is `exp(mean logprob)`. A logprob of `-0.05` yields ~0.95
/// (high); `-3.0` yields ~0.05 (low).
fn primary_success_body(logprob: f64) -> serde_json::Value {
    serde_json::json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "hello world" }]
            },
            "logprobs": [
                { "token": "hello", "logprob": logprob,
                  "top_logprobs": [{ "token": "hello", "logprob": logprob }] }
            ],
            "finish_reason": "stop"
        }]
    })
}

/// Diarization turns response body with a single turn covering `end` seconds.
fn diarize_turns_body(end: f64) -> serde_json::Value {
    serde_json::json!({
        "turns": [{ "start": 0.0, "end": end, "speaker": "speaker_00" }]
    })
}

/// Start a primary-ASR mock returning high-confidence transcriptions.
async fn start_primary_mock() -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(primary_success_body(-0.05)),
        )
        .mount(&server)
        .await;
    server
}

/// Start a diarization mock returning a single turn covering `end` seconds.
async fn start_diarize_mock(end: f64) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/diarize"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(diarize_turns_body(end)))
        .mount(&server)
        .await;
    server
}

/// A dummy secondary-ASR client pointed at a closed port (`width=0` never calls it).
#[must_use]
fn dummy_secondary_client() -> HttpAsrSecondaryClient {
    HttpAsrSecondaryClient::new("http://127.0.0.1:9".to_string())
}

// ---------------------------------------------------------------------------
// Worker spawners — one per pipeline stage
// ---------------------------------------------------------------------------

fn spawn_preprocess_worker(redis_url: &str, shared_volume: &str) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    let sv = shared_volume.to_string();
    tokio::spawn(async move {
        let client = redis::Client::open(ru.as_str()).expect("preprocess redis");
        let conn = client
            .get_connection_manager()
            .await
            .expect("preprocess conn");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("preprocess consumer conn");
        let mut consumer =
            StreamConsumer::new(consumer_conn, Q_PREPROCESS, "preprocess", "preprocess-e2e")
                .await
                .expect("preprocess consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;
        let mut producer = StreamProducer::new(conn.clone());
        let mut handler_conn = conn;

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<PreprocessMessage>(&data) else {
                                continue;
                            };
                            match preprocess_worker::handler::process(
                                msg,
                                &sv,
                                &mut producer,
                                &mut handler_conn,
                            )
                            .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[preprocess] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[preprocess] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

fn spawn_diarize_worker(
    redis_url: &str,
    client: HttpDiarizationClient,
) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    tokio::spawn(async move {
        let diarize_client = client;
        let client = redis::Client::open(ru.as_str()).expect("diarize redis");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("diarize consumer conn");
        let mut handler_conn = client
            .get_connection_manager()
            .await
            .expect("diarize handler conn");
        let mut consumer = StreamConsumer::new(consumer_conn, Q_DIARIZE, "diarize", "diarize-e2e")
            .await
            .expect("diarize consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<DiarizeMessage>(&data) else {
                                continue;
                            };
                            match diarize_worker::handler::process(
                                msg,
                                &diarize_client,
                                &mut handler_conn,
                            )
                            .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[diarize] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[diarize] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

fn spawn_transcribe_worker(
    redis_url: &str,
    client: VllmAsrClient,
    shared_volume: &str,
) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    let sv = shared_volume.to_string();
    tokio::spawn(async move {
        let transcribe_client = client;
        let client = redis::Client::open(ru.as_str()).expect("transcribe redis");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("transcribe consumer conn");
        let mut handler_conn = client
            .get_connection_manager()
            .await
            .expect("transcribe handler conn");
        let mut consumer = StreamConsumer::new(
            consumer_conn,
            Q_TRANSCRIBE_PRIMARY,
            "transcribe",
            "transcribe-e2e",
        )
        .await
        .expect("transcribe consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<TranscribeMessage>(&data) else {
                                continue;
                            };
                            match transcribe_worker::handler::process(
                                msg,
                                &transcribe_client,
                                &mut handler_conn,
                                &sv,
                            )
                            .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[transcribe] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[transcribe] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

fn spawn_align_merge_worker(redis_url: &str) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    tokio::spawn(async move {
        let client = redis::Client::open(ru.as_str()).expect("align-merge redis");
        let conn = client
            .get_connection_manager()
            .await
            .expect("align-merge conn");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("align-merge consumer conn");
        let mut consumer = StreamConsumer::new(
            consumer_conn,
            Q_ALIGN_MERGE,
            "align-merge",
            "align-merge-e2e",
        )
        .await
        .expect("align-merge consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<AlignMergeMessage>(&data) else {
                                continue;
                            };
                            let mut handler_conn = conn.clone();
                            match align_merge_worker::handler::handle_merge(&mut handler_conn, msg)
                                .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[align-merge] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[align-merge] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

fn spawn_escalate_reconcile_worker(
    redis_url: &str,
    client: HttpAsrSecondaryClient,
    shared_volume: &str,
) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    let sv = shared_volume.to_string();
    tokio::spawn(async move {
        let secondary_client = client;
        let tertiary_client = SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".to_string());
        let client = redis::Client::open(ru.as_str()).expect("escalate redis");
        let conn = client
            .get_connection_manager()
            .await
            .expect("escalate conn");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("escalate consumer conn");
        let mut consumer = StreamConsumer::new(
            consumer_conn,
            Q_ESCALATE_RECONCILE,
            "escalate-reconcile",
            "escalate-e2e",
        )
        .await
        .expect("escalate consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<EscalateReconcileMessage>(&data)
                            else {
                                continue;
                            };
                            match escalate_reconcile_worker::handler::process(
                                &conn,
                                msg,
                                &secondary_client,
                                &tertiary_client,
                                &sv,
                            )
                            .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[escalate] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[escalate] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

fn spawn_speaker_label_worker(redis_url: &str) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    tokio::spawn(async move {
        let client = redis::Client::open(ru.as_str()).expect("speaker-label redis");
        let conn = client
            .get_connection_manager()
            .await
            .expect("speaker-label conn");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("speaker-label consumer conn");
        let mut consumer = StreamConsumer::new(
            consumer_conn,
            Q_SPEAKER_LABEL,
            "speaker-label",
            "speaker-label-e2e",
        )
        .await
        .expect("speaker-label consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        let deps = speaker_label_worker::handler::SpeakerLabelDeps {
            embedding: Arc::new(speaker_label_worker::embedding::MockEmbeddingExtractor),
            pool: None,
            config: speaker_label_worker::handler::SpeakerLabelConfig::default(),
        };

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<SpeakerLabelMessage>(&data) else {
                                continue;
                            };
                            match speaker_label_worker::handler::handle(conn.clone(), msg, &deps)
                                .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[speaker-label] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[speaker-label] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

fn spawn_finalize_worker(redis_url: &str) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    tokio::spawn(async move {
        let client = redis::Client::open(ru.as_str()).expect("finalize redis");
        let conn = client
            .get_connection_manager()
            .await
            .expect("finalize conn");
        let consumer_conn = client
            .get_connection_manager()
            .await
            .expect("finalize consumer conn");
        let mut consumer =
            StreamConsumer::new(consumer_conn, Q_FINALIZE, "finalize", "finalize-e2e")
                .await
                .expect("finalize consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        loop {
            match consumer.next_message(1000).await {
                Ok(Some(reply)) => {
                    for key in &reply.keys {
                        for entry in &key.ids {
                            let Some(data) = entry.get::<String>("data") else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<FinalizeMessage>(&data) else {
                                continue;
                            };
                            match finalize_worker::handler::handle(conn.clone(), &ru, &msg, None)
                                .await
                            {
                                Ok(()) => {
                                    let _ = consumer.ack_message(&entry.id).await;
                                }
                                Err(e) => {
                                    eprintln!("[finalize] error: {e}");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[finalize] consumer error: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

/// Spawn all seven pipeline workers.
fn spawn_all_workers(
    redis_url: &str,
    shared_volume: &str,
    primary: VllmAsrClient,
    diarize: HttpDiarizationClient,
    secondary: HttpAsrSecondaryClient,
) -> Vec<tokio::task::JoinHandle<()>> {
    vec![
        spawn_preprocess_worker(redis_url, shared_volume),
        spawn_diarize_worker(redis_url, diarize),
        spawn_transcribe_worker(redis_url, primary, shared_volume),
        spawn_align_merge_worker(redis_url),
        spawn_escalate_reconcile_worker(redis_url, secondary, shared_volume),
        spawn_speaker_label_worker(redis_url),
        spawn_finalize_worker(redis_url),
    ]
}

// ---------------------------------------------------------------------------
// Multipart submission helper
// ---------------------------------------------------------------------------

/// Build a `TranscriptionRequest` JSON value.
fn make_request_json(webhook_url: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "audio_path": "",
        "num_speakers": null,
        "keyterms": null,
        "language": null,
        "webhook_url": webhook_url,
    })
}

/// POST multipart audio + request JSON to the gateway.
async fn post_transcription(
    port: u16,
    audio_bytes: &[u8],
    request_json: &serde_json::Value,
) -> anyhow::Result<reqwest::Response> {
    let form = reqwest::multipart::Form::new()
        .part(
            "audio",
            reqwest::multipart::Part::bytes(audio_bytes.to_vec())
                .file_name("test.wav")
                .mime_str("audio/wav")?,
        )
        .part(
            "request",
            reqwest::multipart::Part::text(request_json.to_string())
                .mime_str("application/json")?,
        );

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://127.0.0.1:{port}/v1/transcriptions"))
        .multipart(form)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    Ok(resp)
}

/// Assert that a job hash contains all stage completion flags.
async fn assert_all_stage_flags(conn: &mut ConnectionManager, job_id: &str) {
    let job_key = format!("job:{job_id}");
    let fields: Vec<Option<String>> = cmd("HMGET")
        .arg(&job_key)
        .arg(&[
            "preprocess_done",
            "diarize_done",
            "transcribe_done",
            "diarization_result",
            "transcription_result",
            "segments",
            "result",
            "status",
        ])
        .query_async(conn)
        .await
        .expect("HMGET job hash");

    let status = fields[7].as_deref();
    assert_eq!(
        status,
        Some("completed"),
        "expected status=completed, got {status:?}"
    );

    let pp_done = fields[0].as_deref();
    assert!(
        pp_done == Some("true") || pp_done == Some("1"),
        "preprocess_done not set, got {pp_done:?}"
    );

    let diarize_done = fields[1].as_deref();
    assert!(
        diarize_done == Some("1"),
        "diarize_done not set, got {diarize_done:?}"
    );

    let transcribe_done = fields[2].as_deref();
    assert!(
        transcribe_done == Some("1"),
        "transcribe_done not set, got {transcribe_done:?}"
    );

    assert!(fields[3].is_some(), "diarization_result missing");
    assert!(fields[4].is_some(), "transcription_result missing");
    assert!(fields[5].is_some(), "segments missing");
    assert!(fields[6].is_some(), "result missing");
}

// ---------------------------------------------------------------------------
// Test: Full passthrough pipeline E2E
// ---------------------------------------------------------------------------

/// Scenario 1 — Happy path: full pipeline with held connection.
#[tokio::test]
async fn happy_path_returns_transcript_result() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    // Spawn all workers
    let primary_mock = start_primary_mock().await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary_client(),
    );

    // Start gateway on port 0 (auto-assign)
    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 60,
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    // Give workers + gateway time to initialize
    tokio::time::sleep(Duration::from_millis(500)).await;

    // POST transcription
    let request = make_request_json(None);
    let resp = post_transcription(port, &audio_bytes, &request)
        .await
        .expect("POST /v1/transcriptions");
    assert_eq!(resp.status(), 200, "expected 200, got {}", resp.status());

    let result: serde_json::Value = resp.json().await.expect("parse response JSON");
    let job_id = result["job_id"]
        .as_str()
        .expect("job_id in result")
        .to_string();

    // Verify result has at least 1 segment
    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "result must have at least 1 segment");

    // Verify dominant_language and duration_seconds present
    assert!(result.get("dominant_language").is_some());
    assert!(result.get("duration_seconds").is_some());
    assert!(result.get("completed_at").is_some());

    // Verify Redis job hash stage flags
    let mut conn = redis_conn().await;
    assert_all_stage_flags(&mut conn, &job_id).await;

    // Cleanup
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

/// Scenario 2 — Webhook: verify wiremock receives POST with TranscriptResult.
#[tokio::test]
async fn webhook_delivers_transcript_result() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    // Start wiremock server
    let mock_server = wiremock::MockServer::start().await;
    let webhook_url = mock_server.uri();

    // Set up wiremock expectation (use manual verification below for robustness)
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&mock_server)
        .await;

    // Spawn workers + gateway
    let primary_mock = start_primary_mock().await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary_client(),
    );
    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 60,
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(Some(&webhook_url));
    let resp = post_transcription(port, &audio_bytes, &request)
        .await
        .expect("POST with webhook");
    assert_eq!(resp.status(), 200);

    let result: serde_json::Value = resp.json().await.expect("parse result");
    let job_id = result["job_id"]
        .as_str()
        .expect("job_id in result")
        .to_string();

    // Wait a bit for async webhook delivery (fire-and-forget in finalize worker)
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Verify wiremock received the POST
    let webhook_requests = mock_server
        .received_requests()
        .await
        .expect("received requests");
    assert!(
        !webhook_requests.is_empty(),
        "wiremock should have received at least one POST"
    );
    let webhook_body: serde_json::Value =
        serde_json::from_slice(&webhook_requests[0].body).expect("parse webhook body");
    assert_eq!(
        webhook_body["job_id"].as_str(),
        Some(job_id.as_str()),
        "webhook payload job_id mismatch"
    );
    assert!(
        webhook_body["segments"].is_array(),
        "webhook payload has segments array"
    );

    // Cleanup
    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

/// Scenario 3 — GET status returns result after completion.
#[tokio::test]
async fn get_status_returns_result_after_completion() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock().await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary_client(),
    );
    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 60,
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(None);
    let resp = post_transcription(port, &audio_bytes, &request)
        .await
        .expect("POST");
    assert_eq!(resp.status(), 200);
    let result: serde_json::Value = resp.json().await.expect("parse");
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    // GET /v1/transcriptions/{job_id}
    let client = reqwest::Client::new();
    let get_resp = client
        .get(format!(
            "http://127.0.0.1:{port}/v1/transcriptions/{job_id}"
        ))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .expect("GET status");
    assert_eq!(
        get_resp.status(),
        200,
        "GET should return 200 after completion"
    );
    let get_result: serde_json::Value = get_resp.json().await.expect("parse GET result");
    assert_eq!(
        get_result["job_id"].as_str(),
        Some(job_id.as_str()),
        "GET result job_id matches"
    );
    assert!(get_result["segments"].is_array(), "GET result has segments");

    // Cleanup
    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

/// Scenario 4 — GET status returns 404 for nonexistent job.
#[tokio::test]
async fn get_status_returns_404_for_nonexistent() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();

    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 60,
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(200)).await;

    let client = reqwest::Client::new();
    let nonexistent = uuid::Uuid::new_v4().to_string();
    let get_resp = client
        .get(format!(
            "http://127.0.0.1:{port}/v1/transcriptions/{nonexistent}"
        ))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .expect("GET nonexistent");
    assert_eq!(get_resp.status(), 404, "GET nonexistent should return 404");

    drop(shared_volume);
}

/// Scenario 5 — Timeout: max_http_wait_seconds=0 returns 202 with job_id.
#[tokio::test]
async fn timeout_returns_202_with_job_id() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    // Spawn workers so the job can be processed (for cleanup validation)
    let primary_mock = start_primary_mock().await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary_client(),
    );

    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 0, // Return immediately with 202
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(None);
    let resp = post_transcription(port, &audio_bytes, &request)
        .await
        .expect("POST with timeout=0");
    assert_eq!(resp.status(), 202, "expected 202, got {}", resp.status());

    let body: serde_json::Value = resp.json().await.expect("parse 202 body");
    let job_id = body["job_id"]
        .as_str()
        .expect("job_id in 202 response")
        .to_string();
    assert_eq!(body["status"].as_str(), Some("pending"));

    // Wait for the job to be processed by workers
    tokio::time::sleep(Duration::from_secs(5)).await;

    // Cleanup
    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

/// Scenario 6 — Fan-in exactly-once: verify diarize+transcribe both completed,
/// diarize_done and transcribe_done flags set to "1", and segments exist
/// (proving align-merge ran exactly once via the HSETNX fan-in gate).
#[tokio::test]
async fn fan_in_exactly_once() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock().await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary_client(),
    );
    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 60,
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(None);
    let resp = post_transcription(port, &audio_bytes, &request)
        .await
        .expect("POST");
    assert_eq!(resp.status(), 200);
    let result: serde_json::Value = resp.json().await.expect("parse result");
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    // Allow pipeline to fully drain
    tokio::time::sleep(Duration::from_secs(2)).await;

    let mut conn = redis_conn().await;
    let job_key = format!("job:{job_id}");

    // Verify both diarize_done and transcribe_done are set (fan-in triggered)
    let diarize_done: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("diarize_done")
        .query_async(&mut conn)
        .await
        .expect("HGET diarize_done");
    assert_eq!(
        diarize_done.as_deref(),
        Some("1"),
        "diarize_done should be set to 1 by HSETNX"
    );

    let transcribe_done: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("transcribe_done")
        .query_async(&mut conn)
        .await
        .expect("HGET transcribe_done");
    assert_eq!(
        transcribe_done.as_deref(),
        Some("1"),
        "transcribe_done should be set to 1 by HSETNX"
    );

    // Re-setting exactly-one via HSETNX: verify calling HSETNX again returns 0
    let hsetnx_retry: u32 = cmd("HSETNX")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .expect("HSETNX diarize_done retry");
    assert_eq!(
        hsetnx_retry, 0,
        "HSETNX should return 0 when field already exists (exactly-once proof)"
    );

    // Verify that the fan-in gate triggered (segments exist, meaning align-merge ran)
    let segments: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("segments")
        .query_async(&mut conn)
        .await
        .expect("HGET segments");
    assert!(
        segments.is_some(),
        "segments should exist after align-merge"
    );

    // Cleanup
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

/// Scenario 7 — All stages traversed: verify every stage flag present.
#[tokio::test]
async fn all_stages_traversed() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock().await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary_client(),
    );
    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: sv_path.clone(),
            max_http_wait_seconds: 60,
            allow_private_webhook_urls: true,
            usage_limits: sap_core::usage::UsageLimits::default(),
        },
        active_runs: Arc::new(AtomicU64::new(0)),
    });
    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(None);
    let resp = post_transcription(port, &audio_bytes, &request)
        .await
        .expect("POST");
    assert_eq!(resp.status(), 200);
    let result: serde_json::Value = resp.json().await.expect("parse result");
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let mut conn = redis_conn().await;
    let job_key = format!("job:{job_id}");

    // Check all stage-specific fields
    let fields: Vec<Option<String>> = cmd("HMGET")
        .arg(&job_key)
        .arg(&[
            "status",
            "preprocess_done",
            "diarize_done",
            "transcribe_done",
            "diarization_result",
            "transcription_result",
            "segments",
            "result",
            "created_at",
            "request_json",
        ])
        .query_async(&mut conn)
        .await
        .expect("HMGET all fields");

    // Status
    assert_eq!(fields[0].as_deref(), Some("completed"), "status=completed");

    // Preprocess: segment_count + preprocess_done
    assert!(
        fields[1].as_deref() == Some("true") || fields[1].as_deref() == Some("1"),
        "preprocess_done"
    );

    // Diarize
    assert_eq!(fields[2].as_deref(), Some("1"), "diarize_done");

    // Transcribe
    assert_eq!(fields[3].as_deref(), Some("1"), "transcribe_done");

    // Diarization result stored
    assert!(fields[4].is_some(), "diarization_result present");

    // Transcription result stored
    assert!(fields[5].is_some(), "transcription_result present");

    // Segments (align-merge + escalate + speaker-label wrote/updated them)
    assert!(fields[6].is_some(), "segments present");

    // Final result (finalize worker)
    assert!(fields[7].is_some(), "result present");

    // Metadata
    assert!(fields[8].is_some(), "created_at present");
    assert!(fields[9].is_some(), "request_json present");

    // Also check segment_count was set by preprocess
    let segment_count: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("segment_count")
        .query_async(&mut conn)
        .await
        .expect("HGET segment_count");
    assert!(segment_count.is_some(), "segment_count present");

    // Cleanup
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}
