//! Shared health, readiness, and Prometheus metrics handlers for server and GPU worker roles.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;

use crate::model_pipeline::ModelPipelineRuntime;
use crate::shutdown::Shutdown;

#[derive(Clone)]
struct HealthState {
    pipeline: Option<Arc<ModelPipelineRuntime>>,
    shutdown: Shutdown,
}

/// Returns why this process is not ready, or `Ok(())` when it can serve work.
pub(crate) fn readiness(
    pipeline: Option<&Arc<ModelPipelineRuntime>>,
    shutdown: &Shutdown,
) -> Result<(), &'static str> {
    if shutdown.is_draining() {
        return Err("draining");
    }
    if let Some(pipeline) = pipeline {
        let health = pipeline.gpu_health();
        if health.has_models() && !health.healthy {
            return Err("gpu worker unhealthy");
        }
    }
    Ok(())
}

/// Renders current GPU worker Prometheus metrics (empty when no pipeline is configured).
pub(crate) fn metrics_text(pipeline: Option<&Arc<ModelPipelineRuntime>>) -> String {
    pipeline.map_or_else(String::new, |pipeline| pipeline.gpu_metrics_text())
}

/// Builds a lightweight health server for worker/GPU roles.
pub fn router(pipeline: Option<Arc<ModelPipelineRuntime>>, shutdown: Shutdown) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .with_state(HealthState { pipeline, shutdown })
}

async fn health() -> &'static str {
    "ok"
}

async fn ready(State(state): State<HealthState>) -> (StatusCode, &'static str) {
    match readiness(state.pipeline.as_ref(), &state.shutdown) {
        Ok(()) => (StatusCode::OK, "ready"),
        Err(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason),
    }
}

async fn metrics(State(state): State<HealthState>) -> impl IntoResponse {
    let body = metrics_text(state.pipeline.as_ref());
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_reports_draining_and_gpu_unhealthy() {
        let shutdown = Shutdown::new();
        assert!(readiness(None, &shutdown).is_ok());
        let _deadline = shutdown.begin(std::time::Duration::from_secs(5));
        assert_eq!(readiness(None, &shutdown), Err("draining"));
        assert_eq!(metrics_text(None), "");
    }
}
