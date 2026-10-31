//! Integration tests for the escalate-reconcile worker.
//!
//! Requires a local Redis at `redis://127.0.0.1:6379`. Run with
//! `--test-threads=1` because the tests share Redis stream keys.

use std::path::Path;

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{Hypothesis, JobId, Segment, SpeakerCluster, TranscriptionRequest};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_model::asr_secondary::HttpAsrSecondaryClient;
use sap_model::asr_tertiary::SherpaOnnxTertiaryClient;
use sap_queue::messages::{EscalateReconcileMessage, SpeakerLabelMessage};
use sap_queue::streams::Q_SPEAKER_LABEL;
use sap_redis::consumer::StreamConsumer;
use sap_redis::job_state::JobState;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SAMPLE_RATE: u32 = 16000;

/// Connect to the local test Redis instance.
async fn redis_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

/// Build a segment with the given timing, confidence, SNR, and text.
fn sample_segment(
    start: f64,
    end: f64,
    confidence: f64,
    snr: Option<f64>,
    text: &str,
    language: &str,
) -> Segment {
    Segment {
        start,
        end,
        speaker: SpeakerCluster {
            cluster_id: "spk_0".into(),
            label: None,
            confidence: None,
        },
        language: language.into(),
        text: text.into(),
        confidence,
        snr,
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

/// Build a transcription request with the given thresholds.
fn request_with(
    escalation_threshold: Option<f64>,
    snr_threshold: Option<f64>,
) -> TranscriptionRequest {
    TranscriptionRequest {
        audio_path: String::new(),
        num_speakers: None,
        keyterms: None,
        language: None,
        webhook_url: None,
        escalation_width: None,
        escalation_threshold,
        snr_threshold,
        qa_flag_threshold: None,
        speaker_source: None,
        prompt: None,
        find_replace: None,
        mode: None,
        filter_filler_words: false,
        speaker_labels: None,
        replace_labels_in_transcript: true,
        channel_speakers: None,
        external_id: None,
        metadata: None,
    }
}

/// Write one second of original audio and seed the job hash.
async fn seed_job(
    conn: &ConnectionManager,
    job_id: &JobId,
    segments: &[Segment],
    request: &TranscriptionRequest,
    shared_volume: &Path,
) {
    let dir = shared_volume.join(job_id.to_string());
    std::fs::create_dir_all(&dir).expect("create job dir");
    let samples = sap_audio::io::generate_speech_like(SAMPLE_RATE, 1.0);
    sap_audio::io::write_wav(dir.join("original.wav"), &samples, SAMPLE_RATE)
        .expect("write original.wav");

    let mut job_state = JobState::new(conn.clone());
    job_state
        .append_segments(&job_id.to_string(), segments)
        .await
        .expect("seed segments");
    job_state
        .set_request_json(&job_id.to_string(), request)
        .await
        .expect("seed request_json");
}

/// Mount a successful secondary ASR response on the mock server.
async fn mount_asr(mock: &MockServer, text: &str, confidence: f64, language: &str) {
    let body = serde_json::json!({
        "text": text,
        "tokens": [
            { "text": text, "confidence": confidence, "start": 0.0, "end": 1.0 }
        ],
        "language": language
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&body))
        .mount(mock)
        .await;
}

/// Mount a successful tertiary ASR response on the mock server.
async fn mount_tertiary(
    mock: &MockServer,
    text: &str,
    tokens_confidences: &[(&str, f64)],
    language: &str,
) {
    let tokens: Vec<serde_json::Value> = tokens_confidences
        .iter()
        .enumerate()
        .map(|(i, (token, confidence))| {
            serde_json::json!({
                "text": token,
                "confidence": confidence,
                "start": i as f64 * 0.5,
                "end": (i as f64 * 0.5) + 0.5,
            })
        })
        .collect();
    let body = serde_json::json!({
        "text": text,
        "tokens": tokens,
        "language": language,
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&body))
        .mount(mock)
        .await;
}

/// Read the next message from a stream using a fresh consumer group.
async fn read_one(conn: &mut ConnectionManager, stream: &str, group: &str) -> Option<String> {
    let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "reader")
        .await
        .expect("consumer");
    let reply = consumer.next_message(2000).await.expect("read")?;
    reply.keys[0].ids[0].get::<String>("data")
}

/// Delete the job hash and stream keys left behind by a test.
async fn cleanup(conn: &mut ConnectionManager, job_id: &JobId) {
    let keys = [
        format!("job:{job_id}"),
        Q_SPEAKER_LABEL.to_string(),
        "q:escalate-reconcile".to_string(),
    ];
    for key in &keys {
        let _: () = cmd("DEL").arg(key).query_async(conn).await.unwrap_or(());
    }
}

#[tokio::test]
async fn width_zero_passthrough_clears_escalate_fields() {
    let mock = MockServer::start().await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;

    let mut pre = sample_segment(0.0, 1.0, 0.5, None, "hello world", "en");
    pre.escalated = true;
    pre.agreement_score = Some(0.4);
    pre.flagged_for_review = true;
    pre.hypotheses = Some(vec![Hypothesis {
        model: "primary".into(),
        text: "hello world".into(),
        confidence: 0.5,
    }]);
    seed_job(
        &conn,
        &job_id,
        &[pre],
        &request_with(None, None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 0,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].escalated, "escalated cleared");
    assert!(!stored[0].escalation_failed, "escalation_failed cleared");
    assert_eq!(stored[0].agreement_score, None, "agreement_score cleared");
    assert!(!stored[0].flagged_for_review, "flagged_for_review cleared");
    assert_eq!(stored[0].hypotheses, None, "hypotheses cleared");

    let data = read_one(&mut conn, Q_SPEAKER_LABEL, "w0_spk")
        .await
        .expect("label msg");
    let label: SpeakerLabelMessage = serde_json::from_str(&data).expect("deserialize");
    assert_eq!(label.job_id, job_id);
    assert_eq!(label.speaker_source, None);

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_all_escalate_populates_hypotheses() {
    let mock = MockServer::start().await;
    mount_asr(&mock, "secondary text", 0.9, "en").await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![
        sample_segment(0.0, 0.5, 0.5, None, "first", "en"),
        sample_segment(0.5, 1.0, 0.5, None, "second", "en"),
    ];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 2);
    for seg in &stored {
        assert!(seg.escalated, "segment escalated");
        let hyps = seg.hypotheses.as_ref().expect("hypotheses set");
        assert_eq!(hyps.len(), 2, "two hypotheses recorded");
        assert_eq!(hyps[0].model, "asr-primary");
        assert_eq!(hyps[1].model, "asr-secondary");
    }

    let data = read_one(&mut conn, Q_SPEAKER_LABEL, "w1_usage")
        .await
        .expect("label msg");
    let label: SpeakerLabelMessage = serde_json::from_str(&data).expect("deserialize");
    assert_eq!(label.usage.escalations, 2, "two segments escalated");
    assert_eq!(
        label.usage.model_calls["whisper-large-v3"].calls, 2,
        "two secondary model calls recorded"
    );

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_none_escalate_clears_fields() {
    let mock = MockServer::start().await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "hello", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.01), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].escalated, "not escalated");
    assert_eq!(stored[0].hypotheses, None, "no hypotheses");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_partial_escalates_only_low_confidence() {
    let mock = MockServer::start().await;
    mount_asr(&mock, "secondary text", 0.9, "en").await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![
        sample_segment(0.0, 0.5, 0.4, None, "low", "en"),
        sample_segment(0.5, 1.0, 0.9, None, "high", "en"),
    ];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.8), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 2);
    assert!(stored[0].escalated, "low-confidence segment escalated");
    assert!(stored[0].hypotheses.is_some(), "hypotheses populated");
    assert!(
        !stored[1].escalated,
        "high-confidence segment not escalated"
    );
    assert_eq!(
        stored[1].hypotheses, None,
        "no hypotheses for confident segment"
    );

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_snr_below_threshold_escalates() {
    let mock = MockServer::start().await;
    mount_asr(&mock, "secondary text", 0.9, "en").await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.9, Some(3.0), "hello", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.8), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "low-SNR segment escalated");
    assert!(stored[0].hypotheses.is_some(), "hypotheses populated");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_secondary_503_marks_failed() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&mock)
        .await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.8), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "escalated");
    assert!(stored[0].escalation_failed, "escalation_failed set");
    assert_eq!(stored[0].text, "primary text", "primary text kept");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 1, "single primary hypothesis");
    assert_eq!(hyps[0].model, "asr-primary");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_sends_language_header() {
    let mock = MockServer::start().await;
    let body = serde_json::json!({
        "text": "secondary fr",
        "tokens": [
            { "text": "secondary fr", "confidence": 0.9, "start": 0.0, "end": 1.0 }
        ],
        "language": "fr"
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .and(header("X-Language", "fr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&body))
        .mount(&mock)
        .await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "bonjour", "fr")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.8), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    // The header-matcher mock only responds when X-Language: fr was sent.
    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert!(stored[0].escalated, "escalated");
    assert_eq!(
        stored[0].text, "secondary fr",
        "header matched, secondary text won"
    );

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn width_one_secondary_wins_confidence_select() {
    let mock = MockServer::start().await;
    mount_asr(&mock, "secondary text", 0.9, "en").await;
    let client = HttpAsrSecondaryClient::new(mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.8), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 1,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(
        &conn,
        msg,
        &client,
        &SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into()),
        &shared_volume,
    )
    .await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored[0].text, "secondary text", "secondary text won");
    assert!(
        (stored[0].confidence - 0.9).abs() < 1e-6,
        "secondary confidence won"
    );

    cleanup(&mut conn, &job_id).await;
}

/// Invoke the handler and panic on error with a descriptive message.
async fn process_call(
    conn: &ConnectionManager,
    msg: EscalateReconcileMessage,
    client: &HttpAsrSecondaryClient,
    tertiary: &SherpaOnnxTertiaryClient,
    shared_volume: &str,
) {
    escalate_reconcile_worker::handler::process(conn, msg, client, tertiary, shared_volume)
        .await
        .expect("handler succeeded");
}

#[tokio::test]
async fn test_width2_both_succeed() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    mount_asr(&sec_mock, "hello world", 0.9, "en").await;
    mount_tertiary(
        &tert_mock,
        "hello world",
        &[("hello", 0.95), ("world", 0.9)],
        "en",
    )
    .await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "segment escalated");
    assert_eq!(stored[0].text, "hello world");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 3, "three hypotheses recorded");
    assert!(stored[0].agreement_score.is_some(), "agreement_score set");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_tertiary_fails_gracefully() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    mount_asr(&sec_mock, "secondary text", 0.9, "en").await;
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&tert_mock)
        .await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "segment escalated");
    assert!(!stored[0].escalation_failed, "not escalation_failed");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 2, "two hypotheses recorded");
    assert_eq!(hyps[0].model, "asr-primary");
    assert_eq!(hyps[1].model, "asr-secondary");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_secondary_fails_gracefully() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&sec_mock)
        .await;
    mount_tertiary(&tert_mock, "tertiary text", &[("tertiary", 0.9)], "en").await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "segment escalated");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 2, "two hypotheses recorded");
    assert_eq!(hyps[0].model, "asr-primary");
    assert_eq!(hyps[1].model, "asr-tertiary");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_both_fail() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&sec_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&tert_mock)
        .await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "segment escalated");
    assert!(stored[0].escalation_failed, "escalation_failed set");
    assert_eq!(stored[0].text, "primary text", "primary text preserved");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 1, "single primary hypothesis");
    assert_eq!(hyps[0].model, "asr-primary");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_parallel_calls() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    let sec_body = serde_json::json!({
        "text": "hello world",
        "tokens": [
            { "text": "hello world", "confidence": 0.9, "start": 0.0, "end": 1.0 }
        ],
        "language": "en"
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&sec_body))
        .expect(1)
        .mount(&sec_mock)
        .await;
    let tert_body = serde_json::json!({
        "text": "hello world",
        "tokens": [
            { "text": "hello", "confidence": 0.95, "start": 0.0, "end": 0.5 },
            { "text": "world", "confidence": 0.9, "start": 0.5, "end": 1.0 }
        ],
        "language": "en"
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&tert_body))
        .expect(1)
        .mount(&tert_mock)
        .await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "segment escalated");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 3, "three hypotheses recorded");

    drop(sec_mock);
    drop(tert_mock);

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_language_hint_passed() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    let sec_body = serde_json::json!({
        "text": "bonjour monde",
        "tokens": [
            { "text": "bonjour monde", "confidence": 0.9, "start": 0.0, "end": 1.0 }
        ],
        "language": "fr"
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .and(header("X-Language", "fr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&sec_body))
        .mount(&sec_mock)
        .await;
    let tert_body = serde_json::json!({
        "text": "bonjour monde",
        "tokens": [
            { "text": "bonjour", "confidence": 0.95, "start": 0.0, "end": 0.5 },
            { "text": "monde", "confidence": 0.9, "start": 0.5, "end": 1.0 }
        ],
        "language": "fr"
    });
    Mock::given(method("POST"))
        .and(path("/asr"))
        .and(header("X-Language", "fr"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&tert_body))
        .mount(&tert_mock)
        .await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.5, None, "bonjour", "fr")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.99), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(stored[0].escalated, "segment escalated");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 3, "three hypotheses recorded");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_non_escalated_passthrough() {
    let client = HttpAsrSecondaryClient::new("http://127.0.0.1:9".into());
    let tertiary = SherpaOnnxTertiaryClient::new("http://127.0.0.1:9".into());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![sample_segment(0.0, 1.0, 0.9, None, "primary text", "en")];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.01), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].escalated, "not escalated");
    assert!(!stored[0].escalation_failed, "escalation_failed cleared");
    assert_eq!(stored[0].agreement_score, None, "agreement_score cleared");
    assert!(!stored[0].flagged_for_review, "flagged_for_review cleared");
    assert_eq!(stored[0].hypotheses, None, "hypotheses cleared");

    cleanup(&mut conn, &job_id).await;
}

#[tokio::test]
async fn test_width2_mixed_segments() {
    let sec_mock = MockServer::start().await;
    let tert_mock = MockServer::start().await;
    mount_asr(&sec_mock, "hello world", 0.9, "en").await;
    mount_tertiary(
        &tert_mock,
        "hello world",
        &[("hello", 0.95), ("world", 0.9)],
        "en",
    )
    .await;
    let client = HttpAsrSecondaryClient::new(sec_mock.uri());
    let tertiary = SherpaOnnxTertiaryClient::new(tert_mock.uri());
    let temp = tempfile::tempdir().expect("temp dir");
    let shared_volume = temp.path().to_str().expect("path").to_string();

    let job_id = JobId::new();
    let mut conn = redis_conn().await;
    let segments = vec![
        sample_segment(0.0, 0.5, 0.4, None, "low", "en"),
        sample_segment(0.5, 1.0, 0.9, None, "high", "en"),
    ];
    seed_job(
        &conn,
        &job_id,
        &segments,
        &request_with(Some(0.8), None),
        temp.path(),
    )
    .await;

    let msg = EscalateReconcileMessage {
        job_id,
        escalation_width: 2,
        escalation_threshold: None,
        qa_flag_threshold: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    process_call(&conn, msg, &client, &tertiary, &shared_volume).await;

    let mut job_state = JobState::new(conn.clone());
    let stored = job_state
        .get_segments(&job_id.to_string())
        .await
        .expect("read segments");
    assert_eq!(stored.len(), 2);
    assert!(stored[0].escalated, "low-confidence segment escalated");
    let hyps = stored[0].hypotheses.as_ref().expect("hypotheses set");
    assert_eq!(hyps.len(), 3, "three hypotheses for escalated segment");
    assert!(
        !stored[1].escalated,
        "high-confidence segment not escalated"
    );
    assert_eq!(
        stored[1].hypotheses, None,
        "no hypotheses for confident segment"
    );

    cleanup(&mut conn, &job_id).await;
}
