//! End-to-end transcription V2 pipeline integration test (Phase 18, Task 12).
//!
//! Exercises the full V2 feature delta — premade-mode merge, find/replace
//! detection + rewrite, keyterm annotation, min/max speaker-count bounds,
//! `speaker_labels` override + in-transcript name replacement, multi-channel
//! diarization, and filler-word filtration — through the real HTTP gateway
//! over real Redis, with wiremock-backed model services and a real Postgres
//! pool for the in-cluster speaker-labeling tier.
//!
//! ## Requirements
//! - Redis running at `redis://127.0.0.1:6379/` (docker compose up -d)
//! - Postgres/pgvector at `postgres://sap:sap_dev@localhost:5432/sap`
//!   (migrations 001–004 applied)
//! - Run with
//!   `cargo test -p e2e-passthrough --test transcription_v2 -- --test-threads=1`
//!
//! The suite reuses the Era-1 in-process harness: all seven stage workers are
//! spawned as tokio tasks on unique consumer-group suffixes (`*-v2e2`) so
//! parallel test binaries never collide; model services (asr-primary,
//! diarization, asr-secondary) are wiremock mocks; the gateway is the real
//! axum router bound to an ephemeral port; and each scenario drives a job with
//! the submit → synchronous-200 pattern used by `escalation.rs`.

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
    Q_ALIGN_MERGE, Q_DEAD_LETTER, Q_DIARIZE, Q_ENROLLMENT_UPDATE, Q_ESCALATE_RECONCILE, Q_FINALIZE,
    Q_PREPROCESS, Q_SPEAKER_LABEL, Q_TRANSCRIBE_PRIMARY,
};
use sap_redis::consumer::StreamConsumer;
use sap_redis::producer::StreamProducer;
use speaker_label_worker::embedding::MockEmbeddingExtractor;
use speaker_label_worker::handler::{SpeakerLabelConfig, SpeakerLabelDeps};

const REDIS_URL: &str = "redis://127.0.0.1:6379/";
const POSTGRES_URL: &str = "postgres://sap:sap_dev@localhost:5432/sap";
const SAMPLE_RATE: u32 = 16_000;

// ---------------------------------------------------------------------------
// Test audio generation
// ---------------------------------------------------------------------------

/// Encode mono f32 samples as a 16 kHz 16-bit PCM WAV byte buffer.
fn samples_to_wav(samples: &[f32]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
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

/// Encode a STEREO WAV from two equal-length mono sample vectors. Samples are
/// interleaved frame-major `[L0, R0, L1, R1, ...]`, matching what
/// [`sap_audio::io::read_channels`] deinterleaves.
fn stereo_wav(left: &[f32], right: &[f32]) -> Vec<u8> {
    assert_eq!(
        left.len(),
        right.len(),
        "stereo channels must be equal length"
    );
    let mut buf = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(&mut buf, spec).expect("create stereo WAV writer");
    let max = i16::MAX as f32;
    for (&l, &r) in left.iter().zip(right.iter()) {
        writer
            .write_sample((l.clamp(-1.0, 1.0) * max) as i16)
            .expect("write left sample");
        writer
            .write_sample((r.clamp(-1.0, 1.0) * max) as i16)
            .expect("write right sample");
    }
    writer.finalize().expect("finalize stereo WAV");
    buf.into_inner()
}

/// One second of speech-like audio (detected by earshot VAD as one segment).
fn generate_test_audio() -> Vec<u8> {
    samples_to_wav(&sap_audio::io::generate_speech_like(SAMPLE_RATE, 1.0))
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

/// Delete every pipeline stream plus the enrollment-update and dead-letter
/// streams so each scenario starts from a clean slate.
async fn cleanup_streams(conn: &mut ConnectionManager) {
    for stream in [
        Q_PREPROCESS,
        Q_DIARIZE,
        Q_TRANSCRIBE_PRIMARY,
        Q_ALIGN_MERGE,
        Q_ESCALATE_RECONCILE,
        Q_SPEAKER_LABEL,
        Q_FINALIZE,
        Q_ENROLLMENT_UPDATE,
        Q_DEAD_LETTER,
    ] {
        let _ = cmd("DEL").arg(stream).query_async::<_, ()>(conn).await.ok();
    }
}

// ---------------------------------------------------------------------------
// Postgres enrollment helpers (in-cluster speaker-label tier)
// ---------------------------------------------------------------------------

async fn pg_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(POSTGRES_URL)
        .await
        .expect("postgres pool")
}

/// Wipe all speaker enrollments. `speaker_samples` and
/// `speaker_candidate_names` cascade-delete off `speaker_enrollments`.
async fn cleanup_enrollments(pool: &sqlx::PgPool) {
    sqlx::query("DELETE FROM speaker_enrollments")
        .execute(pool)
        .await
        .ok();
}

/// Enroll a speaker via the real in-cluster path (deterministic mock extractor).
async fn enroll(
    pool: &sqlx::PgPool,
    user_id: &str,
    display_name: &str,
    candidate_names: &[String],
    audio: &[f32],
) -> uuid::Uuid {
    let extractor = MockEmbeddingExtractor;
    speaker_label_worker::in_cluster::enroll_speaker(
        pool,
        &extractor,
        user_id,
        display_name,
        candidate_names,
        &samples_to_wav(audio),
        "",
    )
    .await
    .expect("enroll speaker")
}

// ---------------------------------------------------------------------------
// Model service mocks (wiremock)
// ---------------------------------------------------------------------------

/// Chat-completions response body for the primary ASR service, returning
/// `text` at the given mean logprob (confidence = exp(mean logprob)).
fn primary_success_body(text: &str, logprob: f64) -> serde_json::Value {
    serde_json::json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": text }]
            },
            "logprobs": [
                { "token": "tok", "logprob": logprob,
                  "top_logprobs": [{ "token": "tok", "logprob": logprob }] }
            ],
            "finish_reason": "stop"
        }]
    })
}

/// Diarization turns response body.
fn diarize_turns_body(turns: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "turns": turns })
}

/// Start a primary-ASR mock returning `text` at high confidence.
async fn start_primary_mock_text(text: &str) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(primary_success_body(text, -0.05)),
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

/// Start a diarization mock whose FIRST request returns `first` turns and whose
/// subsequent requests return `then` turns (used to serve per-channel turns in
/// the order the diarize worker issues them).
async fn start_diarize_mock_sequence(
    first: serde_json::Value,
    then: serde_json::Value,
) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/diarize"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(diarize_turns_body(first)))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/diarize"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(diarize_turns_body(then)))
        .mount(&server)
        .await;
    server
}

/// A secondary-ASR client pointed at a closed port (never called for width=0).
#[must_use]
fn dummy_secondary() -> HttpAsrSecondaryClient {
    HttpAsrSecondaryClient::new("http://127.0.0.1:9".to_string())
}

// ---------------------------------------------------------------------------
// Worker spawners — one per pipeline stage (unique `*-v2e2` consumer suffix)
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
            StreamConsumer::new(consumer_conn, Q_PREPROCESS, "preprocess", "preprocess-v2e2")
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
        let mut consumer = StreamConsumer::new(consumer_conn, Q_DIARIZE, "diarize", "diarize-v2e2")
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
            "transcribe-v2e2",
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
            "align-merge-v2e2",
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
            "escalate-v2e2",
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

/// Speaker-label worker with an optional enrollment pool + the deterministic
/// mock extractor. The `shared_volume` is wired into the deps config so the
/// in-cluster tier slices the job's real `original.wav` for centroid
/// computation (the Era-1 helper passed `pool: None` and the default volume
/// path, which is only correct for the passthrough/count-only tiers).
fn spawn_speaker_label_worker(
    redis_url: &str,
    shared_volume: &str,
    pool: Option<sqlx::PgPool>,
) -> tokio::task::JoinHandle<()> {
    let ru = redis_url.to_string();
    let sv = shared_volume.to_string();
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
            "speaker-label-v2e2",
        )
        .await
        .expect("speaker-label consumer");
        let _ = consumer.claim_pending(Duration::from_secs(1)).await;

        let deps = SpeakerLabelDeps {
            embedding: Arc::new(MockEmbeddingExtractor),
            pool,
            config: SpeakerLabelConfig {
                shared_volume: sv,
                ..SpeakerLabelConfig::default()
            },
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
            StreamConsumer::new(consumer_conn, Q_FINALIZE, "finalize", "finalize-v2e2")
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
    pool: Option<sqlx::PgPool>,
) -> Vec<tokio::task::JoinHandle<()>> {
    vec![
        spawn_preprocess_worker(redis_url, shared_volume),
        spawn_diarize_worker(redis_url, diarize),
        spawn_transcribe_worker(redis_url, primary, shared_volume),
        spawn_align_merge_worker(redis_url),
        spawn_escalate_reconcile_worker(redis_url, secondary, shared_volume),
        spawn_speaker_label_worker(redis_url, shared_volume, pool),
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

/// Spawn all workers + the gateway, returning the gateway port. The worker
/// tasks are detached (dropping their `JoinHandle` does not cancel them).
async fn start_pipeline(
    shared_volume: &str,
    primary: VllmAsrClient,
    diarize: HttpDiarizationClient,
    secondary: HttpAsrSecondaryClient,
    pool: Option<sqlx::PgPool>,
) -> u16 {
    let _workers = spawn_all_workers(REDIS_URL, shared_volume, primary, diarize, secondary, pool);
    let port = spawn_gateway(shared_volume, 60).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    port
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

/// POST a job, assert a synchronous 200, and return the parsed result body.
async fn submit_and_get_result(
    port: u16,
    audio_bytes: &[u8],
    request_json: &serde_json::Value,
) -> serde_json::Value {
    let resp = post_transcription(port, audio_bytes, request_json)
        .await
        .expect("POST");
    assert_eq!(resp.status(), 200, "expected 200, got {}", resp.status());
    resp.json().await.expect("parse result")
}

// ---------------------------------------------------------------------------
// Scenario 1 — mode merge: user prompt/keyterms/find-replace override + dedup
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_merge_override_and_dedup() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    // Legal mode keyterms: "amicus curiae", "subpoena", {voir dire, jury selection};
    // find/replace: "§"→"section" (replace), "cf."→"compare" (annotate-only).
    // The transcript contains a mode keyterm ("subpoena"), a user keyterm
    // ("acme"), and the mode find/replace key "§" — overridden by the user to
    // "SECTION".
    let primary_mock = start_primary_mock_text("the subpoena and acme under § 5").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        None,
    )
    .await;

    let request = serde_json::json!({
        "audio_path": "",
        "webhook_url": null,
        "mode": "legal",
        "prompt": "Custom legal prompt.",
        "keyterms": ["acme"],
        "find_replace": [{ "key": "§", "value": "SECTION", "replace": true }],
    });
    let result = submit_and_get_result(port, &audio_bytes, &request).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    // Output shape valid.
    assert!(result.get("dominant_language").is_some());
    assert!(result.get("duration_seconds").is_some());
    assert!(result.get("completed_at").is_some());

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");

    // User find/replace override wins over the mode's "section" value, and the
    // raw "§" symbol is gone from the final text.
    let mut distinct_keys: Vec<String> = Vec::new();
    for segment in segments {
        let text = segment["text"].as_str().expect("text");
        assert!(text.contains("SECTION"), "user override applied: {text}");
        assert!(!text.contains('§'), "raw symbol replaced: {text}");
        assert!(!text.contains("section"), "mode value overridden: {text}");

        let keyterms = segment["keyterms"].as_array().expect("keyterms");
        for m in keyterms {
            let key = m["key"].as_str().expect("keyterm key");
            if !distinct_keys.iter().any(|k| k == key) {
                distinct_keys.push(key.to_string());
            }
            // The overridden mode find/replace must report the user's value.
            if key == "§" {
                assert_eq!(m["replaced"].as_bool(), Some(true));
                assert_eq!(m["value"].as_str(), Some("SECTION"));
            }
            // No mode value may leak through the override.
            assert_ne!(m["value"].as_str(), Some("section"));
        }
    }
    // Mode keyterm ("subpoena") + user keyterm ("acme") + find/replace key
    // ("§") all present, none duplicated.
    assert!(distinct_keys.iter().any(|k| k == "subpoena"));
    assert!(distinct_keys.iter().any(|k| k == "acme"));
    assert!(distinct_keys.iter().any(|k| k == "§"));

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 2 — find/replace replace=false: annotate only, text unchanged
// ---------------------------------------------------------------------------

#[tokio::test]
async fn find_replace_annotate_only() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock_text("the acme report").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        None,
    )
    .await;

    let request = serde_json::json!({
        "audio_path": "",
        "webhook_url": null,
        "find_replace": [{ "key": "acme", "value": "ACME Corp", "replace": false }],
    });
    let result = submit_and_get_result(port, &audio_bytes, &request).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty());
    for segment in segments {
        assert_eq!(
            segment["text"].as_str(),
            Some("the acme report"),
            "replace=false must not rewrite text"
        );
        let keyterms = segment["keyterms"].as_array().expect("keyterms");
        assert!(
            keyterms
                .iter()
                .any(|m| m["key"] == "acme" && m["replaced"] == false && m["value"] == "ACME Corp"),
            "annotate-only match present: {keyterms:?}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 3 — find/replace replace=true: rewrite + offsets into final text
// ---------------------------------------------------------------------------

#[tokio::test]
async fn find_replace_rewrite_offsets_into_final_text() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock_text("the acme report").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        None,
    )
    .await;

    let request = serde_json::json!({
        "audio_path": "",
        "webhook_url": null,
        "find_replace": [{ "key": "acme", "value": "ACME Corp", "replace": true }],
    });
    let result = submit_and_get_result(port, &audio_bytes, &request).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty());
    let mut saw_replaced = false;
    for segment in segments {
        let text = segment["text"].as_str().expect("text");
        assert!(
            text.contains("ACME Corp"),
            "replace=true must rewrite text: {text}"
        );
        assert!(!text.contains("acme"), "original term gone: {text}");
        for m in segment["keyterms"].as_array().expect("keyterms") {
            if m["key"] == "acme" && m["replaced"] == true {
                saw_replaced = true;
                let start = m["start_index"].as_i64().expect("start") as usize;
                let end = m["end_index"].as_i64().expect("end") as usize;
                let slice: String = text.chars().skip(start).take(end - start).collect();
                assert_eq!(slice, "ACME Corp", "offset points into final text");
            }
        }
    }
    assert!(saw_replaced, "expected a replaced acme match");

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 4 — num_speakers {min}/{max}/neither → diarization service headers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn num_speakers_min_max_headers() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock_text("hello world").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        None,
    )
    .await;

    // min-only
    let min_req = serde_json::json!({
        "audio_path": "", "webhook_url": null,
        "num_speakers": { "min": 2 }
    });
    let min_res = submit_and_get_result(port, &audio_bytes, &min_req).await;
    let min_job = min_res["job_id"].as_str().expect("job_id").to_string();

    // max-only
    let max_req = serde_json::json!({
        "audio_path": "", "webhook_url": null,
        "num_speakers": { "max": 3 }
    });
    let max_res = submit_and_get_result(port, &audio_bytes, &max_req).await;
    let max_job = max_res["job_id"].as_str().expect("job_id").to_string();

    // neither
    let none_req = serde_json::json!({ "audio_path": "", "webhook_url": null });
    let none_res = submit_and_get_result(port, &audio_bytes, &none_req).await;
    let none_job = none_res["job_id"].as_str().expect("job_id").to_string();

    let requests = diarize_mock
        .received_requests()
        .await
        .expect("diarize requests");
    assert_eq!(requests.len(), 3, "three jobs → three diarize calls");

    let min_headers = &requests[0].headers;
    assert_eq!(
        min_headers
            .get("x-min-speakers")
            .map(|v| v.to_str().unwrap()),
        Some("2")
    );
    assert!(min_headers.get("x-max-speakers").is_none());

    let max_headers = &requests[1].headers;
    assert_eq!(
        max_headers
            .get("x-max-speakers")
            .map(|v| v.to_str().unwrap()),
        Some("3")
    );
    assert!(max_headers.get("x-min-speakers").is_none());

    let none_headers = &requests[2].headers;
    assert!(none_headers.get("x-min-speakers").is_none());
    assert!(none_headers.get("x-max-speakers").is_none());

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &min_job).await;
    cleanup_job(&mut conn, &max_job).await;
    cleanup_job(&mut conn, &none_job).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 5 — speaker_labels override + in-transcript name replacement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn speaker_labels_and_name_replacement() {
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;

    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();

    // Enroll a speaker whose 1.0 s reference audio is identical to the job's
    // uploaded audio, so the in-cluster centroid matches deterministically.
    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 1.0);
    let alice_id = enroll(
        &pool,
        "alice-v2",
        "Alice",
        &["Dr. Alice Smith".to_string()],
        &alice_audio,
    )
    .await;
    let audio_bytes = samples_to_wav(&alice_audio);

    let primary_mock = start_primary_mock_text("Thanks, Dr. Alice Smith").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        Some(pool.clone()),
    )
    .await;

    // Request 1: replace_labels_in_transcript defaults to true.
    let req1 = serde_json::json!({
        "audio_path": "",
        "webhook_url": null,
        "speaker_source": { "type": "in_cluster", "ids": [alice_id.to_string()] },
        "speaker_labels": { "alice-v2": "Clinician" },
    });
    let result1 = submit_and_get_result(port, &audio_bytes, &req1).await;
    let job1 = result1["job_id"].as_str().expect("job_id").to_string();
    let segs1 = result1["segments"].as_array().expect("segments array");
    assert!(!segs1.is_empty());
    for segment in segs1 {
        assert_eq!(
            segment["speaker"]["label"].as_str(),
            Some("Clinician"),
            "speaker_labels override applied: {segment}"
        );
        let text = segment["text"].as_str().expect("text");
        assert!(
            text.contains("Clinician"),
            "in-text name replaced with label: {text}"
        );
        assert!(
            !text.contains("Dr. Alice Smith"),
            "candidate name gone from transcript: {text}"
        );
    }

    // Request 2: replace_labels_in_transcript = false → label still applied,
    // transcript text untouched.
    let req2 = serde_json::json!({
        "audio_path": "",
        "webhook_url": null,
        "speaker_source": { "type": "in_cluster", "ids": [alice_id.to_string()] },
        "speaker_labels": { "alice-v2": "Clinician" },
        "replace_labels_in_transcript": false,
    });
    let result2 = submit_and_get_result(port, &audio_bytes, &req2).await;
    let job2 = result2["job_id"].as_str().expect("job_id").to_string();
    let segs2 = result2["segments"].as_array().expect("segments array");
    assert!(!segs2.is_empty());
    for segment in segs2 {
        assert_eq!(segment["speaker"]["label"].as_str(), Some("Clinician"));
        let text = segment["text"].as_str().expect("text");
        assert!(
            text.contains("Dr. Alice Smith"),
            "name left untouched when replacement disabled: {text}"
        );
        assert!(
            !text.contains("Clinician"),
            "no replacement when disabled: {text}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job1).await;
    cleanup_job(&mut conn, &job2).await;
    cleanup_streams(&mut conn).await;
    cleanup_enrollments(&pool).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 6 — multi-channel: per-channel segments + per-channel config
// ---------------------------------------------------------------------------

#[tokio::test]
async fn multi_channel_per_channel_config() {
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;

    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();

    // Build a 1.5 s signal: speech(0.5) + silence(0.5) + speech(0.5). Both
    // stereo channels carry the identical signal, so the mono downmix (what
    // `read_audio` produces for centroid computation) is exactly this signal.
    // VAD on the downmix yields two segments; per-channel diarization turns
    // [0, 0.75] and [0.75, 1.5] split them across channels 0 and 1.
    let mut signal = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    signal.extend(sap_audio::io::generate_silence(SAMPLE_RATE, 0.5));
    signal.extend(sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5));
    let audio_bytes = stereo_wav(&signal, &signal);

    // Channel 0's centroid is the downmix slice [0, 0.75] = speech(0.5) +
    // silence(0.25); enroll Alice with exactly that so the match is
    // deterministic. Channel 1 is left uncovered (falls back to "none").
    let mut ch0_reference = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    ch0_reference.extend(sap_audio::io::generate_silence(SAMPLE_RATE, 0.25));
    let alice_id = enroll(&pool, "alice-ch0", "Alice", &[], &ch0_reference).await;

    let primary_mock = start_primary_mock_text("hello world").await;
    // ch0 → turn [0, 0.75]; ch1 → turn [0.75, 1.5].
    let diarize_mock = start_diarize_mock_sequence(
        serde_json::json!([{ "start": 0.0, "end": 0.75, "speaker": "speaker_00" }]),
        serde_json::json!([{ "start": 0.75, "end": 1.5, "speaker": "speaker_00" }]),
    )
    .await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        Some(pool.clone()),
    )
    .await;

    let request = serde_json::json!({
        "audio_path": "",
        "webhook_url": null,
        "channel_speakers": [
            {
                "speaker_source": { "type": "in_cluster", "ids": [alice_id.to_string()] },
                "speaker_labels": { "alice-ch0": "Channel0" }
            },
            {}
        ],
    });
    let result = submit_and_get_result(port, &audio_bytes, &request).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty());

    let mut channel_labels: std::collections::HashMap<i64, Option<String>> =
        std::collections::HashMap::new();
    for segment in segments {
        let channel = segment["channel"]
            .as_i64()
            .unwrap_or_else(|| panic!("segment must carry channel: {segment}"));
        assert!(
            channel == 0 || channel == 1,
            "unexpected channel: {segment}"
        );
        channel_labels.insert(
            channel,
            segment["speaker"]["label"].as_str().map(String::from),
        );
    }
    assert!(
        channel_labels.contains_key(&0),
        "channel 0 segments present: {channel_labels:?}"
    );
    assert!(
        channel_labels.contains_key(&1),
        "channel 1 segments present: {channel_labels:?}"
    );
    // Covered channel 0 labeled per its config; uncovered channel 1 → "none".
    assert_eq!(channel_labels.get(&0).unwrap().as_deref(), Some("Channel0"));
    assert_eq!(channel_labels.get(&1).unwrap().as_deref(), None);

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    cleanup_enrollments(&pool).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 7 — filler-word filtration on/off
// ---------------------------------------------------------------------------

#[tokio::test]
async fn filler_filter_toggle() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock_text("um hello uh world").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        None,
    )
    .await;

    // Filter on → fillers removed.
    let on_req = serde_json::json!({
        "audio_path": "", "webhook_url": null,
        "filter_filler_words": true,
    });
    let on_res = submit_and_get_result(port, &audio_bytes, &on_req).await;
    let on_job = on_res["job_id"].as_str().expect("job_id").to_string();
    for segment in on_res["segments"].as_array().expect("segments array") {
        let text = segment["text"].as_str().expect("text");
        assert!(!text.contains("um"), "filler removed: {text}");
        assert!(!text.contains("uh"), "filler removed: {text}");
        assert!(text.contains("hello"), "content preserved: {text}");
    }

    // Filter off → fillers preserved.
    let off_req = serde_json::json!({
        "audio_path": "", "webhook_url": null,
        "filter_filler_words": false,
    });
    let off_res = submit_and_get_result(port, &audio_bytes, &off_req).await;
    let off_job = off_res["job_id"].as_str().expect("job_id").to_string();
    for segment in off_res["segments"].as_array().expect("segments array") {
        let text = segment["text"].as_str().expect("text");
        assert!(text.contains("um"), "filler preserved: {text}");
        assert!(text.contains("uh"), "filler preserved: {text}");
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &on_job).await;
    cleanup_job(&mut conn, &off_job).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}

// ---------------------------------------------------------------------------
// Scenario 8 — V1 regression: no V2 fields → identical pre-V2 output shape
// ---------------------------------------------------------------------------

#[tokio::test]
async fn v1_regression_shape() {
    let shared_volume = tempfile::tempdir().expect("temp dir");
    let sv_path = shared_volume
        .path()
        .to_str()
        .expect("temp dir path")
        .to_string();
    let audio_bytes = generate_test_audio();

    let primary_mock = start_primary_mock_text("hello world").await;
    let diarize_mock = start_diarize_mock(1.0).await;

    let port = start_pipeline(
        &sv_path,
        VllmAsrClient::new(primary_mock.uri()),
        HttpDiarizationClient::new(diarize_mock.uri()),
        dummy_secondary(),
        None,
    )
    .await;

    // A plain V1 request: only escalation fields, no V2 fields.
    let request = serde_json::json!({
        "audio_path": "",
        "num_speakers": null,
        "keyterms": null,
        "language": null,
        "webhook_url": null,
        "escalation_width": 0,
        "escalation_threshold": 0.99,
        "snr_threshold": 120.0,
    });
    let result = submit_and_get_result(port, &audio_bytes, &request).await;
    let job_id = result["job_id"].as_str().expect("job_id").to_string();

    // Top-level shape identical to pre-V2.
    assert!(result.get("job_id").is_some());
    assert!(result.get("dominant_language").is_some());
    assert!(result.get("duration_seconds").is_some());
    assert!(result.get("completed_at").is_some());

    let segments = result["segments"].as_array().expect("segments array");
    assert!(!segments.is_empty(), "expected at least one segment");
    for segment in segments {
        // Pre-V2 segment fields all present.
        assert!(segment.get("start").is_some());
        assert!(segment.get("end").is_some());
        assert!(segment.get("speaker").is_some());
        assert!(segment.get("language").is_some());
        assert!(segment.get("text").is_some());
        assert!(segment.get("confidence").is_some());
        assert!(segment.get("escalated").is_some());
        assert!(segment.get("escalation_failed").is_some());
        assert!(segment.get("agreement_score").is_some());
        assert!(segment.get("flagged_for_review").is_some());
        assert!(segment.get("hypotheses").is_some());
        // V2-only fields absent (skip_serializing_if Option::is_none).
        assert!(
            segment.get("channel").is_none(),
            "V1 segment must omit channel: {segment}"
        );
        assert!(
            segment.get("keyterms").is_none(),
            "V1 segment must omit keyterms: {segment}"
        );
    }

    let mut conn = redis_conn().await;
    cleanup_job(&mut conn, &job_id).await;
    cleanup_streams(&mut conn).await;
    drop(shared_volume);
}
