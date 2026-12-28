//! Tertiary ASR service wrapping sherpa-onnx Parakeet-TDT.

use anyhow::Context;
use axum::{
    Router, middleware,
    routing::{get, post},
};
use onnx_parakeet::handler::{
    AppState, SherpaAsrEngine, health, require_bearer, transcribe, transcribe_source,
};
use sherpa_onnx::{OfflineRecognizerConfig, OfflineTransducerModelConfig};
use std::{env, sync::Arc};

fn init_tracing() {
    let filter = std::env::var("SAP_LOG_FILTER")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".to_owned());
    let filter = tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|error| {
        eprintln!("invalid log filter: {error}");
        tracing_subscriber::EnvFilter::new("info")
    });
    let format = std::env::var("SAP_LOG_FORMAT").unwrap_or_else(|_| "text".to_owned());
    if format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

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

    let internal_token = env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let protected = Router::new()
        .route("/asr", post(transcribe))
        .route("/asr/source", post(transcribe_source))
        .route_layer(middleware::from_fn_with_state(
            internal_token,
            require_bearer,
        ))
        .with_state(state);
    let app = Router::new().route("/health", get(health)).merge(protected);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}
