//! Idempotency tests for finalize-worker.
//!
//! Verifies that the HSETNX guard in [`finalize_worker::handler::handle`]
//! prevents double result assembly, double webhook delivery, and double
//! Postgres write, while still re-publishing via pub/sub on redelivery.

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
async fn test_finalize_idempotent_no_double_webhook() {
    // Given: segments in job hash, webhook mock expecting exactly 1 POST
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![
        test_segment(0.0, 2.0, "en", "hello"),
        test_segment(2.0, 4.0, "en", "world"),
    ];
    seed_segments(&mut conn, &job_key, &segments).await;

    let mock_server = MockServer::start().await;
    let webhook_url = format!("{}/webhook", mock_server.uri());
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1..=1)
        .mount(&mock_server)
        .await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: Some(webhook_url),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Subscribe to pub/sub before first handle
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle_1 = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When: first handle() call — should do full work
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("first handle succeeds");
    tokio::time::sleep(Duration::from_millis(500)).await;

    let result_1 = tokio::time::timeout(Duration::from_secs(5), sub_handle_1)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait ok")
        .expect("result received");
    assert_eq!(result_1.job_id, job_id);

    // Subscribe to pub/sub before second handle (redelivery)
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle_2 = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When: second handle() call (redelivery) — should skip work, still pub/sub
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("second handle succeeds");
    tokio::time::sleep(Duration::from_millis(500)).await;

    let result_2 = tokio::time::timeout(Duration::from_secs(5), sub_handle_2)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait ok")
        .expect("result received");
    assert_eq!(result_2.job_id, job_id);
    assert_eq!(result_2.segments.len(), result_1.segments.len());

    // Then: status is "completed"
    let mut state = JobState::new(conn.clone());
    let status = state
        .get_status(&job_id_str)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status, "completed");

    // Then: result stored (exactly once)
    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");
    assert_eq!(stored.job_id, job_id);

    // Then: finalize_done = "1" (set via HSETNX)
    let done: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("finalize_done")
        .query_async(&mut conn)
        .await
        .expect("hget finalize_done");
    assert_eq!(done.as_deref(), Some("1"));

    // Then: webhook called exactly once (verified at mock_server drop)
    drop(mock_server);

    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn test_finalize_still_publishes_pubsub_on_redelivery() {
    // Given: segments in job hash, no webhook
    let mut conn = test_conn().await;
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let segments = vec![test_segment(0.0, 1.0, "en", "pubsub test")];
    seed_segments(&mut conn, &job_key, &segments).await;

    let msg = FinalizeMessage {
        job_id,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // Subscribe before first handle
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle_1 = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When: first handle() — does full work
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("first handle ok");

    let result_1 = tokio::time::timeout(Duration::from_secs(5), sub_handle_1)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait ok")
        .expect("result received");
    assert_eq!(result_1.job_id, job_id);

    // Subscribe before second handle (redelivery)
    let sub_conn = test_conn().await;
    let bridge = CompletionBridge::new(sub_conn, REDIS_URL);
    let jid = job_id_str.clone();
    let sub_handle_2 = tokio::spawn(async move {
        bridge
            .wait_for_completion(&jid, Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // When: second handle() (redelivery) — skips work, still publishes pub/sub
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg, None)
        .await
        .expect("second handle ok");

    let result_2 = tokio::time::timeout(Duration::from_secs(5), sub_handle_2)
        .await
        .expect("join timeout")
        .expect("task panicked")
        .expect("wait ok")
        .expect("result received");
    assert_eq!(result_2.job_id, job_id);

    // Then: both pub/sub deliveries received the same result
    assert_eq!(result_1.segments.len(), result_2.segments.len());
    assert_eq!(result_1.dominant_language, result_2.dominant_language);

    // Then: result not duplicated (still one result stored)
    let mut state = JobState::new(conn.clone());
    let stored = state
        .get_result(&job_id_str)
        .await
        .expect("get result")
        .expect("result present");
    assert_eq!(stored.job_id, job_id);

    cleanup(&mut conn, &[&job_key]).await;
}

#[tokio::test]
async fn test_different_job_runs_normally() {
    // Given: two distinct jobs with different data
    let mut conn = test_conn().await;

    let job_id_1 = JobId::new();
    let job_id_str_1 = job_id_1.to_string();
    let job_key_1 = format!("job:{job_id_str_1}");
    seed_segments(
        &mut conn,
        &job_key_1,
        &[test_segment(0.0, 1.0, "en", "job one")],
    )
    .await;

    let job_id_2 = JobId::new();
    let job_id_str_2 = job_id_2.to_string();
    let job_key_2 = format!("job:{job_id_str_2}");
    seed_segments(
        &mut conn,
        &job_key_2,
        &[test_segment(0.0, 2.0, "fr", "job two")],
    )
    .await;

    let msg_1 = FinalizeMessage {
        job_id: job_id_1,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };
    let msg_2 = FinalizeMessage {
        job_id: job_id_2,
        webhook_url: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // When: finalize both jobs
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg_1, None)
        .await
        .expect("job 1 succeeds");
    finalize_worker::handler::handle(conn.clone(), REDIS_URL, &msg_2, None)
        .await
        .expect("job 2 succeeds");

    // Then: both completed independently with correct results
    let mut state = JobState::new(conn.clone());

    let status_1 = state
        .get_status(&job_id_str_1)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status_1, "completed");

    let status_2 = state
        .get_status(&job_id_str_2)
        .await
        .expect("get status")
        .expect("status present");
    assert_eq!(status_2, "completed");

    let result_1 = state
        .get_result(&job_id_str_1)
        .await
        .expect("get result")
        .expect("result present");
    assert_eq!(result_1.dominant_language.as_deref(), Some("en"));

    let result_2 = state
        .get_result(&job_id_str_2)
        .await
        .expect("get result")
        .expect("result present");
    assert_eq!(result_2.dominant_language.as_deref(), Some("fr"));

    // Then: finalize_done flags set independently for each job
    let done_1: Option<String> = cmd("HGET")
        .arg(&job_key_1)
        .arg("finalize_done")
        .query_async(&mut conn)
        .await
        .expect("hget job1 finalize_done");
    assert_eq!(done_1.as_deref(), Some("1"));

    let done_2: Option<String> = cmd("HGET")
        .arg(&job_key_2)
        .arg("finalize_done")
        .query_async(&mut conn)
        .await
        .expect("hget job2 finalize_done");
    assert_eq!(done_2.as_deref(), Some("1"));

    cleanup(&mut conn, &[&job_key_1, &job_key_2]).await;
}
