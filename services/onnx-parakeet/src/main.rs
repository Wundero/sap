//! Tertiary ASR service wrapping sherpa-onnx Parakeet-TDT.

use anyhow::Context;
use axum::{
    Router, middleware,
    routing::{get, post},
};
use onnx_parakeet::handler::{
    AppState, SherpaAsrEngine, health, require_bearer, transcribe, transcribe_source,
};
use sherpa_onnx::{
    OfflineRecognizerConfig, OfflineTransducerModelConfig, OnlineRecognizerConfig,
    OnlineTransducerModelConfig,
};
use std::{env, sync::Arc};

mod stream;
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
    sap_cpu::log_startup();
    let telemetry = sap_telemetry::install_global(sap_telemetry::TelemetryConfig::from_env(
        "onnx-parakeet",
        "model",
    ));
    telemetry.start_exporters();
    let _machine_metrics = sap_telemetry::spawn_machine_metrics_sampler(
        telemetry.clone(),
        std::time::Duration::from_secs(
            std::env::var("SAP_MACHINE_METRICS_INTERVAL_SECONDS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|value| *value > 0)
                .unwrap_or(60),
        ),
    );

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

    let load_started = std::time::Instant::now();
    let engine = match SherpaAsrEngine::create(config) {
        Ok(engine) => {
            sap_telemetry::model_call::record_load("parakeet-tdt", load_started, None);
            engine
        }
        Err(err) => {
            sap_telemetry::model_call::record_load(
                "parakeet-tdt",
                load_started,
                Some("load_error"),
            );
            return Err(anyhow::anyhow!(
                "failed to load Parakeet-TDT ASR engine: {err}"
            ));
        }
    };
    let state = AppState {
        engine: Arc::new(engine),
    };
    let _ = sap_telemetry::usage::service_tracker(
        "transcribe:parakeet-tdt",
        sap_telemetry::usage::env_uses_gpu(false),
        sap_telemetry::BatchBasis::AudioSeconds,
    );

    let streaming_engine = build_streaming_engine()?;
    let internal_token = env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let protected = Router::new()
        .route("/asr", post(transcribe))
        .route("/asr/source", post(transcribe_source))
        .route_layer(middleware::from_fn_with_state(
            internal_token.clone(),
            require_bearer,
        ))
        .with_state(state);
    let streaming = stream::router(streaming_engine, internal_token);
    let app = Router::new()
        .route("/health", get(health))
        .merge(protected)
        .merge(streaming)
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::add_usage_contract_header,
        ))
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::track_http_request,
        ));

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}

fn build_streaming_engine() -> anyhow::Result<Option<Arc<dyn stream::StreamEngine>>> {
    let Some(model_path) = env::var("PARAKEET_STREAM_MODEL_PATH")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        tracing::info!("PARAKEET_STREAM_MODEL_PATH is unset; /stream live endpoint is disabled");
        return Ok(None);
    };
    let model_type =
        env::var("PARAKEET_STREAM_MODEL_TYPE").unwrap_or_else(|_| "nemo_transducer".to_owned());
    let mut config = OnlineRecognizerConfig::default();
    config.model_config.transducer = OnlineTransducerModelConfig {
        encoder: Some(resolve_file(
            &model_path,
            &["encoder.int8.onnx", "encoder.onnx"],
        )),
        decoder: Some(resolve_file(
            &model_path,
            &["decoder.int8.onnx", "decoder.onnx"],
        )),
        joiner: Some(resolve_file(
            &model_path,
            &["joiner.int8.onnx", "joiner.onnx"],
        )),
    };
    config.model_config.tokens = Some(resolve_file(&model_path, &["tokens.txt"]));
    config.model_config.model_type = Some(model_type);
    config.decoding_method = Some("greedy_search".into());
    config.enable_endpoint = true;
    let engine = stream::SherpaOnlineEngine::create(&config)
        .map_err(|err| anyhow::anyhow!("failed to load streaming ASR engine: {err}"))?;
    tracing::info!(%model_path, "streaming ASR endpoint enabled");
    Ok(Some(Arc::new(engine)))
}

fn resolve_file(model_path: &str, candidates: &[&str]) -> String {
    let mut paths = candidates.iter().map(|name| format!("{model_path}/{name}"));
    let first = paths.next().unwrap_or_default();
    std::iter::once(first.clone())
        .chain(paths)
        .find(|path| std::path::Path::new(path).is_file())
        .unwrap_or(first)
}
