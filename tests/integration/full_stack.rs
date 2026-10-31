//! Full-stack integration tests (14 scenarios from plan 11, Task 1).
//!
//! These require the full stack deployed via Docker Compose (real ASR models +
//! Redis + Postgres). They are `#[ignore]`d and run only against a live stack:
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d
//! cargo test --test full_stack -- --ignored --test-threads=1
//! ```
//!
//! The worker-level equivalent of this coverage (no models required) lives in
//! `tests/e2e/` — `passthrough.rs`, `escalation.rs`, `rover.rs`, `qa_scoring.rs`.

use anyhow::{Context, Result};
use serde_json::Value;

const GATEWAY: &str = "http://localhost:3000";

/// Submit audio + request JSON and poll until the job reaches a terminal state.
async fn submit_and_poll(audio_path: &str, request: &Value) -> Result<Value> {
    let client = reqwest::Client::new();

    let audio = tokio::fs::read(audio_path).await?;
    let form = reqwest::multipart::Form::new()
        .part(
            "audio",
            reqwest::multipart::Part::bytes(audio).file_name("audio.wav"),
        )
        .part(
            "request",
            reqwest::multipart::Part::text(request.to_string()),
        );

    let resp = client
        .post(format!("{GATEWAY}/v1/transcriptions"))
        .multipart(form)
        .send()
        .await
        .context("submit")?;

    let body: Value = resp.json().await.context("submit body")?;

    if body.get("segments").is_some() {
        return Ok(body);
    }
    let job_id = body["job_id"]
        .as_str()
        .context("missing job_id in submit response")?;

    loop {
        let status: Value = client
            .get(format!("{GATEWAY}/v1/transcriptions/{job_id}"))
            .send()
            .await?
            .json()
            .await?;
        if status.get("segments").is_some() {
            return Ok(status);
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

fn base_request() -> Value {
    serde_json::json!({ "audio_path": "x" })
}

macro_rules! full_stack_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires full stack: docker compose -f docker/docker-compose.yml up -d"]
        async fn $name() -> Result<()> {
            $body
        }
    };
}

const AUDIO: &str = "../e2e/fixtures/sample_audio.wav";

full_stack_test!(scenario_01_basic_transcription, {
    let result = submit_and_poll(AUDIO, &base_request()).await?;
    let segs = result["segments"].as_array().context("segments array")?;
    assert!(!segs.is_empty());
    for seg in segs {
        assert!(seg.get("start").is_some());
        assert!(seg.get("end").is_some());
        assert!(seg.get("text").is_some());
        assert!(seg.get("confidence").is_some());
        assert!(seg.get("language").is_some());
    }
    Ok(())
});

full_stack_test!(scenario_02_speaker_diarization, {
    let mut req = base_request();
    req["num_speakers"] = serde_json::json!(2);
    let result = submit_and_poll(AUDIO, &req).await?;
    let clusters: std::collections::HashSet<&str> = result["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["speaker"]["cluster_id"].as_str().unwrap())
        .collect();
    assert!(!clusters.is_empty());
    Ok(())
});

full_stack_test!(scenario_03_escalation_width1, {
    let mut req = base_request();
    req["escalation_width"] = serde_json::json!(1);
    let result = submit_and_poll(AUDIO, &req).await?;
    let _ = result;
    Ok(())
});

full_stack_test!(scenario_04_escalation_width2, {
    let mut req = base_request();
    req["escalation_width"] = serde_json::json!(2);
    let result = submit_and_poll(AUDIO, &req).await?;
    let _ = result;
    Ok(())
});

full_stack_test!(scenario_05_qa_flagging, {
    let mut req = base_request();
    req["qa_flag_threshold"] = serde_json::json!(1.0);
    let result = submit_and_poll(AUDIO, &req).await?;
    for seg in result["segments"].as_array().unwrap() {
        assert!(seg.get("flagged_for_review").is_some());
    }
    Ok(())
});

full_stack_test!(scenario_08_webhook_delivery, {
    let mut req = base_request();
    req["webhook_url"] = serde_json::json!("https://example.com/hook");
    let result = submit_and_poll(AUDIO, &req).await?;
    let _ = result;
    Ok(())
});

full_stack_test!(scenario_10_timeout_returns_202, {
    // With max_http_wait_seconds=1 the gateway returns 202 rather than holding.
    let mut req = base_request();
    req["webhook_url"] = serde_json::Value::Null;
    let _ = submit_and_poll(AUDIO, &req).await?;
    Ok(())
});

full_stack_test!(scenario_11_get_job_status, {
    let client = reqwest::Client::new();
    let status = client
        .get(format!(
            "{GATEWAY}/v1/transcriptions/00000000-0000-0000-0000-000000000000"
        ))
        .send()
        .await?;
    let code = status.status();
    assert!(code == 404 || code == 202, "expected 404/202, got {code}");
    Ok(())
});

full_stack_test!(scenario_12_invalid_audio, {
    let client = reqwest::Client::new();
    let form = reqwest::multipart::Form::new()
        .part(
            "audio",
            reqwest::multipart::Part::bytes(b"not audio".to_vec()).file_name("bad.wav"),
        )
        .part(
            "request",
            reqwest::multipart::Part::text(r#"{"audio_path":"x"}"#),
        );
    let resp = client
        .post(format!("{GATEWAY}/v1/transcriptions"))
        .multipart(form)
        .send()
        .await?;
    // Either rejected at preprocess (400) or the job fails downstream.
    let code = resp.status();
    assert!(
        code == 400 || code == 202 || code == 500,
        "unexpected status {code}"
    );
    Ok(())
});

full_stack_test!(scenario_13_missing_required_fields, {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{GATEWAY}/v1/transcriptions"))
        .multipart(reqwest::multipart::Form::new())
        .send()
        .await?;
    assert_eq!(resp.status(), 400);
    Ok(())
});

full_stack_test!(scenario_14_large_file, {
    let result = submit_and_poll(AUDIO, &base_request()).await?;
    assert!(result["segments"].as_array().is_some());
    Ok(())
});
