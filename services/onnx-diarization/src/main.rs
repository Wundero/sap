//! Diarization service entry point.

use anyhow::Context;
use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{get, post},
};
use onnx_diarization::handler::{
    AppState, BackendDiarizer, BackendSpeakerEmbedder, Diarizer, SherpaDiarizer, SherpaEmbedder,
    SpeakerEmbedder, diarize, embed, health, require_bearer,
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());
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
                let config = OfflineSpeakerDiarizationConfig {
                    segmentation: OfflineSpeakerSegmentationModelConfig {
                        pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                            model: Some(format!("{seg_path}/model.onnx")),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    embedding: SpeakerEmbeddingExtractorConfig {
                        model: Some(format!("{emb_path}/model.onnx")),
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
                    Arc::new(SherpaEmbedder::new(format!("{emb_path}/model.onnx"))),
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
    let state = AppState { diarizer, embedder };

    let internal_token = env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let protected = Router::new()
        .route("/diarize", post(diarize))
        .route("/embed", post(embed))
        .route_layer(middleware::from_fn_with_state(
            internal_token,
            require_bearer,
        ))
        .with_state(state);
    // 3 hours of 16 kHz mono PCM16 WAV is about 346 MB.
    const MAX_AUDIO_BODY_BYTES: usize = 512 * 1024 * 1024;
    let app = Router::new()
        .route("/health", get(health))
        .merge(protected)
        .layer(DefaultBodyLimit::max(MAX_AUDIO_BODY_BYTES))
        .layer(TraceLayer::new_for_http());

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("diarization service listening on 0.0.0.0:{port}");
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}
