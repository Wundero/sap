//! `asr-live-fallback` service entry point.
//!
//! Serves a WebSocket `/stream` endpoint that performs streaming multilingual
//! ASR using sherpa-onnx [`OnlineRecognizer`], plus a `/health` check.

use std::env;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use axum::{routing::get, Router};
use sherpa_onnx::{OnlineParaformerModelConfig, OnlineRecognizer, OnlineRecognizerConfig};
use tower_http::trace::TraceLayer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use asr_live_fallback::handler::{health, ws_stream, AppState, SherpaLiveEngine};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let model_path = env::var("LIVE_FALLBACK_MODEL_PATH")
        .unwrap_or_else(|_| "/models/funasr-mlt-nano".to_string());
    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());

    let mut config = OnlineRecognizerConfig::default();
    // Use Paraformer model for multilingual streaming (FunASR-MLT-Nano may not
    // be a streaming model).
    config.model_config.paraformer = OnlineParaformerModelConfig {
        encoder: Some(format!("{model_path}/encoder.onnx")),
        decoder: Some(format!("{model_path}/decoder.onnx")),
    };
    config.model_config.tokens = Some(format!("{model_path}/tokens.txt"));
    config.decoding_method = Some("greedy_search".to_string());

    // Validate that the model can be loaded at startup. Each WebSocket stream
    // gets its own recognizer instance so sessions are isolated.
    let _ = OnlineRecognizer::create(&config)
        .context("failed to create OnlineRecognizer; verify model files exist")?;

    let engine = SherpaLiveEngine::new(config);
    let state = AppState {
        engine: Arc::new(engine),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/stream", get(ws_stream))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr: SocketAddr = format!("0.0.0.0:{port}")
        .parse()
        .context("invalid PORT")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("failed to bind listener")?;

    tracing::info!(%addr, "asr-live-fallback listening");
    axum::serve(listener, app)
        .await
        .context("server error")?;

    Ok(())
}
