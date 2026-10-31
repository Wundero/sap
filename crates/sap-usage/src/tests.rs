//! Unit tests for mapping helpers and a database roundtrip test.
//!
//! The roundtrip test is gated: it skips (does not fail) when Postgres is
//! unreachable, so `cargo test -p sap-usage` stays green on a bare checkout.

use super::{EventType, UsageEvent, UsageRecorder};
use sap_core::usage::{UsageAccumulator, UsageContext, UsageStatus};
use std::time::Duration;
use uuid::Uuid;

const DEFAULT_DATABASE_URL: &str = "postgres://sap:sap_dev@localhost:5432/sap";

#[test]
fn event_type_as_str() {
    assert_eq!(EventType::Job.as_str(), "job");
    assert_eq!(EventType::Session.as_str(), "session");
    assert_eq!(EventType::Conversation.as_str(), "conversation");
    assert_eq!(EventType::Tts.as_str(), "tts");
}

#[test]
fn from_accumulator_maps_fields() {
    let mut acc = UsageAccumulator::default();
    acc.record_llm("gpt", "v1", 100, 10, 50, Duration::from_millis(200));
    acc.record_llm("gpt", "v1", 20, 5, 10, Duration::from_millis(50));
    acc.record_model("whisper", "v2", 2.5, 8000, Duration::from_secs(1));
    acc.record_stage("align", Duration::from_millis(1500));
    acc.queue_wait = Duration::from_millis(350);
    acc.escalations = 2;
    acc.turns = 3;
    acc.status = UsageStatus::Failed;
    acc.error_message = Some("boom".to_string());

    let ctx = UsageContext {
        external_id: Some("ext-1".to_string()),
        metadata: Some(serde_json::json!({ "tier": "gold" })),
    };

    let run_id = Uuid::new_v4();
    let event =
        UsageEvent::from_accumulator(run_id, EventType::Job, &ctx, &acc, Duration::from_secs(5));

    assert_eq!(event.id, None);
    assert_eq!(event.external_id.as_deref(), Some("ext-1"));
    assert_eq!(event.run_id, run_id);
    assert_eq!(event.event_type, "job");
    assert_eq!(event.metadata, Some(serde_json::json!({ "tier": "gold" })));
    // Dominant model: gpt (2 calls) over whisper (1 call).
    assert_eq!(event.model_name.as_deref(), Some("gpt"));
    assert_eq!(event.model_version.as_deref(), Some("v1"));
    assert_eq!(event.input_tokens, 120);
    assert_eq!(event.input_cached_tokens, 15);
    assert_eq!(event.output_tokens, 60);
    assert!((event.audio_seconds - 2.5).abs() < f64::EPSILON);
    assert_eq!(event.audio_bytes, 8000);
    assert_eq!(event.total_duration_ms, 5000);
    assert_eq!(
        event.stage_durations,
        Some(serde_json::json!({ "align": 1500.0 }))
    );
    assert_eq!(event.queue_wait_ms, 350);
    assert_eq!(event.escalation_count, 2);
    assert_eq!(event.turn_count, 3);
    assert_eq!(event.status, "failed");
    assert_eq!(event.error_message.as_deref(), Some("boom"));
    assert_eq!(event.created_at, None);
}

#[test]
fn from_accumulator_empty_model_and_stages() {
    let ctx = UsageContext::default();
    let acc = UsageAccumulator::default();
    let event = UsageEvent::from_accumulator(
        Uuid::new_v4(),
        EventType::Session,
        &ctx,
        &acc,
        Duration::ZERO,
    );

    assert_eq!(event.model_name, None);
    assert_eq!(event.model_version, None);
    assert_eq!(event.stage_durations, None);
    assert_eq!(event.status, "completed");
    assert_eq!(event.input_tokens, 0);
    assert_eq!(event.total_duration_ms, 0);
}

#[tokio::test]
async fn usage_event_roundtrip() {
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());
    let pool = match sqlx::PgPool::connect(&url).await {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!("skipping usage-event roundtrip test: Postgres unreachable ({error})");
            return;
        }
    };

    let recorder = UsageRecorder::from_pool(pool.clone());

    let run_id = Uuid::new_v4();
    let external_id = format!("roundtrip-{}", Uuid::new_v4());
    let event = UsageEvent {
        id: None,
        external_id: Some(external_id.clone()),
        run_id,
        event_type: EventType::Job.as_str().to_string(),
        metadata: Some(serde_json::json!({ "customer": { "tier": "gold" } })),
        model_name: Some("qwen3-asr".to_string()),
        model_version: Some("v2".to_string()),
        input_tokens: 1234,
        input_cached_tokens: 56,
        output_tokens: 789,
        audio_seconds: 12.5,
        audio_bytes: 1024,
        total_duration_ms: 9001,
        stage_durations: Some(serde_json::json!({ "transcribe": 1234.0, "align": 567.0 })),
        queue_wait_ms: 321,
        escalation_count: 2,
        turn_count: 3,
        status: "completed".to_string(),
        error_message: None,
        created_at: None,
    };

    recorder
        .record(&event)
        .await
        .expect("insert should succeed");

    let fetched: UsageEvent = sqlx::query_as("SELECT * FROM usage_events WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .expect("row should be readable back");

    // Clean up before asserting, so a failing assertion does not leak the row.
    sqlx::query("DELETE FROM usage_events WHERE run_id = $1")
        .bind(run_id)
        .execute(&pool)
        .await
        .expect("cleanup delete should succeed");

    assert_eq!(fetched.run_id, run_id);
    assert_eq!(fetched.external_id, Some(external_id));
    assert_eq!(fetched.event_type, "job");
    assert_eq!(
        fetched.metadata,
        Some(serde_json::json!({ "customer": { "tier": "gold" } }))
    );
    assert_eq!(fetched.model_name.as_deref(), Some("qwen3-asr"));
    assert_eq!(fetched.model_version.as_deref(), Some("v2"));
    assert_eq!(fetched.input_tokens, 1234);
    assert_eq!(fetched.input_cached_tokens, 56);
    assert_eq!(fetched.output_tokens, 789);
    assert!((fetched.audio_seconds - 12.5).abs() < f64::EPSILON);
    assert_eq!(fetched.audio_bytes, 1024);
    assert_eq!(fetched.total_duration_ms, 9001);
    assert_eq!(
        fetched.stage_durations,
        Some(serde_json::json!({ "transcribe": 1234.0, "align": 567.0 }))
    );
    assert_eq!(fetched.queue_wait_ms, 321);
    assert_eq!(fetched.escalation_count, 2);
    assert_eq!(fetched.turn_count, 3);
    assert_eq!(fetched.status, "completed");
    assert_eq!(fetched.error_message, None);
    assert!(fetched.id.is_some(), "DB should fill the id default");
    assert!(
        fetched.created_at.is_some(),
        "DB should fill created_at default"
    );
}
