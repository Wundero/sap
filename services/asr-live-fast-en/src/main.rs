//! English Zipformer streaming ASR service via WebSocket.

use std::sync::Arc;

use anyhow::Context;
mod handler;

use handler::{router, AppState, SherpaLiveEngine};
use sherpa_onnx::{OnlineRecognizerConfig, OnlineTransducerModelConfig};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let model_path = std::env::var("ZIPFORMER_EN_MODEL_PATH").unwrap_or_else(|_| "/models/zipformer-en".into());
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "8080".into())
        .parse::<u16>()
        .context("PORT must be a valid u16")?;

    let config = build_recognizer_config(&model_path);
    let engine = SherpaLiveEngine::new(config).context("failed to initialize SherpaLiveEngine")?;
    let state = AppState {
        engine: Arc::new(engine),
    };

    let app = router(state);
    let listener = std::net::TcpListener::bind(format!("0.0.0.0:{port}"))?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;

    tracing::info!(%port, %model_path, "asr-live-fast-en listening");

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        axum::serve(listener, app)
            .await
            .context("server error")
    })
}

fn build_recognizer_config(model_path: &str) -> OnlineRecognizerConfig {
    let mut config = OnlineRecognizerConfig::default();
    config.model_config.transducer = OnlineTransducerModelConfig {
        encoder: Some(format!("{model_path}/encoder.onnx")),
        decoder: Some(format!("{model_path}/decoder.onnx")),
        joiner: Some(format!("{model_path}/joiner.onnx")),
    };
    config.model_config.tokens = Some(format!("{model_path}/tokens.txt"));
    config.decoding_method = Some("greedy_search".into());
    config.enable_endpoint = true;
    config
}
