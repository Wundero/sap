//! End-to-end QA agreement scoring / flagging (Phase 07) integration test.
//!
//! Spawns gateway + all 7 stage workers as tokio tasks with wiremock-backed
//! model services (asr-primary + asr-secondary + asr-tertiary + diarization),
//! submits jobs, and verifies the QA-scoring surface of the final response:
//! `agreement_score` (float|null), `flagged_for_review` (bool), `hypotheses`
//! (array|null), and `contested_spans` (array|null; 3-way only).
//!
//! ## Requirements
//! - Redis running at `redis://127.0.0.1:6379/` (docker compose up -d)
//! - Run with cargo test --test qa_scoring -- --test-threads=1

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

/// Build a `TranscriptionRequest` JSON value with escalation + QA parameters.
fn make_request_json(
    escalation_width: u8,
    escalation_threshold: f64,
    snr_threshold: f64,
    qa_flag_threshold: f64,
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
        "qa_flag_threshold": qa_flag_threshold,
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
// Scenario 1 — width=1 escalation yields 2-way WER agreement score
// ---------------------------------------------------------------------------

#[tokio::test]
async fn width_1_escalated_gets_wer_agreement_score() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-5.0).await;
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

    let request = make_request_json(1, 0.99, -100.0, 0.7);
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
        assert!(
            segment["agreement_score"].is_number(),
            "escalated agreement_score must be a JSON number: {segment}"
        );
        assert!(
            segment["flagged_for_review"].is_boolean(),
            "flagged_for_review must be a bool: {segment}"
        );
        let hypotheses = segment["hypotheses"]
            .as_array()
            .expect("escalated segment has hypotheses array");
        assert_eq!(hypotheses.len(), 2, "width=1 yields primary + secondary");
        let models: Vec<&str> = hypotheses
            .iter()
            .map(|h| h["model"].as_str().expect("hypothesis model"))
            .collect();
        assert_eq!(models, vec!["asr-primary", "asr-secondary"]);
        assert!(
            segment["contested_spans"].is_null(),
            "2-way segments have no contested_spans: {segment}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 2 — width=2 escalation yields 3-way vote margin + contested spans
// ---------------------------------------------------------------------------

#[tokio::test]
async fn width_2_escalated_gets_margin_and_contested_spans() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    // Primary confidence = exp(ln(0.4)) = 0.4. Each primary word then votes
    // with weight 0.4, so a 3-way split column of confidences 0.4/0.35/0.25
    // deterministically yields a vote margin of 0.4 (< 0.6 → contested).
    let primary_mock = start_primary_mock(0.4_f64.ln()).await;
    let diarize_mock = start_diarize_mock(10.0).await;

    let secondary_mock = wiremock::MockServer::start().await;
    mount_secondary_text(&secondary_mock, "bonjour monde", 0.35).await;
    let tertiary_mock = wiremock::MockServer::start().await;
    mount_tertiary(
        &tertiary_mock,
        "hallo welt",
        serde_json::json!([
            { "text": "hallo", "confidence": 0.25, "start": 0.0, "end": 0.5 },
            { "text": "welt", "confidence": 0.25, "start": 0.5, "end": 1.0 }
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

    let request = make_request_json(2, 0.99, -100.0, 0.99);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    let escalated: Vec<&serde_json::Value> = segments
        .iter()
        .filter(|s| s["escalated"].as_bool() == Some(true))
        .collect();
    assert!(
        !escalated.is_empty(),
        "expected at least one escalated segment"
    );

    for segment in escalated {
        assert!(
            segment["agreement_score"].is_number(),
            "escalated agreement_score must be a JSON number: {segment}"
        );
        let score = segment["agreement_score"].as_f64().expect("score f64");
        assert!(
            score > 0.0 && score <= 1.0,
            "agreement_score must be in (0.0, 1.0], got {score}"
        );

        let hypotheses = segment["hypotheses"]
            .as_array()
            .expect("escalated segment has hypotheses array");
        assert_eq!(hypotheses.len(), 3, "width=2 yields three hypotheses");
        let models: Vec<&str> = hypotheses
            .iter()
            .map(|h| h["model"].as_str().expect("hypothesis model"))
            .collect();
        assert_eq!(models, vec!["asr-primary", "asr-secondary", "asr-tertiary"]);

        // Shape: every span has the four documented keys with the right types.
        let spans = segment["contested_spans"]
            .as_array()
            .expect("3-way segment has contested_spans array");
        assert!(!spans.is_empty(), "expected a contested span: {segment}");
        for span in spans {
            assert!(
                span["start_word"].as_u64().is_some(),
                "start_word must be an int: {span}"
            );
            assert!(
                span["end_word"].as_u64().is_some(),
                "end_word must be an int: {span}"
            );
            assert!(span["text"].is_string(), "text must be a string: {span}");
            assert!(span["margin"].is_f64(), "margin must be a float: {span}");
        }

        // Deterministic: primary "hello world" vs secondary "bonjour monde" vs
        // tertiary "hallo welt" → both columns split 0.4/0.35/0.25 → one
        // contested span covering both words with margin 0.4.
        assert_eq!(spans[0]["start_word"].as_u64(), Some(0));
        assert_eq!(spans[0]["end_word"].as_u64(), Some(1));
        assert_eq!(spans[0]["text"].as_str(), Some("hello world"));
        let margin = spans[0]["margin"].as_f64().expect("margin f64");
        assert!(
            margin < 0.6 && margin > 0.0,
            "contested span margin must be in (0.0, 0.6), got {margin}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 3 — width=0 passthrough is never scored or flagged
// ---------------------------------------------------------------------------

#[tokio::test]
async fn width_0_never_scores_or_flags() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;

    let _workers = spawn_all_workers(
        REDIS_URL,
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        HttpAsrSecondaryClient::new("http://127.0.0.1:9".to_string()),
        SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".to_string()),
    );
    let port = spawn_gateway(&sv_path, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let request = make_request_json(0, 0.99, -100.0, 0.7);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");
    for segment in segments {
        assert_eq!(
            segment["escalated"].as_bool(),
            Some(false),
            "width=0 never escalates: {segment}"
        );
        assert!(
            segment["agreement_score"].is_null(),
            "agreement_score must be null: {segment}"
        );
        assert_eq!(
            segment["flagged_for_review"].as_bool(),
            Some(false),
            "never flagged: {segment}"
        );
        assert!(
            segment["hypotheses"].is_null(),
            "hypotheses must be null: {segment}"
        );
        assert!(
            segment["contested_spans"].is_null(),
            "contested_spans must be null: {segment}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 4 — qa_flag_threshold override changes flagging behavior
// ---------------------------------------------------------------------------

#[tokio::test]
async fn qa_flag_threshold_override_changes_flagging() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock(-3.0).await;
    let diarize_mock = start_diarize_mock(10.0).await;
    // "hello word" vs primary "hello world" → WER 0.5 → quality 0.5.
    let secondary_mock = wiremock::MockServer::start().await;
    mount_secondary_text(&secondary_mock, "hello word", 0.8).await;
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

    // Aggressive: threshold 0.99 → quality 0.5 < 0.99 → flagged.
    let aggressive = make_request_json(1, 0.99, -100.0, 0.99);
    let aggressive_result = submit_and_collect(port, &audio_bytes, &aggressive, 150).await;
    let aggressive_id = aggressive_result["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    // Lenient: threshold 0.01 → quality 0.5 >= 0.01 → not flagged.
    let lenient = make_request_json(1, 0.99, -100.0, 0.01);
    let lenient_result = submit_and_collect(port, &audio_bytes, &lenient, 150).await;
    let lenient_id = lenient_result["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    let aggressive_flagged = aggressive_result["segments"]
        .as_array()
        .expect("segments array")
        .iter()
        .filter(|s| s["flagged_for_review"].as_bool() == Some(true))
        .count();
    let lenient_flagged = lenient_result["segments"]
        .as_array()
        .expect("segments array")
        .iter()
        .filter(|s| s["flagged_for_review"].as_bool() == Some(true))
        .count();

    assert!(
        aggressive_flagged >= 1,
        "aggressive job should flag at least one segment, got {aggressive_flagged}"
    );
    assert_eq!(
        lenient_flagged, 0,
        "lenient job should flag no segments, got {lenient_flagged}"
    );
    assert!(
        aggressive_flagged > lenient_flagged,
        "aggressive threshold must flag more segments than lenient"
    );

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &aggressive_id).await;
    cleanup_job(&mut conn, &lenient_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 5 — flagged segments retain hypotheses; non-escalated never do
// ---------------------------------------------------------------------------

#[tokio::test]
async fn flagged_segments_retain_hypotheses() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_two_segment_audio();

    // First transcription call returns HIGH confidence (no escalation),
    // subsequent calls return LOW confidence (escalation + flagging).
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

    let request = make_request_json(1, 0.5, -20.0, 0.99);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert_eq!(segments.len(), 2, "expected 2 segments, got {segments:?}");

    let mut flagged_count = 0;
    let mut non_escalated_count = 0;
    for segment in segments {
        let escalated = segment["escalated"].as_bool().expect("escalated bool");
        let flagged = segment["flagged_for_review"]
            .as_bool()
            .expect("flagged bool");
        if flagged {
            flagged_count += 1;
            assert!(
                segment["hypotheses"].is_array(),
                "flagged segment must retain hypotheses: {segment}"
            );
        }
        if !escalated {
            non_escalated_count += 1;
            assert!(
                segment["hypotheses"].is_null(),
                "non-escalated segment must have null hypotheses: {segment}"
            );
        }
    }
    assert!(flagged_count >= 1, "expected at least one flagged segment");
    assert_eq!(
        non_escalated_count, 1,
        "expected exactly one non-escalated segment"
    );

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 6 — final response schema includes all QA fields
// ---------------------------------------------------------------------------

#[tokio::test]
async fn final_response_schema_has_all_qa_fields() {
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

    let request = make_request_json(2, 0.99, -100.0, 0.99);
    let result = submit_and_collect(port, &audio_bytes, &request, 150).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"]
        .as_array()
        .expect("top-level segments array");
    assert!(!segments.is_empty(), "expected at least one segment");

    const QA_KEYS: [&str; 4] = [
        "agreement_score",
        "flagged_for_review",
        "hypotheses",
        "contested_spans",
    ];
    for segment in segments {
        let obj = segment.as_object().expect("segment must be a JSON object");
        for key in QA_KEYS {
            assert!(
                obj.contains_key(key),
                "segment missing QA key '{key}': {segment}"
            );
        }
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}
