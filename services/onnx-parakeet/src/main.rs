//! Tertiary ASR service wrapping sherpa-onnx Parakeet-TDT.

use anyhow::Context;
use axum::{
    Router,
    routing::{get, post},
};
use sherpa_onnx::{OfflineRecognizerConfig, OfflineTransducerModelConfig};
use std::{env, sync::Arc};

mod handler;

use handler::{AppState, SherpaAsrEngine, health, transcribe, transcribe_source};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let model_path =
        env::var("PARAKEET_MODEL_PATH").unwrap_or_else(|_| "/models/parakeet-tdt".to_string());
    let port = env::var("PORT")
        .unwrap_or_else(|_| "8080".to_string())
        .parse::<u16>()
        .context("PORT must be a valid u16")?;

    tracing::info!(model_path = %model_path, port = %port, "initializing onnx-parakeet");

    let mut config = OfflineRecognizerConfig::default();
    config.model_config.transducer = OfflineTransducerModelConfig {
        encoder: Some(format!("{model_path}/encoder.int8.onnx")),
        decoder: Some(format!("{model_path}/decoder.int8.onnx")),
        joiner: Some(format!("{model_path}/joiner.int8.onnx")),
    };
    config.model_config.tokens = Some(format!("{model_path}/tokens.txt"));
    config.model_config.model_type = Some("nemo_transducer".into());

    let engine = SherpaAsrEngine::create(config)
        .map_err(|err| anyhow::anyhow!("failed to load Parakeet-TDT ASR engine: {err}"))?;
    let state = AppState {
        engine: Arc::new(engine),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/asr", post(transcribe))
        .route("/asr/source", post(transcribe_source))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}
