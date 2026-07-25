//! Integration smoke test for the secondary ASR service.
//!
//! Ignored by default because it requires Whisper model files at
//! `/models/whisper-large-v3`.

use sap_audio::io::{generate_sine_wave, write_wav};
use std::{process::Command, time::Duration};

#[tokio::test]
#[ignore = "requires model files"]
async fn smoke_transcribe_sine_wave() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind to random port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let binary = env!("CARGO_BIN_EXE_asr-secondary");

    let samples = generate_sine_wave(440.0, 16000, 2.0);
    let wav_path = std::env::temp_dir().join("asr_secondary_smoke.wav");
    write_wav(&wav_path, &samples, 16000).expect("write test wav");

    let mut child = Command::new(binary)
        .env("PORT", port.to_string())
        .env("WHISPER_MODEL_PATH", "/models/whisper-large-v3")
        .spawn()
        .expect("spawn asr-secondary");

    let client = reqwest::Client::new();
    let mut healthy = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
        {
            if resp.status().is_success() {
                healthy = true;
                break;
            }
        }
    }
    assert!(healthy, "server did not become healthy");

    let wav_bytes = tokio::fs::read(&wav_path).await.expect("read test wav");
    let resp = client
        .post(format!("http://127.0.0.1:{port}/asr"))
        .header("X-Language", "en")
        .body(wav_bytes)
        .send()
        .await
        .expect("post /asr");

    assert_eq!(resp.status(), 200);

    let body = resp.json::<serde_json::Value>().await.expect("parse json");
    assert!(body.get("text").is_some(), "response missing text");
    assert!(body.get("tokens").is_some(), "response missing tokens");
    assert!(body.get("language").is_some(), "response missing language");

    let _ = child.kill();
}
