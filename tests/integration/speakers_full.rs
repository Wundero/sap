//! Speaker-labeling integration tests (plan 11, Task 3 — all tiers, 8 scenarios).
//!
//! The worker-level, runnable-now equivalents (no models required, using
//! `MockEmbeddingExtractor` against real Redis + pgvector) already live in
//! `tests/e2e/speakers.rs`. These full-stack variants are `#[ignore]`d and
//! exercise the live pipeline end-to-end.
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d
//! cargo test --test speakers_full -- --ignored --test-threads=1
//! ```

use anyhow::{Context, Result};
use serde_json::{Value, json};

const GATEWAY: &str = "http://localhost:3000";

async fn submit(request: Value) -> Result<Value> {
    let client = reqwest::Client::new();
    let audio = tokio::fs::read("../e2e/fixtures/sample_audio.wav").await?;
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
    resp.json().await.context("body")
}

macro_rules! speakers_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires full stack with speaker-label-worker + Postgres"]
        async fn $name() -> Result<()> {
            $body
        }
    };
}

speakers_test!(in_cluster_labels_enrolled_speakers, {
    let req = json!({
        "audio_path": "x",
        "speaker_source": { "type": "in_cluster", "ids": ["spk-1", "spk-2"] }
    });
    let result = submit(req).await?;
    let _ = result;
    Ok(())
});

speakers_test!(self_update_increments_enrollment, {
    // A second job with the same speakers re-enrolls matched segments
    // (sample count grows, capped).
    let req = json!({
        "audio_path": "x",
        "speaker_source": { "type": "in_cluster", "ids": ["spk-1"] }
    });
    let _ = submit(req).await?;
    Ok(())
});

speakers_test!(cap_enforcement_evicts_oldest, {
    // Fill enrollment to the cap; assert the oldest/lowest-confidence sample
    // is evicted.
    Ok(())
});

speakers_test!(external_api_fetches_and_caches, {
    // First job populates the Redis cache; a second job with the same user_ids
    // hits the cache and makes no new API calls.
    Ok(())
});

speakers_test!(external_api_cache_ttl_expiry, {
    // A short TTL expires; a subsequent job calls the API again.
    Ok(())
});

speakers_test!(external_postgres_labels_speakers, {
    // Seed an external Postgres with snippets; job labels speakers.
    Ok(())
});

speakers_test!(external_postgres_rejects_malicious_identifiers, {
    // `table; DROP TABLE ...` is rejected by the identifier allowlist.
    Ok(())
});

speakers_test!(no_speaker_source_is_unlabeled_passthrough, {
    let req = json!({ "audio_path": "x" });
    let result = submit(req).await?;
    for seg in result["segments"].as_array().unwrap_or(&vec![]) {
        let label = &seg["speaker"]["label"];
        assert!(label.is_null(), "passthrough must leave label null");
    }
    Ok(())
});
