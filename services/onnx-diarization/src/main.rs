//! Diarization service entry point.

use anyhow::Context;
use axum::{
    Router,
    routing::{get, post},
};
use onnx_diarization::handler::{AppState, SherpaDiarizer, SherpaEmbedder, diarize, embed, health};
use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarizationConfig, OfflineSpeakerSegmentationModelConfig,
    OfflineSpeakerSegmentationPyannoteModelConfig, SpeakerEmbeddingExtractorConfig,
};
use std::env;
use std::sync::Arc;
use tower_http::trace::TraceLayer;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let seg_path = env::var("SEGMENTATION_MODEL_PATH")
        .unwrap_or_else(|_| "/models/pyannote-segmentation".to_string());
    let emb_path = env::var("EMBEDDING_MODEL_PATH")
        .unwrap_or_else(|_| "/models/3dspeaker-embedding".to_string());
    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());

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

    let diarizer = SherpaDiarizer::new(config);
    let state = AppState {
        diarizer: Arc::new(diarizer),
        embedder: Arc::new(SherpaEmbedder::new(format!("{emb_path}/model.onnx"))),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/diarize", post(diarize))
        .route("/embed", post(embed))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("diarization service listening on 0.0.0.0:{port}");
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}
