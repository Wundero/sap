//! Diarization service entry point.

use anyhow::Context;
use onnx_diarization::handler::{
    AppState, BackendDiarizer, BackendSpeakerEmbedder, Diarizer, SherpaDiarizer, SherpaEmbedder,
    SpeakerEmbedder, router,
};
use sap_processing::diarization::{DiarizationBackend, SpeakrsDiarizationBackend, SpeakrsOptions};
use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarizationConfig, OfflineSpeakerSegmentationModelConfig,
    OfflineSpeakerSegmentationPyannoteModelConfig, SpeakerEmbeddingExtractorConfig,
};
use std::env;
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

fn env_parse_seconds(name: &str, default: u64) -> anyhow::Result<u64> {
    match env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .map_err(|_| anyhow::anyhow!("invalid {name} value: {value}")),
        Err(_) => Ok(default),
    }
}

fn resolve_num_threads(configured: Option<&str>, available: usize) -> anyhow::Result<i32> {
    let threads = match configured {
        Some(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<usize>()
            .map_err(|_| anyhow::anyhow!("invalid DIARIZATION_NUM_THREADS value: {value}"))?,
        _ => available,
    };
    if threads == 0 {
        return Err(anyhow::anyhow!(
            "DIARIZATION_NUM_THREADS must be at least 1"
        ));
    }
    i32::try_from(threads)
        .map_err(|_| anyhow::anyhow!("DIARIZATION_NUM_THREADS exceeds supported range"))
}

fn diarization_num_threads() -> anyhow::Result<i32> {
    let available = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    resolve_num_threads(
        env::var("DIARIZATION_NUM_THREADS").ok().as_deref(),
        available,
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();
    sap_cpu::log_startup();
    let telemetry = sap_telemetry::install_global(sap_telemetry::TelemetryConfig::from_env(
        "onnx-diarization",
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

    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    let load_started = std::time::Instant::now();
    let (diarizer, embedder): (Arc<dyn Diarizer>, Arc<dyn SpeakerEmbedder>) =
        match env::var("DIARIZATION_BACKEND")
            .unwrap_or_else(|_| "sherpa".to_string())
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "sherpa" | "onnx" | "http" => {
                let seg_path = env::var("SEGMENTATION_MODEL_PATH")
                    .unwrap_or_else(|_| "/models/pyannote-segmentation".to_string());
                let emb_path = env::var("EMBEDDING_MODEL_PATH")
                    .unwrap_or_else(|_| "/models/3dspeaker-embedding".to_string());
                let num_threads = diarization_num_threads()?;
                let config = OfflineSpeakerDiarizationConfig {
                    segmentation: OfflineSpeakerSegmentationModelConfig {
                        pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                            model: Some(format!("{seg_path}/model.onnx")),
                            ..Default::default()
                        },
                        num_threads,
                        ..Default::default()
                    },
                    embedding: SpeakerEmbeddingExtractorConfig {
                        model: Some(format!("{emb_path}/model.onnx")),
                        num_threads,
                        ..Default::default()
                    },
                    clustering: FastClusteringConfig {
                        num_clusters: -1,
                        threshold: 0.5,
                        ..Default::default()
                    },
                    min_duration_on: 0.5,
                    min_duration_off: 0.5,
                };
                (
                    Arc::new(SherpaDiarizer::new(config)),
                    Arc::new(SherpaEmbedder::new(
                        format!("{emb_path}/model.onnx"),
                        num_threads,
                    )),
                )
            }
            "speakrs" => {
                let model_dir = env::var("SPEAKRS_MODEL_DIR")
                    .or_else(|_| env::var("SPEAKRS_MODELS_DIR"))
                    .unwrap_or_else(|_| "/models/speakrs".to_string());
                let execution_mode = env::var("SPEAKRS_MODE")
                    .unwrap_or_else(|_| "cpu".to_string())
                    .parse()
                    .map_err(anyhow::Error::msg)?;
                let max_chunk_ms = env_parse_seconds("SPEAKRS_MAX_CHUNK_SECONDS", 1_800)? * 1000;
                let overlap_ms = env_parse_seconds("SPEAKRS_OVERLAP_SECONDS", 10)? * 1000;
                let options = SpeakrsOptions {
                    execution_mode,
                    max_chunk_ms,
                    overlap_ms,
                    ..SpeakrsOptions::default()
                };
                let backend: Arc<dyn DiarizationBackend> = Arc::new(
                    SpeakrsDiarizationBackend::from_dir(model_dir, options)
                        .map_err(|error| anyhow::anyhow!(error.to_string()))?,
                );
                (
                    Arc::new(BackendDiarizer::new(backend.clone())),
                    Arc::new(BackendSpeakerEmbedder::new(backend)),
                )
            }
            other => return Err(anyhow::anyhow!("unknown DIARIZATION_BACKEND: {other}")),
        };
    sap_telemetry::model_call::record_load("onnx-diarization", load_started, None);
    let state = AppState { diarizer, embedder };
    let _ = sap_telemetry::usage::service_tracker(
        "diarize:onnx-diarization",
        sap_telemetry::usage::env_uses_gpu(false),
        sap_telemetry::BatchBasis::AudioSeconds,
    );
    let _ = sap_telemetry::usage::service_tracker(
        "embed:3dspeaker-embedding",
        sap_telemetry::usage::env_uses_gpu(false),
        sap_telemetry::BatchBasis::AudioSeconds,
    );

    let internal_token = env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let app = router(state, internal_token)
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::add_usage_contract_header,
        ))
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::track_http_request,
        ));

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("diarization service listening on 0.0.0.0:{port}");
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_num_threads;

    #[test]
    fn num_threads_uses_available_when_unset_or_empty() {
        assert_eq!(resolve_num_threads(None, 12).unwrap(), 12);
        assert_eq!(resolve_num_threads(Some(""), 12).unwrap(), 12);
        assert_eq!(resolve_num_threads(Some("  "), 12).unwrap(), 12);
    }

    #[test]
    fn num_threads_parses_positive_override_and_rejects_invalid() {
        assert_eq!(resolve_num_threads(Some(" 8 "), 12).unwrap(), 8);
        assert!(resolve_num_threads(Some("0"), 12).is_err());
        assert!(resolve_num_threads(Some("-1"), 12).is_err());
        assert!(resolve_num_threads(Some("many"), 12).is_err());
    }
}
