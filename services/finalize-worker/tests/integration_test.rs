//! Integration tests for finalize-worker.
//!
//! Uses real Redis + wiremock to verify:
//! - TranscriptResult assembly (dominant language, duration)
//! - Result storage + status update in job hash
//! - Pub/sub completion delivery
//! - Webhook POST delivery (best-effort, fire-and-forget)
//! - No webhook when URL is absent
//! - Webhook failure does not block completion

use chrono::Utc;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::{JobId, Segment, SpeakerCluster};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::FinalizeMessage;
use sap_redis::job_state::JobState;
use sap_redis::pubsub::CompletionBridge;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REDIS_URL: &str = "redis://127.0.0.1:6379/";

async fn test_conn() -> ConnectionManager {
    let client = redis::Client::open(REDIS_URL).expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

fn test_segment(start: f64, end: f64, lang: &str, text: &str) -> Segment {
    Segment {
        start,
        end,
        speaker: SpeakerCluster {
            cluster_id: format!("spk_{start}"),
            label: None,
            confidence: None,
        },
        language: lang.to_string(),
        text: text.to_string(),
        confidence: 0.95,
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

async fn seed_segments(conn: &mut ConnectionManager, job_key: &str, segments: &[Segment]) {
    let json = serde_json::to_string(segments).expect("serialize segments");
    let _: i64 = cmd("HSET")
        .arg(job_key)
        .arg("segments")
        .arg(&json)
        .query_async(conn)
        .await
        .expect("seed segments");
}

async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
    for key in keys {
        let _: Option<i64> = cmd("DEL").arg(key).query_async(conn).await.ok();
    }
}

#[tokio::test]
async fn finalize_with_webhook_and_pubsub() {
    // Given: segments in job hash, webhook mock, FinalizeMessage with webhook_url
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![
        test_segment(0.0, 2.5, "en", "hello"),
        test_segment(2.5, 5.0, "en", "world"),
        test_segment(5.0, 7.5, "fr", "bonjour"),
    ];
    seed_segments(&mut conn, &job_key, &segments).await;

    let mock_server = MockServer::start().await;
    let webhook_url = format!("{}/webhook", mock_server.uri());
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&mock_server)
        .await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: Some(webhook_url),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Subscribe to pub/sub BEFORE handler publishes
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When: finalize handler runs
    let before = Utc::now();
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("handler succeeds");
    let after = Utc::now();

    // Then: wait for webhook delivery (fire-and-forget via spawn)
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Verify pub/sub delivery
    let pub_result = tokio::time::timeout(Duration::from_secs(5), sub_handle)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait_for_completion ok")
        .expect("pub/sub result received");

    assert_eq!(pub_result.job_id, job_id);
    assert_eq!(pub_result.segments.len(), 3);
    assert_eq!(pub_result.dominant_language.as_deref(), Some("en"));
    assert!(
        (pub_result.duration_seconds - 7.5).abs() < 0.001,
        "max end = 7.5"
    );
    assert!(
        pub_result.completed_at >= before && pub_result.completed_at <= after,
        "completed_at between before and after"
    );

    // Verify result stored in job hash
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");
    assert_eq!(stored.job_id, job_id);
    assert_eq!(stored.segments.len(), 3);
    assert_eq!(stored.dominant_language.as_deref(), Some("en"));

    // Verify status set to "completed"
    let status = state
        .get_status(&job_id_str)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status, "completed");

    // Verify webhook received (wiremock expect(1) verifies at drop)
    // Force mock verification by dropping mock_server
    drop(mock_server);

    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn no_webhook_skips_delivery_and_still_completes() {
    // Given: segments + FinalizeMessage WITHOUT webhook_url
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![test_segment(0.0, 3.0, "en", "test")];
    seed_segments(&mut conn, &job_key, &segments).await;

    let mock_server = MockServer::start().await;
    // Mount a mock that expects ZERO requests to /webhook
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock_server)
        .await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Subscribe to pub/sub BEFORE handler
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("handler succeeds");

    // Wait for pub/sub
    let pub_result = tokio::time::timeout(Duration::from_secs(5), sub_handle)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait ok")
        .expect("result received");

    assert_eq!(pub_result.job_id, job_id);
    assert_eq!(pub_result.segments.len(), 1);

    // Verify status
    let mut state = JobState::new(conn.clone());
    let status = state
        .get_status(&job_id_str)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status, "completed");

    // Webhook not called (expect(0) verified)
    drop(mock_server);
    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn webhook_failure_does_not_block_completion() {
    // Given: segments + webhook URL pointing to a server that returns 500
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![test_segment(0.0, 1.0, "en", "fail test")];
    seed_segments(&mut conn, &job_key, &segments).await;

    let mock_server = MockServer::start().await;
    let webhook_url = format!("{}/webhook", mock_server.uri());
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(500))
        .expect(2)
        .mount(&mock_server)
        .await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: Some(webhook_url),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Subscribe to pub/sub
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When: handler runs with failing webhook
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("handler succeeds despite webhook failure");

    // Wait for webhook delivery attempt
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Then: job still completed
    let pub_result = tokio::time::timeout(Duration::from_secs(5), sub_handle)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait ok")
        .expect("result received");

    assert_eq!(pub_result.job_id, job_id);

    let mut state = JobState::new(conn.clone());
    let status = state
        .get_status(&job_id_str)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status, "completed");

    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");
    assert_eq!(stored.job_id, job_id);

    drop(mock_server);
    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn result_assembly_includes_dominant_language_and_duration() {
    // Given: mixed-language segments
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![
        test_segment(0.0, 2.0, "es", "hola"),
        test_segment(2.0, 5.0, "es", "mundo"),
        test_segment(5.0, 8.0, "en", "world"),
        test_segment(8.0, 10.0, "es", "adios"),
        test_segment(10.0, 14.0, "fr", "monde"),
    ];
    seed_segments(&mut conn, &job_key, &segments).await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // When
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("handler succeeds");

    // Then: dominant language is "es" (3 segments), duration is 14.0
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");

    assert_eq!(stored.dominant_language.as_deref(), Some("es"));
    assert!((stored.duration_seconds - 14.0).abs() < 0.001);

    let status = state
        .get_status(&job_id_str)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status, "completed");

    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn empty_segments_produces_zero_duration_and_no_dominant_language() {
    // Given: job with NO segments (edge case)
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    seed_segments(&mut conn, &job_key, &[]).await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // When
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("handler succeeds");

    // Then
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");

    assert!(stored.segments.is_empty());
    assert!(stored.dominant_language.is_none());
    assert!((stored.duration_seconds - 0.0).abs() < 0.001);

    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn postprocess_pipeline_mode_find_replace_keyterms_filler() {
    // Given: segments and a request combining mode + keyterms + find_replace
    // + filler filtering, seeded into the job hash
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![test_segment(0.0, 2.0, "en", "um acme under § 5")];
    seed_segments(&mut conn, &job_key, &segments).await;

    let request_json = r#"{
        "audio_path":"x",
        "mode":"legal",
        "prompt":"custom prompt",
        "keyterms":["acme"],
        "find_replace":[{"key":"§","value":"Section","replace":true}],
        "filter_filler_words":true
    }"#;
    let _: i64 = cmd("HSET")
        .arg(&job_key)
        .arg("request_json")
        .arg(request_json)
        .query_async(&mut conn)
        .await
        .expect("seed request_json");

    let msg = FinalizeMessage {
        job_id,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // When: the finalize handler runs
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("handler succeeds");

    // Then: find/replace ("§" -> "Section") ran before filler removal ("um ")
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");
    let segment = &stored.segments[0];
    assert_eq!(segment.text, "acme under Section 5");

    // And every keyterms[] offset points into the FINAL text (substring match)
    let keyterms = segment.keyterms.as_ref().expect("keyterms present");
    for m in keyterms {
        let start = m.start_index as usize;
        let end = m.end_index as usize;
        let slice: String = segment.text.chars().skip(start).take(end - start).collect();
        assert!(!slice.is_empty(), "match {start}..{end} must be non-empty");
    }
    // The "acme" keyterm points at the final "acme" [0,4)
    assert!(
        keyterms
            .iter()
            .any(|m| m.key == "acme" && m.start_index == 0 && m.end_index == 4)
    );

    cleanup(&mut conn, &[&job_key]).await;
}
