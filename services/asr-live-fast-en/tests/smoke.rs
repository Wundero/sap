//! Integration smoke test for asr-live-fast-en.
//!
//! Ignored by default because it requires the Zipformer English model files at
//! `ZIPFORMER_EN_MODEL_PATH`.

use std::time::Duration;

/// Placeholder smoke test. Run with `cargo test -p asr-live-fast-en --test smoke -- --ignored`
/// after mounting the model artifacts.
#[tokio::test]
#[ignore = "requires zipformer-en model files"]
async fn health_endpoint_responds_ok() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}
