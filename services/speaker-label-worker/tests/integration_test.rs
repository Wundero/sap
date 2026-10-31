//! Integration tests for the speaker-label worker passthrough handler.
//!
//! Uses a real Redis (docker compose) to exercise the handler against the
//! job hash and the `q:finalize` stream.

use std::sync::Arc;

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{ChannelSpeakers, JobId, Segment, SpeakerCluster, SpeakerSource};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::{FinalizeMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_FINALIZE;
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;
use speaker_label_worker::embedding::MockEmbeddingExtractor;
use speaker_label_worker::handler::{self, SpeakerLabelConfig, SpeakerLabelDeps};
use speaker_label_worker::in_cluster;

fn deps() -> SpeakerLabelDeps {
    SpeakerLabelDeps {
        embedding: Arc::new(MockEmbeddingExtractor),
        pool: None,
        config: SpeakerLabelConfig::default(),
    }
}

const WEBHOOK: &str = "https://hooks.example.com/callback";

async fn test_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379").expect("open redis client");
    client
        .get_connection_manager()
        .await
        .expect("get connection manager")
}

fn segment_with_label(cluster_id: &str, label: &str, confidence: f64) -> Segment {
    Segment {
        start: 0.0,
        end: 1.2,
        speaker: SpeakerCluster {
            cluster_id: cluster_id.to_string(),
            label: Some(label.to_string()),
            confidence: Some(confidence),
        },
        language: "en".into(),
        text: "hello world".into(),
        confidence: 0.9,
        escalated: false,
        escalation_failed: false,
        snr: None,
        agreement_score: None,
        flagged_for_review: false,
        hypotheses: None,
        contested_spans: None,
        channel: None,
        keyterms: None,
    }
}

async fn seed_job(conn: &mut ConnectionManager, job_key: &str, with_webhook: bool) {
    let segments = vec![
        segment_with_label("spk_0", "Alice", 0.95),
        segment_with_label("spk_1", "Bob", 0.91),
    ];
    let json = serde_json::to_string(&segments).expect("serialize segments");
    let mut request = cmd("HSET");
    request.arg(job_key).arg("segments").arg(&json);
    if with_webhook {
        request.arg("webhook_url").arg(WEBHOOK);
    }
    let _: i64 = request.query_async(conn).await.expect("seed job hash");
}

async fn read_finalize(conn: &mut ConnectionManager) -> FinalizeMessage {
    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_FINALIZE,
        "test-speaker-label-finalize",
        "c1",
    )
    .await
    .expect("create finalize consumer");
    let reply = consumer
        .next_message(2000)
        .await
        .expect("read finalize stream")
        .expect("finalize message enqueued");
    let entry = &reply.keys[0].ids[0];
    let data: String = entry.get("data").expect("data field");
    let finalize: FinalizeMessage =
        serde_json::from_str(&data).expect("deserialize finalize message");
    consumer
        .ack_message(&entry.id)
        .await
        .expect("ack finalize message");
    finalize
}

async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
    for key in keys {
        let _: () = cmd("DEL")
            .arg(key)
            .query_async(conn)
            .await
            .expect("del key");
    }
}

#[tokio::test]
async fn clears_labels_preserves_clusters_and_forwards_webhook() {
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");
    seed_job(&mut conn, &job_key, true).await;

    // Enqueue through the real producer, then drive the handler directly.
    let mut producer = StreamProducer::new(conn.clone());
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
    producer
        .enqueue("q:speaker-label", &msg)
        .await
        .expect("enqueue speaker-label message");
    handler::handle(conn.clone(), msg, &deps())
        .await
        .expect("handler succeeds");

    // Labels cleared, confidence cleared, cluster_ids preserved, stored back.
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read stored segments");
    assert_eq!(stored.len(), 2, "both segments stored");
    assert!(stored[0].speaker.label.is_none(), "label cleared");
    assert!(stored[0].speaker.confidence.is_none(), "confidence cleared");
    assert!(stored[1].speaker.label.is_none(), "label cleared");
    assert!(stored[1].speaker.confidence.is_none(), "confidence cleared");
    assert_eq!(stored[0].speaker.cluster_id, "spk_0", "cluster preserved");
    assert_eq!(stored[1].speaker.cluster_id, "spk_1", "cluster preserved");

    // q:finalize enqueued with webhook_url propagated from the job hash.
    let finalize = read_finalize(&mut conn).await;
    assert_eq!(finalize.job_id, job_id);
    assert_eq!(
        finalize.webhook_url.as_deref(),
        Some(WEBHOOK),
        "webhook_url propagated"
    );

    cleanup(&mut conn, &[&job_key, "q:speaker-label", Q_FINALIZE]).await;
}

#[tokio::test]
async fn no_webhook_url_means_none_in_finalize_message() {
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");
    seed_job(&mut conn, &job_key, false).await;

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
    handler::handle(conn.clone(), msg, &deps())
        .await
        .expect("handler succeeds");

    let finalize = read_finalize(&mut conn).await;
    assert_eq!(finalize.job_id, job_id);
    assert!(finalize.webhook_url.is_none(), "webhook_url stays None");

    cleanup(&mut conn, &[&job_key, Q_FINALIZE]).await;
}

const POSTGRES_URL: &str = "postgres://sap:sap_dev@localhost:5432/sap";
const SAMPLE_RATE: u32 = 16_000;

async fn pg_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(POSTGRES_URL)
        .await
        .expect("postgres pool")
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

async fn enroll(
    pool: &sqlx::PgPool,
    user_id: &str,
    display_name: &str,
    audio: &[f32],
) -> uuid::Uuid {
    in_cluster::enroll_speaker(
        pool,
        &MockEmbeddingExtractor,
        user_id,
        display_name,
        &[],
        &samples_to_wav(audio),
        "",
    )
    .await
    .expect("enroll speaker")
}

fn channel_segment(cluster_id: &str, start: f64, end: f64, channel: i32) -> Segment {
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
        channel: Some(channel),
        keyterms: None,
    }
}

#[tokio::test]
async fn per_channel_speakers_resolve_and_override_labels() {
    let mut conn = test_conn().await;
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");

    // Enroll two speakers with distinct audio signatures.
    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let bob_audio = sap_audio::io::generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
    let alice_id = enroll(&pool, "alice-mc", "Alice", &alice_audio).await;
    let bob_id = enroll(&pool, "bob-mc", "Bob", &bob_audio).await;

    // original.wav: alice in [0, 0.5), bob in [0.5, 1.0).
    let mut combined = alice_audio.clone();
    combined.extend(bob_audio.clone());
    let dir = format!("{sv}/{job_id}");
    std::fs::create_dir_all(&dir).expect("create job dir");
    sap_audio::io::write_wav(format!("{dir}/original.wav"), &combined, SAMPLE_RATE)
        .expect("write original.wav");

    // Channel-tagged segments keyed by namespaced cluster ids.
    let segments = vec![
        channel_segment("ch0_spk_00", 0.0, 0.5, 0),
        channel_segment("ch1_spk_00", 0.5, 1.0, 1),
    ];
    let json = serde_json::to_string(&segments).expect("serialize segments");
    let _: i64 = cmd("HSET")
        .arg(&job_key)
        .arg("segments")
        .arg(&json)
        .query_async(&mut conn)
        .await
        .expect("seed segments");

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: None,
        num_speakers: None,
        channel_speakers: Some(vec![
            ChannelSpeakers {
                speaker_source: Some(SpeakerSource::InCluster {
                    ids: Some(vec![alice_id.to_string()]),
                    enrollment_confidence_floor: None,
                    enrollment_sample_cap: None,
                }),
                num_speakers: None,
                speaker_labels: None,
            },
            ChannelSpeakers {
                speaker_source: Some(SpeakerSource::InCluster {
                    ids: Some(vec![bob_id.to_string()]),
                    enrollment_confidence_floor: None,
                    enrollment_sample_cap: None,
                }),
                num_speakers: None,
                speaker_labels: Some(std::collections::HashMap::from([(
                    "bob-mc".to_string(),
                    "Patient".to_string(),
                )])),
            },
        ]),
        speaker_labels: None,
        replace_labels_in_transcript: false,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    let deps = SpeakerLabelDeps {
        embedding: Arc::new(MockEmbeddingExtractor),
        pool: Some(pool.clone()),
        config: SpeakerLabelConfig {
            shared_volume: sv.clone(),
            ..SpeakerLabelConfig::default()
        },
    };

    handler::handle(conn.clone(), msg, &deps)
        .await
        .expect("handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 2);

    // Channel 0 resolved against alice's candidate set only → "Alice".
    assert_eq!(stored[0].channel, Some(0));
    assert_eq!(stored[0].speaker.label.as_deref(), Some("Alice"));

    // Channel 1 resolved against bob's candidate set, overridden to "Patient".
    assert_eq!(stored[1].channel, Some(1));
    assert_eq!(stored[1].speaker.label.as_deref(), Some("Patient"));

    cleanup(&mut conn, &[&job_key, Q_FINALIZE]).await;
    cleanup_enrollments(&pool).await;
}

fn text_segment(cluster_id: &str, start: f64, end: f64, text: &str) -> Segment {
    Segment {
        start,
        end,
        speaker: SpeakerCluster {
            cluster_id: cluster_id.to_string(),
            label: None,
            confidence: None,
        },
        language: "en".into(),
        text: text.into(),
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

async fn run_name_replacement(replace: bool) -> Vec<Segment> {
    let mut conn = test_conn().await;
    let pool = pg_pool().await;
    cleanup_enrollments(&pool).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let sv = tmp.path().to_str().expect("path").to_string();
    let job_id = JobId::new();
    let job_key = format!("job:{job_id}");

    let alice_audio = sap_audio::io::generate_speech_like(SAMPLE_RATE, 0.5);
    let alice_id = in_cluster::enroll_speaker(
        &pool,
        &MockEmbeddingExtractor,
        "alice",
        "Alice",
        &["Dr. Alice Smith".to_string(), "Alice".to_string()],
        &samples_to_wav(&alice_audio),
        "",
    )
    .await
    .expect("enroll speaker");

    let dir = format!("{sv}/{job_id}");
    std::fs::create_dir_all(&dir).expect("create job dir");
    sap_audio::io::write_wav(format!("{dir}/original.wav"), &alice_audio, SAMPLE_RATE)
        .expect("write original.wav");

    let segments = vec![text_segment("spk_0", 0.0, 0.5, "thanks Dr. Alice Smith")];
    let json = serde_json::to_string(&segments).expect("serialize segments");
    let _: i64 = cmd("HSET")
        .arg(&job_key)
        .arg("segments")
        .arg(&json)
        .query_async(&mut conn)
        .await
        .expect("seed segments");

    let msg = SpeakerLabelMessage {
        job_id,
        speaker_source: Some(SpeakerSource::InCluster {
            ids: Some(vec![alice_id.to_string()]),
            enrollment_confidence_floor: None,
            enrollment_sample_cap: None,
        }),
        num_speakers: None,
        channel_speakers: None,
        speaker_labels: Some(std::collections::HashMap::from([(
            "alice".to_string(),
            "Clinician".to_string(),
        )])),
        replace_labels_in_transcript: replace,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    let deps = SpeakerLabelDeps {
        embedding: Arc::new(MockEmbeddingExtractor),
        pool: Some(pool.clone()),
        config: SpeakerLabelConfig {
            shared_volume: sv.clone(),
            ..SpeakerLabelConfig::default()
        },
    };

    handler::handle(conn.clone(), msg, &deps)
        .await
        .expect("handler succeeds");

    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");

    cleanup(&mut conn, &[&job_key, Q_FINALIZE]).await;
    cleanup_enrollments(&pool).await;
    stored
}

#[tokio::test]
async fn replace_labels_in_transcript_true_rewrites_names() {
    let stored = run_name_replacement(true).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].speaker.label.as_deref(), Some("Clinician"));
    assert_eq!(stored[0].text, "thanks Clinician");
}

#[tokio::test]
async fn replace_labels_in_transcript_false_leaves_text_untouched() {
    let stored = run_name_replacement(false).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].speaker.label.as_deref(), Some("Clinician"));
    assert_eq!(stored[0].text, "thanks Dr. Alice Smith");
}
