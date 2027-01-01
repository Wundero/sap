//! Secondary ASR service: Whisper large-v3 via sherpa-onnx.
//!
//! Exposes:
//! - `GET /health` — liveness probe.
//! - `POST /asr` — offline transcription of raw WAV bytes.

use axum::{
    Router, middleware,
    routing::{get, post},
};
use onnx_whisper::handler::{self, AppState, SherpaAsrEngine};
use sherpa_onnx::{OfflineRecognizerConfig, OfflineWhisperModelConfig};
use std::sync::Arc;
use tower_http::trace::TraceLayer;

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
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_tracing();
    sap_cpu::log_startup();
    let telemetry = sap_telemetry::install_global(sap_telemetry::TelemetryConfig::from_env(
        "onnx-whisper",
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

    let model_path = std::env::var("WHISPER_MODEL_PATH")
        .unwrap_or_else(|_| "/models/whisper-large-v3".to_string());
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "8080".to_string())
        .parse::<u16>()
        .map_err(|err| format!("PORT must be a valid u16: {err}"))?;

    tracing::info!(model_path = %model_path, port = %port, "loading whisper model");

    let mut config = OfflineRecognizerConfig::default();
    config.model_config.whisper = OfflineWhisperModelConfig {
        encoder: Some(resolve_model_file(
            &model_path,
            &[
                "encoder.onnx",
                "large-v3-encoder.int8.onnx",
                "large-v3-encoder.onnx",
            ],
        )),
        decoder: Some(resolve_model_file(
            &model_path,
            &[
                "decoder.onnx",
                "large-v3-decoder.int8.onnx",
                "large-v3-decoder.onnx",
            ],
        )),
        // Auto-detect; a fixed language makes Whisper translate other languages.
        language: None,
        task: Some("transcribe".into()),
        enable_token_timestamps: true,
        ..Default::default()
    };
    config.model_config.tokens = Some(resolve_model_file(
        &model_path,
        &["tokens.txt", "large-v3-tokens.txt"],
    ));

    let load_started = std::time::Instant::now();
    let engine = match SherpaAsrEngine::create(config) {
        Ok(engine) => {
            sap_telemetry::model_call::record_load("whisper-large-v3", load_started, None);
            engine
        }
        Err(error) => {
            sap_telemetry::model_call::record_load(
                "whisper-large-v3",
                load_started,
                Some("load_error"),
            );
            return Err(error.into());
        }
    };
    let state = AppState {
        engine: Arc::new(engine),
    };
    let _ = sap_telemetry::usage::service_tracker(
        "transcribe:whisper-large-v3",
        sap_telemetry::usage::env_uses_gpu(false),
        sap_telemetry::BatchBasis::AudioSeconds,
    );

    let internal_token = std::env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let protected = Router::new()
        .route("/asr", post(handler::transcribe))
        .route("/asr/source", post(handler::transcribe_source))
        .route_layer(middleware::from_fn_with_state(
            internal_token,
            handler::require_bearer,
        ))
        .with_state(state);
    let app = Router::new()
        .route("/health", get(handler::health))
        .merge(protected)
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::add_usage_contract_header,
        ))
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::track_http_request,
        ));

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    tracing::info!(addr = %listener.local_addr()?, "server listening");

    axum::serve(listener, app).await?;
    Ok(())
}

fn resolve_model_file(model_path: &str, candidates: &[&str]) -> String {
    let mut paths = candidates.iter().map(|name| format!("{model_path}/{name}"));
    let first = paths.next().unwrap_or_default();
    std::iter::once(first.clone())
        .chain(paths)
        .find(|path| std::path::Path::new(path).is_file())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_model_archive_names() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large-v3-encoder.int8.onnx");
        std::fs::write(&path, b"model").unwrap();
        assert_eq!(
            resolve_model_file(
                directory.path().to_str().unwrap(),
                &["encoder.onnx", "large-v3-encoder.int8.onnx"]
            ),
            path.to_str().unwrap()
        );
    }
}
