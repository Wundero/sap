//! Speaker-labeling worker-level end-to-end tests.
//!
//! Exercises the speaker-label handler, finalize worker, and enrollment
//! consumer against real Redis and Postgres/pgvector, with a deterministic
//! mock embedding extractor and wiremock-backed external HTTP. Each scenario
//! drives the real handlers directly (worker-level E2E) rather than through
//! the HTTP gateway, which the `escalation`/`passthrough` suites already
//! cover.
//!
//! ## Requirements
//! - Redis at `redis://127.0.0.1:6379/` (docker compose up -d)
//! - Postgres/pgvector at `postgres://sap:sap_dev@localhost:5432/sap`
//! - Run with `cargo test --test speakers -- --test-threads=1`

use std::sync::Arc;

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, Segment, SpeakerCluster, SpeakerCountRange, SpeakerSource};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::{FinalizeMessage, SpeakerLabelMessage};
use sap_queue::streams::{Q_ENROLLMENT_UPDATE, Q_FINALIZE};
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;
use speaker_label_worker::embedding::{
    EmbeddingExtractor, FailingEmbeddingExtractor, MockEmbeddingExtractor,
};
use speaker_label_worker::handler::{SpeakerLabelConfig, SpeakerLabelDeps};
use speaker_label_worker::in_cluster;

const REDIS_URL: &str = "redis://127.0.0.1:6379/";
const POSTGRES_URL: &str = "postgres://sap:sap_dev@localhost:5432/sap";
const SAMPLE_RATE: u32 = 16_000;

// ---------------------------------------------------------------------------
// Infrastructure helpers
// ---------------------------------------------------------------------------

async fn redis_conn() -> ConnectionManager {
    redis::Client::open(REDIS_URL)
        .expect("redis client")
        .get_connection_manager()
        .await
        .expect("connection manager")
}

async fn pg_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(POSTGRES_URL)
        .await
        .expect("postgres pool")
}

fn samples_to_wav(samples: &[f32]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(&mut buf, spec).expect("WAV writer");
    for &s in samples {
        writer
            .write_sample((s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
            .expect("write sample");
    }
    writer.finalize().expect("finalize WAV");
    buf.into_inner()
}

fn segment(cluster_id: &str, start: f64, end: f64) -> Segment {
    Segment {
        start,
        end,
        speaker: SpeakerCluster {
            cluster_id: cluster_id.to_string(),
            label: None,
            confidence: None,
        },
        language: "en".into(),
        text: "hello".into(),
        confidence: 0.9,
        snr: None,
        escalated: false,
        escalation_failed: false,
        agreement_score: None,
        flagged_for_review: false,
        hypotheses: None,
        contested_spans: None,
        channel: None,
        keyterms: None,
    }
}

/// Write the job's original audio and segments into Redis.
async fn seed_job(
    conn: &ConnectionManager,
    shared_volume: &str,
    job_id: &JobId,
    segments: &[Segment],
    audio_samples: &[f32],
) {
    let dir = format!("{shared_volume}/{}", job_id);
    std::fs::create_dir_all(&dir).expect("create job dir");
    sap_audio::io::write_wav(format!("{dir}/original.wav"), audio_samples, SAMPLE_RATE)
        .expect("write original.wav");

    let json = serde_json::to_string(segments).expect("serialize segments");
    let mut write = conn.clone();
    let _: i64 = cmd("HSET")
        .arg(format!("job:{job_id}"))
        .arg("segments")
        .arg(&json)
        .query_async(&mut write)
        .await
        .expect("seed segments");
}

fn deps(pool: Option<sqlx::PgPool>, shared_volume: &str) -> SpeakerLabelDeps {
    SpeakerLabelDeps {
        embedding: Arc::new(MockEmbeddingExtractor),
        pool,
        config: SpeakerLabelConfig {
            shared_volume: shared_volume.to_string(),
            ..SpeakerLabelConfig::default()
        },
    }
}

fn passthrough_deps(shared_volume: &str) -> SpeakerLabelDeps {
    SpeakerLabelDeps {
        embedding: Arc::new(FailingEmbeddingExtractor),
        pool: None,
        config: SpeakerLabelConfig {
            shared_volume: shared_volume.to_string(),
            ..SpeakerLabelConfig::default()
        },
    }
}

async fn cleanup_streams(conn: &ConnectionManager) {
    for stream in [Q_FINALIZE, Q_ENROLLMENT_UPDATE] {
        let mut c = conn.clone();
        let _ = cmd("DEL")
            .arg(stream)
            .query_async::<_, ()>(&mut c)
            .await
            .ok();
    }
}

async fn cleanup_job(conn: &ConnectionManager, job_id: &JobId) {
    let mut c = conn.clone();
    let _ = cmd("DEL")
        .arg(format!("job:{job_id}"))
        .query_async::<_, ()>(&mut c)
        .await
        .ok();
}

async fn cleanup_enrollments(pool: &sqlx::PgPool) {
    sqlx::query("DELETE FROM speaker_samples")
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM speaker_enrollments")
        .execute(pool)
        .await
        .ok();
}

async fn enroll(
    pool: &sqlx::PgPool,
    user_id: &str,
    display_name: &str,
    candidate_names: &[String],
    audio: &[f32],
) -> uuid::Uuid {
    let extractor = MockEmbeddingExtractor;
    in_cluster::enroll_speaker(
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
// Scenario 7 — passthrough (no speaker config) is a true no-op
// ---------------------------------------------------------------------------

#[tokio::test]
async fn passthrough_no_config_is_noop() {
    let conn = redis_conn().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let segments = vec![
        segment("speaker_00", 0.0, 0.5),
        segment("speaker_01", 0.5, 1.0),
    ];
    let audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 1.0);
    seed_job(&conn, &sv, &job_id, &segments, &audio).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: None,
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    // Failing extractor + no pool proves passthrough never touches either.
    speaker_label_worker::handler::handle(conn.clone(), msg, &passthrough_deps(&sv))
        .await
        .expect("passthrough handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().all(|s| s.speaker.label.is_none()));
    assert!(stored.iter().all(|s| s.speaker.confidence.is_none()));
    assert_eq!(stored[0].speaker.cluster_id, "speaker_00");
    assert_eq!(stored[1].speaker.cluster_id, "speaker_01");

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
}

// ---------------------------------------------------------------------------
// Scenario 1 — count-only leaves clusters unlabeled
// ---------------------------------------------------------------------------

#[tokio::test]
async fn count_only_leaves_clusters_unlabeled() {
    let conn = redis_conn().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let segments = vec![
        segment("speaker_00", 0.0, 0.33),
        segment("speaker_01", 0.33, 0.66),
        segment("speaker_02", 0.66, 1.0),
    ];
    let audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 1.0);
    seed_job(&conn, &sv, &job_id, &segments, &audio).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: None,
        num_speakers: Some(SpeakerCountRange {
            min: Some(3),
            max: Some(3),
        }),
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    speaker_label_worker::handler::handle(conn.clone(), msg, &passthrough_deps(&sv))
        .await
        .expect("count-only handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 3);
    assert!(stored.iter().all(|s| s.speaker.label.is_none()));
    assert!(stored.iter().all(|s| s.speaker.confidence.is_none()));

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
}

// ---------------------------------------------------------------------------
// Scenario 2 — in-cluster matching labels enrolled speakers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn in_cluster_matches_enrolled_speakers() {
    let conn = redis_conn().await;
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let bob_audio = sap_audio::io::generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
    let alice_id = enroll(&pool, "alice-e2e", "Alice", &[], &alice_audio).await;
    let bob_id = enroll(&pool, "bob-e2e", "Bob", &[], &bob_audio).await;

    let segments = vec![
        segment("speaker_00", 0.0, 0.5),
        segment("speaker_01", 0.5, 1.0),
    ];
    let mut combined = alice_audio.clone();
    combined.extend(bob_audio.clone());
    seed_job(&conn, &sv, &job_id, &segments, &combined).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: Some(SpeakerSource::InCluster {
            ids: Some(vec![alice_id.to_string(), bob_id.to_string()]),
            enrollment_confidence_floor: None,
            enrollment_sample_cap: None,
        }),
        num_speakers: Some(SpeakerCountRange {
            min: Some(2),
            max: Some(2),
        }),
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    speaker_label_worker::handler::handle(conn.clone(), msg, &deps(Some(pool.clone()), &sv))
        .await
        .expect("in-cluster handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].speaker.label.as_deref(), Some("Alice"));
    assert_eq!(stored[1].speaker.label.as_deref(), Some("Bob"));
    assert!(stored[0].speaker.confidence.expect("confidence") > 0.9);
    assert!(stored[1].speaker.confidence.expect("confidence") > 0.9);

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
    cleanup_enrollments(&pool).await;
}

// ---------------------------------------------------------------------------
// Scenario 10 — candidate names stored and retrieved in order
// ---------------------------------------------------------------------------

#[tokio::test]
async fn in_cluster_candidate_names_stored_and_retrieved() {
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let candidate_names = vec!["Dr. Alice Smith".to_string(), "Alice Smith".to_string()];
    let alice_id = enroll(
        &pool,
        "alice-names-e2e",
        "Alice",
        &candidate_names,
        &alice_audio,
    )
    .await;

    let candidates = in_cluster::get_speaker_candidates(&pool, &[alice_id])
        .await
        .expect("get speaker candidates");
    assert_eq!(candidates.len(), 1, "one candidate returned");
    assert_eq!(candidates[0].candidate_names, candidate_names);
    assert_eq!(candidates[0].display_name, "Alice");
    assert!(
        !candidates[0].samples.is_empty(),
        "embedding samples present"
    );

    cleanup_enrollments(&pool).await;
}

// ---------------------------------------------------------------------------
// Scenario 3 — self-update enqueues enrollment and grows samples
// ---------------------------------------------------------------------------

#[tokio::test]
async fn in_cluster_self_update_grows_samples() {
    let conn = redis_conn().await;
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let alice_id = enroll(&pool, "alice-update-e2e", "Alice", &[], &alice_audio).await;

    let segments = vec![segment("speaker_00", 0.0, 0.5)];
    seed_job(&conn, &sv, &job_id, &segments, &alice_audio).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: Some(SpeakerSource::InCluster {
            ids: Some(vec![alice_id.to_string()]),
            enrollment_confidence_floor: Some(0.9),
            enrollment_sample_cap: None,
        }),
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    speaker_label_worker::handler::handle(conn.clone(), msg, &deps(Some(pool.clone()), &sv))
        .await
        .expect("in-cluster handler succeeds");

    // Finalize: assembles the result and fires enrollment updates.
    let finalize_msg = FinalizeMessage {
        job_id,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &finalize_msg, None)
        .await
        .expect("finalize succeeds");

    // The enrollment message is enqueued fire-and-forget; poll for it.
    let enrollment_msg = read_enrollment_message(&conn).await;

    // Consume it: extract embedding, insert sample, enforce cap.
    in_cluster::apply_enrollment_update(
        &pool,
        &MockEmbeddingExtractor,
        0.9,
        20,
        enrollment_msg.speaker_id,
        &enrollment_msg.segment_audio_path,
        enrollment_msg.confidence,
    )
    .await
    .expect("apply enrollment update");

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM speaker_samples WHERE speaker_id = $1")
            .bind(alice_id)
            .fetch_one(&pool)
            .await
            .expect("count samples");
    assert_eq!(count, 2, "enrollment sample count grew from 1 to 2");

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
    cleanup_enrollments(&pool).await;
}

async fn read_enrollment_message(
    conn: &ConnectionManager,
) -> sap_queue::messages::EnrollmentUpdateMessage {
    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_ENROLLMENT_UPDATE,
        "speakers-test-enrollment",
        "c1",
    )
    .await
    .expect("enrollment consumer");
    for _ in 0..50 {
        let Ok(Some(reply)) = consumer.next_message(200).await else {
            continue;
        };
        let entry = &reply.keys[0].ids[0];
        let Some(data) = entry.get::<String>("data") else {
            continue;
        };
        let Ok(msg) = serde_json::from_str::<sap_queue::messages::EnrollmentUpdateMessage>(&data)
        else {
            continue;
        };
        consumer.ack_message(&entry.id).await.ok();
        return msg;
    }
    panic!("no enrollment-update message enqueued");
}

// ---------------------------------------------------------------------------
// Scenario 4 — external API labels from mocked snippets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn external_api_labels_from_mocked_snippets() {
    let conn = redis_conn().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/api/user-audio-snippets/u-alice"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .insert_header("Content-Type", "audio/wav")
                .insert_header("Cache-Control", "max-age=60")
                .set_body_bytes(samples_to_wav(&alice_audio)),
        )
        .mount(&server)
        .await;

    let segments = vec![segment("speaker_00", 0.0, 0.5)];
    seed_job(&conn, &sv, &job_id, &segments, &alice_audio).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: Some(SpeakerSource::ExternalApi {
            user_ids: Some(vec!["u-alice".to_string()]),
            api_base_url: Some(server.uri()),
        }),
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    speaker_label_worker::handler::handle(conn.clone(), msg, &deps(None, &sv))
        .await
        .expect("external-api handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored[0].speaker.label.as_deref(), Some("u-alice"));
    assert!(stored[0].speaker.confidence.expect("confidence") > 0.9);

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
}

// ---------------------------------------------------------------------------
// Scenario 5 — external Postgres (valid) labels from bytea snippets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn external_postgres_valid_labels() {
    let conn = redis_conn().await;
    let pool = pg_pool().await;
    sqlx::query("DROP TABLE IF EXISTS speaker_e2e_snippets")
        .execute(&pool)
        .await
        .expect("drop table");
    sqlx::query("CREATE TABLE speaker_e2e_snippets (user_id TEXT, audio_snippet BYTEA)")
        .execute(&pool)
        .await
        .expect("create table");

    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    sqlx::query("INSERT INTO speaker_e2e_snippets (user_id, audio_snippet) VALUES ($1, $2)")
        .bind("u-alice")
        .bind(samples_to_wav(&alice_audio))
        .execute(&pool)
        .await
        .expect("insert snippet");

    let segments = vec![segment("speaker_00", 0.0, 0.5)];
    seed_job(&conn, &sv, &job_id, &segments, &alice_audio).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: Some(SpeakerSource::ExternalPostgres {
            user_ids: Some(vec!["u-alice".to_string()]),
            postgres_url: Some(POSTGRES_URL.to_string()),
            table_name: Some("speaker_e2e_snippets".to_string()),
            user_id_column: Some("user_id".to_string()),
            audio_snippet_column: Some("audio_snippet".to_string()),
        }),
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    speaker_label_worker::handler::handle(conn.clone(), msg, &deps(None, &sv))
        .await
        .expect("external-postgres handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored[0].speaker.label.as_deref(), Some("u-alice"));

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
    sqlx::query("DROP TABLE IF EXISTS speaker_e2e_snippets")
        .execute(&pool)
        .await
        .expect("drop table");
}

// ---------------------------------------------------------------------------
// Scenario 6 — external Postgres (invalid identifier) rejected
// ---------------------------------------------------------------------------

#[tokio::test]
async fn external_postgres_invalid_identifier_rejected() {
    let conn = redis_conn().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let segments = vec![segment("speaker_00", 0.0, 0.5)];
    seed_job(&conn, &sv, &job_id, &segments, &audio).await;

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: Some(SpeakerSource::ExternalPostgres {
            user_ids: Some(vec!["u1".to_string()]),
            postgres_url: Some(POSTGRES_URL.to_string()),
            table_name: Some("table; DROP TABLE users--".to_string()),
            user_id_column: Some("user_id".to_string()),
            audio_snippet_column: Some("audio_snippet".to_string()),
        }),
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    let err = speaker_label_worker::handler::handle(conn.clone(), msg, &deps(None, &sv))
        .await
        .expect_err("invalid identifier must be rejected");
    assert!(
        err.to_string().contains("table; DROP TABLE users--"),
        "error names the invalid identifier: {err}"
    );

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
}

// ---------------------------------------------------------------------------
// Scenario 8 — below-floor matches trigger no enrollment update
// ---------------------------------------------------------------------------

#[tokio::test]
async fn below_floor_no_enrollment_update() {
    let conn = redis_conn().await;
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let alice_id = enroll(&pool, "alice-floor-e2e", "Alice", &[], &alice_audio).await;

    // Seed a speaker_matches record with a below-floor confidence directly, so
    // finalize's floor filter is exercised without depending on match scores.
    let record = sap_queue::messages::SpeakerMatchRecord {
        cluster_id: "speaker_00".to_string(),
        label: Some("Alice".to_string()),
        confidence: Some(0.90),
        speaker_id: Some(alice_id),
        segment_audio_path: Some(format!("{sv}/{job_id}/segments/label_0.wav")),
    };
    let matches_json = serde_json::to_string(&vec![record]).expect("serialize matches");
    let mut write = conn.clone();
    let _: i64 = cmd("HSET")
        .arg(format!("job:{job_id}"))
        .arg("speaker_matches")
        .arg(&matches_json)
        .query_async(&mut write)
        .await
        .expect("seed speaker_matches");

    finalize_worker::handler::handle(
        conn.clone(),
        REDIS_URL,
        &FinalizeMessage {
            job_id,
            webhook_url: None,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        },
        None,
    )
    .await
    .expect("finalize succeeds");

    // Give the fire-and-forget task a moment, then assert nothing was enqueued.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_ENROLLMENT_UPDATE,
        "speakers-test-floor",
        "c1",
    )
    .await
    .expect("consumer");
    assert!(
        consumer.next_message(300).await.expect("read").is_none(),
        "below-floor match must not enqueue enrollment update"
    );

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
    cleanup_enrollments(&pool).await;
}

// ---------------------------------------------------------------------------
// Scenario 9 — sample cap evicts the oldest sample
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sample_cap_evicts_oldest() {
    let conn = redis_conn().await;
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let alice_id = enroll(&pool, "alice-cap-e2e", "Alice", &[], &alice_audio).await;

    // Pre-fill to the cap with distinct audio paths, tracking the oldest.
    let extractor = MockEmbeddingExtractor;
    let (samples, rate) =
        speaker_label_worker::embedding::decode_wav_bytes(&samples_to_wav(&alice_audio))
            .expect("decode");
    let embedding = extractor.extract(&samples, rate).await.expect("embed");
    for i in 0..20 {
        in_cluster::insert_sample(&pool, alice_id, &embedding, &format!("path_{i}"), 0.98)
            .await
            .expect("insert sample");
    }

    // Write a fresh segment audio file for the 21st enrollment update.
    let seg_path = format!("{sv}/{job_id}/segments/label_0.wav");
    std::fs::create_dir_all(format!("{sv}/{job_id}/segments")).expect("mkdir");
    sap_audio::io::write_wav(&seg_path, &alice_audio, SAMPLE_RATE).expect("write segment");

    in_cluster::apply_enrollment_update(&pool, &extractor, 0.95, 20, alice_id, &seg_path, 0.99)
        .await
        .expect("apply enrollment update");

    let paths: Vec<(String,)> = sqlx::query_as(
        "SELECT audio_path FROM speaker_samples WHERE speaker_id = $1 ORDER BY created_at ASC",
    )
    .bind(alice_id)
    .fetch_all(&pool)
    .await
    .expect("fetch paths");
    assert_eq!(paths.len(), 20, "count stays at cap");
    let paths: Vec<String> = paths.into_iter().map(|(p,)| p).collect();
    assert!(
        !paths.contains(&"path_0".to_string()),
        "oldest sample evicted"
    );
    assert!(paths.contains(&seg_path), "new sample present");

    cleanup_job(&conn, &job_id).await;
    cleanup_streams(&conn).await;
    cleanup_enrollments(&pool).await;
}
