//! Integration smoke test for the onnx-parakeet service.
//!
//! This test is ignored by default because it requires the Parakeet-TDT model
//! files to be present at `PARAKEET_MODEL_PATH`.

use std::time::Duration;

const SMOKE_PORT: u16 = 18080;
const STARTUP_SECONDS: u64 = 30;

#[ignore = "requires Parakeet-TDT model files"]
#[tokio::test]
async fn health_check_smoke() {
    let model_path =
        std::env::var("PARAKEET_MODEL_PATH").unwrap_or_else(|_| "/models/parakeet-tdt".to_string());

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_onnx-parakeet"))
        .env("PARAKEET_MODEL_PATH", model_path)
        .env("PORT", SMOKE_PORT.to_string())
        .spawn()
        .expect("spawn onnx-parakeet");

    // Wait for the model to load and the HTTP server to start.
    tokio::time::sleep(Duration::from_secs(STARTUP_SECONDS)).await;

    let url = format!("http://127.0.0.1:{SMOKE_PORT}/health");
    let response = reqwest::get(&url).await.expect("health request");
    assert!(
        response.status().is_success(),
        "health endpoint returned {}",
        response.status()
    );

    let _ = child.start_kill();
}
