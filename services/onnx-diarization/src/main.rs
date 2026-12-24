//! Diarization service entry point.

use anyhow::Context;
use axum::{
    Router, middleware,
    routing::{get, post},
};
use onnx_diarization::handler::{
    AppState, SherpaDiarizer, SherpaEmbedder, diarize, embed, health, require_bearer,
};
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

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
    let app = Router::new()
        .route("/health", get(health))
        .merge(protected)
        .layer(TraceLayer::new_for_http());

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .with_context(|| format!("failed to bind 0.0.0.0:{port}"))?;

    tracing::info!("diarization service listening on 0.0.0.0:{port}");
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}
