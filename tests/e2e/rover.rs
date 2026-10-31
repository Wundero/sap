//! End-to-end ROVER (escalation_width=2) pipeline integration test.
//!
//! Spawns gateway + all 7 stage workers as tokio tasks with wiremock-backed
//! model services (asr-primary + asr-secondary + asr-tertiary + diarization),
//! submits jobs with `escalation_width = 2`, and verifies 3-way ROVER
//! reconciliation: merged text, hypothesis storage, agreement score, graceful
//! degradation, and response schema.
//!
//! ## Requirements
//! - Redis running at `redis://127.0.0.1:6379/` (docker compose up -d)
//! - Run with `cargo test --test rover -- --test-threads=1`

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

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
// Test audio generation
// ---------------------------------------------------------------------------

/// Encode mono f32 samples as a 16 kHz 16-bit PCM WAV byte buffer.
fn samples_to_wav(samples: &[f32]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(&mut buf, spec).expect("create WAV writer");
    let max = i16::MAX as f32;
    for &s in samples {
        writer
            .write_sample((s.clamp(-1.0, 1.0) * max) as i16)
            .expect("write sample");
    }
    writer.finalize().expect("finalize WAV");
    buf.into_inner()
}

/// One second of speech-like audio (detected by earshot VAD).
fn generate_test_audio() -> Vec<u8> {
    samples_to_wav(&sap_audio::io::generate_speech_like(16000, 1.0))
}

/// Speech + silence + speech: two VAD segments (~0.5 s each) across 1.5 s.
fn generate_two_segment_audio() -> Vec<u8> {
    let mut samples = sap_audio::io::generate_speech_like(16000, 0.5);
    samples.extend(sap_audio::io::generate_silence(16000, 0.5));
    samples.extend(sap_audio::io::generate_speech_like(16000, 0.5));
    samples_to_wav(&samples)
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

/// Delete the job hash for a job id.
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

/// Diarization turns response body.
fn diarize_turns_body(turns: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "turns": turns })
}

/// Secondary ASR success response body.
fn secondary_body() -> serde_json::Value {
    serde_json::json!({
        "text": "secondary text",
        "tokens": [{ "text": "secondary text", "confidence": 0.9, "start": 0.0, "end": 1.0 }],
        "language": "en"
    })
}

/// Tertiary ASR success response body.
fn tertiary_body() -> serde_json::Value {
    serde_json::json!({
        "text": "hello world",
        "tokens": [
            { "text": "hello", "confidence": 0.95, "start": 0.0, "end": 0.5 },
            { "text": "world", "confidence": 0.9, "start": 0.5, "end": 1.0 }
        ],
        "language": "en"
    })
}

/// Start a primary-ASR mock returning a single response body at `logprob`.
async fn start_primary_mock(logprob: f64) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(primary_success_body(logprob)),
        )
        .mount(&server)
        .await;
    server
}

/// Start a primary-ASR mock whose first `n` responses are `first_logprob` and
/// whose subsequent responses are `then_logprob`.
async fn start_primary_mock_sequence(
    first_logprob: f64,
    n: u64,
    then_logprob: f64,
) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(primary_success_body(first_logprob)),
        )
        .up_to_n_times(n)
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(primary_success_body(then_logprob)),
        )
        .mount(&server)
        .await;
    server
}

/// Start a diarization mock returning the given turns.
async fn start_diarize_mock_turns(turns: serde_json::Value) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/diarize"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(diarize_turns_body(turns)))
        .mount(&server)
        .await;
    server
}

/// Start a diarization mock returning a single turn covering `end` seconds.
async fn start_diarize_mock(end: f64) -> wiremock::MockServer {
    start_diarize_mock_turns(serde_json::json!([
        { "start": 0.0, "end": end, "speaker": "speaker_00" }
    ]))
    .await
}

/// Start a secondary-ASR mock answering `POST /asr` with `status`.
async fn start_secondary_mock(status: u16) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    let mut response = wiremock::ResponseTemplate::new(status);
    if status == 200 {
        response = response.set_body_json(secondary_body());
    }
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/asr"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

/// Start a tertiary-ASR mock answering `POST /asr` with `status`.
async fn start_tertiary_mock(status: u16) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    let mut response = wiremock::ResponseTemplate::new(status);
    if status == 200 {
        response = response.set_body_json(tertiary_body());
    }
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/asr"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

/// Mount a secondary-ASR mock on `server` returning `text` with one token at
/// the given `confidence`.
async fn mount_secondary_text(server: &wiremock::MockServer, text: &str, confidence: f64) {
    let body = serde_json::json!({
        "text": text,
        "tokens": [{ "text": text, "confidence": confidence, "start": 0.0, "end": 1.0 }],
        "language": "en"
    });
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/asr"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// Mount a tertiary-ASR mock on `server` returning `text` with the given
/// per-token `tokens`.
async fn mount_tertiary(server: &wiremock::MockServer, text: &str, tokens: serde_json::Value) {
    let body = serde_json::json!({
        "text": text,
        "tokens": tokens,
        "language": "en"
    });
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/asr"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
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
    secondary: HttpAsrSecondaryClient,
    tertiary: SherpaOnnxTertiaryClient,
    shared_volume: &str,
) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    let sv = shared_volume.to_string();
    tokio::spawn(async move {
        let secondary_client = secondary;
        let tertiary_client = tertiary;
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
    tertiary: SherpaOnnxTertiaryClient,
) -> Vec<tokio::task::JoinHandle<()>> {
    vec![
        spawn_preprocess_worker(redis_url, shared_volume),
        spawn_diarize_worker(redis_url, diarize),
        spawn_transcribe_worker(redis_url, primary, shared_volume),
        spawn_align_merge_worker(redis_url),
        spawn_escalate_reconcile_worker(redis_url, secondary, tertiary, shared_volume),
        spawn_speaker_label_worker(redis_url),
        spawn_finalize_worker(redis_url),
    ]
}

// ---------------------------------------------------------------------------
// Gateway + submission helpers
// ---------------------------------------------------------------------------

/// Start the gateway on an auto-assigned port; returns the bound port.
async fn spawn_gateway(shared_volume: &str, max_http_wait_seconds: u64) -> u16 {
    let state = Arc::new(gateway::routes::AppState {
        conn: redis_conn().await,
        config: gateway::config::GatewayConfig {
            port: 0,
            redis_url: REDIS_URL.to_string(),
            shared_volume_path: shared_volume.to_string(),
            max_http_wait_seconds,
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
    port
}

/// Build a `TranscriptionRequest` JSON value with escalation parameters.
fn make_request_json(
    escalation_width: u8,
    escalation_threshold: f64,
    snr_threshold: f64,
) -> serde_json::Value {
    serde_json::json!({
        "audio_path": "",
        "num_speakers": null,
        "keyterms": null,
        "language": null,
        "webhook_url": null,
        "escalation_width": escalation_width,
        "escalation_threshold": escalation_threshold,
        "snr_threshold": snr_threshold,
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

/// Poll `GET /v1/transcriptions/{job_id}` up to `iterations` times (200 ms
/// apart) until it returns 200 (completed).
async fn poll_for_result_with(port: u16, job_id: &str, iterations: u32) -> serde_json::Value {
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/v1/transcriptions/{job_id}");
    for _ in 0..iterations {
        let resp = client
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .expect("poll GET");
        if resp.status() == reqwest::StatusCode::OK {
            return resp.json().await.expect("parse completed result");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("job {job_id} did not reach completed within polling window");
}

/// Submit a job and collect the final completed result, accepting either a
/// synchronous 200 (gateway waited) or a 202 (poll to completion).
async fn submit_and_collect(
    port: u16,
    audio_bytes: &[u8],
    request: &serde_json::Value,
    poll_iterations: u32,
) -> serde_json::Value {
    let resp = post_transcription(port, audio_bytes, request)
        .await
        .expect("POST");
    let status = resp.status();
    if status == reqwest::StatusCode::OK {
        return resp.json().await.expect("parse completed result");
    }
    assert_eq!(
        status,
        reqwest::StatusCode::ACCEPTED,
        "expected 200 or 202, got {status}: {}",
        resp.text().await.unwrap_or_default()
    );
    let body: serde_json::Value = resp.json().await.expect("parse 202 body");
    let job_id = body["job_id"].as_str().expect("job_id").to_string();
    poll_for_result_with(port, &job_id, poll_iterations).await
}

// ---------------------------------------------------------------------------
// Scenario 1 — width=2 full ROVER pipeline
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_escalation_full_pipeline() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let secondary_mock = start_secondary_mock(200).await;
    let tertiary_mock = start_tertiary_mock(200).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(2, 0.99, -100.0);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");

    let escalated: Vec<&serde_json::Value> = segments
        .iter()
        .filter(|s| s["escalated"].as_bool() == Some(true))
        .collect();
    assert!(
        !escalated.is_empty(),
        "expected at least one escalated segment"
    );

    for segment in escalated {
        let hypotheses = segment["hypotheses"]
            .as_array()
            .expect("escalated segment has hypotheses array");
        assert_eq!(hypotheses.len(), 3, "expected 3 ROVER hypotheses");
        let models: Vec<&str> = hypotheses
            .iter()
            .map(|h| h["model"].as_str().expect("hypothesis model"))
            .collect();
        assert_eq!(models, vec!["asr-primary", "asr-secondary", "asr-tertiary"]);

        let text = segment["text"].as_str().expect("merged text");
        assert!(!text.is_empty(), "merged text must be non-empty");

        let score = segment["agreement_score"]
            .as_f64()
            .expect("agreement_score is Some");
        assert!(
            score > 0.0 && score <= 1.0,
            "agreement_score must be in (0.0, 1.0], got {score}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 2 — width=2 high threshold escalates nothing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_high_threshold_no_escalation() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-0.05).await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let secondary_mock = start_secondary_mock(200).await;
    let tertiary_mock = start_tertiary_mock(200).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(2, 0.01, -20.0);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");
    for segment in segments {
        assert_eq!(
            segment["escalated"].as_bool(),
            Some(false),
            "segment should not escalate: {segment}"
        );
        assert!(
            segment["hypotheses"].is_null(),
            "hypotheses should be null, got {}",
            segment["hypotheses"]
        );
    }

    let secondary_calls = secondary_mock
        .received_requests()
        .await
        .expect("secondary received requests");
    assert!(
        secondary_calls.is_empty(),
        "asr-secondary should not be called, got {} requests",
        secondary_calls.len()
    );
    let tertiary_calls = tertiary_mock
        .received_requests()
        .await
        .expect("tertiary received requests");
    assert!(
        tertiary_calls.is_empty(),
        "asr-tertiary should not be called, got {} requests",
        tertiary_calls.len()
    );

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 3 — width=1 produces only two hypotheses (no tertiary)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width1_only_two_hypotheses() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let secondary_mock = start_secondary_mock(200).await;
    let tertiary_mock = start_tertiary_mock(200).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(1, 0.99, -100.0);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");
    for segment in segments {
        assert_eq!(
            segment["escalated"].as_bool(),
            Some(true),
            "segment should escalate: {segment}"
        );
        let hypotheses = segment["hypotheses"]
            .as_array()
            .expect("escalated segment has hypotheses");
        assert_eq!(
            hypotheses.len(),
            2,
            "width=1 yields primary + secondary only"
        );
        let models: Vec<&str> = hypotheses
            .iter()
            .map(|h| h["model"].as_str().expect("hypothesis model"))
            .collect();
        assert_eq!(models, vec!["asr-primary", "asr-secondary"]);
        assert!(
            !models.contains(&"asr-tertiary"),
            "no tertiary hypothesis at width=1"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 4 — tertiary down (503) degrades to width=1, not escalation_failed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_tertiary_down_fallback() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;
    let secondary_mock = start_secondary_mock(200).await;
    let tertiary_mock = start_tertiary_mock(503).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(2, 0.99, -100.0);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");
    for segment in segments {
        assert_eq!(
            segment["escalated"].as_bool(),
            Some(true),
            "segment should escalate: {segment}"
        );
        assert_eq!(
            segment["escalation_failed"].as_bool(),
            Some(false),
            "tertiary-only failure must degrade gracefully, NOT fail: {segment}"
        );
        let hypotheses = segment["hypotheses"]
            .as_array()
            .expect("escalated segment has hypotheses");
        assert_eq!(hypotheses.len(), 2, "degraded to primary + secondary");
        let models: Vec<&str> = hypotheses
            .iter()
            .map(|h| h["model"].as_str().expect("hypothesis model"))
            .collect();
        assert_eq!(models, vec!["asr-primary", "asr-secondary"]);
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 5 — response schema for escalated + non-escalated segments
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_response_schema() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_two_segment_audio();

    // First transcription call returns HIGH confidence (no escalation),
    // subsequent calls return LOW confidence (escalation).
    let primary_mock = start_primary_mock_sequence(-0.05, 1, -3.0).await;
    let diarize_mock = start_diarize_mock_turns(serde_json::json!([
        { "start": 0.0, "end": 0.75, "speaker": "speaker_00" },
        { "start": 0.75, "end": 1.5, "speaker": "speaker_01" }
    ]))
    .await;
    let secondary_mock = start_secondary_mock(200).await;
    let tertiary_mock = start_tertiary_mock(200).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(2, 0.5, -20.0);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert_eq!(segments.len(), 2, "expected 2 segments, got {segments:?}");

    let mut escalated_count = 0;
    let mut passthrough_count = 0;
    for segment in segments {
        let escalated = segment["escalated"].as_bool().expect("escalated bool");
        if escalated {
            escalated_count += 1;
            // Escalated segment: agreement_score is a float, hypotheses is an
            // array of {model, text, confidence}.
            assert!(
                segment["agreement_score"].is_f64(),
                "escalated agreement_score must be a number: {segment}"
            );
            let hypotheses = segment["hypotheses"]
                .as_array()
                .expect("escalated hypotheses array");
            assert!(!hypotheses.is_empty(), "escalated has hypotheses");
            for h in hypotheses {
                assert!(h["model"].is_string(), "hypothesis model: {h}");
                assert!(h["text"].is_string(), "hypothesis text: {h}");
                assert!(h["confidence"].is_f64(), "hypothesis confidence: {h}");
            }
        } else {
            passthrough_count += 1;
            assert!(
                segment["hypotheses"].is_null(),
                "non-escalated hypotheses must be null: {segment}"
            );
            assert!(
                segment["agreement_score"].is_null(),
                "non-escalated agreement_score null"
            );
        }
    }
    assert_eq!(escalated_count, 1, "exactly one escalated segment");
    assert_eq!(passthrough_count, 1, "exactly one non-escalated segment");

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 6 — language hint propagation to secondary + tertiary
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_language_hint_propagation() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;

    // The escalate worker sends the segment's `language` field as the
    // `X-Language` hint to BOTH secondary and tertiary. The primary model
    // hardcodes language "en", so the segment language is "en" regardless of
    // the request's `language` hint ("es" here is stored but not propagated).
    // Mounting both mocks behind an `X-Language: en` header matcher proves the
    // hint flows: a missing/wrong header yields a 404 (no match) and both
    // models would fail, leaving a single primary hypothesis.
    let secondary_mock = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/asr"))
        .and(wiremock::matchers::header("X-Language", "en"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(secondary_body()))
        .mount(&secondary_mock)
        .await;
    let tertiary_mock = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/asr"))
        .and(wiremock::matchers::header("X-Language", "en"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(tertiary_body()))
        .mount(&tertiary_mock)
        .await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut request = make_request_json(2, 0.99, -100.0);
    request["language"] = serde_json::json!("es");
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");
    let escalated: Vec<&serde_json::Value> = segments
        .iter()
        .filter(|s| s["escalated"].as_bool() == Some(true))
        .collect();
    assert!(!escalated.is_empty(), "expected an escalated segment");
    for segment in escalated {
        let hypotheses = segment["hypotheses"]
            .as_array()
            .expect("escalated has hypotheses");
        assert_eq!(
            hypotheses.len(),
            3,
            "3 hypotheses prove both secondary AND tertiary received the hint: {segment}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 7 — segment-level confidence equals agreement score (non-unanimous)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_segment_level_confidence() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;

    // Secondary agrees with primary ("hello world"); tertiary disagrees on the
    // first word ("helo") so the ROVER vote is NOT unanimous.
    let secondary_mock = wiremock::MockServer::start().await;
    mount_secondary_text(&secondary_mock, "hello world", 0.9).await;
    let tertiary_mock = wiremock::MockServer::start().await;
    mount_tertiary(
        &tertiary_mock,
        "helo world",
        serde_json::json!([
            { "text": "helo", "confidence": 0.7, "start": 0.0, "end": 0.5 },
            { "text": "world", "confidence": 0.7, "start": 0.5, "end": 1.0 }
        ]),
    )
    .await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(2, 0.99, -100.0);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    let escalated: Vec<&serde_json::Value> = segments
        .iter()
        .filter(|s| s["escalated"].as_bool() == Some(true))
        .collect();
    assert!(!escalated.is_empty(), "expected an escalated segment");
    for segment in escalated {
        let confidence = segment["confidence"].as_f64().expect("confidence");
        let agreement = segment["agreement_score"]
            .as_f64()
            .expect("agreement_score");
        assert!(
            (confidence - agreement).abs() < 1e-9,
            "confidence ({confidence}) must equal agreement_score ({agreement})"
        );
        assert!(
            confidence > 0.0 && confidence < 1.0,
            "non-unanimous vote margin must be strictly in (0.0, 1.0), got {confidence}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 8 — long audio stress smoke test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rover_width2_long_audio_stress() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();

    // Long speech-like audio. NOTE (deviation from plan): the gateway's
    // multipart upload path is capped by axum's default 2 MB body limit
    // (multer rejects larger fields with "Error parsing multipart/form-data"),
    // and we may not modify `services/*`. 180 s of 16 kHz 16-bit PCM is
    // ~5.76 MB — too large. We therefore use the largest comfortably-fitting
    // duration (~48 s ≈ 1.5 MB), which still exercises the full pipeline on a
    // long in-memory buffer without OOM.
    let mut samples = Vec::new();
    for _ in 0..16 {
        samples.extend(sap_audio::io::generate_speech_like(16000, 3.0));
    }
    let audio_bytes = samples_to_wav(&samples);

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(200.0).await;
    let secondary_mock = start_secondary_mock(200).await;
    let tertiary_mock = start_tertiary_mock(200).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new(secondary_mock.uri()),
        SherpaOnnxTertiaryClient::new(tertiary_mock.uri()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(2, 0.99, -100.0);
    let started = Instant::now();
    let result = submit_and_collect(port, &audio_bytes, &request, 600).await;
    let elapsed = started.elapsed();
    eprintln!(
        "[rover_width2_long_audio_stress] job completed in {elapsed:?} ({} s)",
        elapsed.as_secs_f64()
    );

    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one merged segment");
    let merged_text: String = segments
        .iter()
        .map(|s| s["text"].as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        !merged_text.trim().is_empty(),
        "long-audio job must produce non-empty merged text"
    );

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}
