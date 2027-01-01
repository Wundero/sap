//! Shared health, readiness, and Prometheus metrics handlers for server and GPU worker roles.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;

use sap_gpu_worker::GpuHealthSnapshot;

use crate::model_pipeline::ModelPipelineRuntime;
use crate::shutdown::Shutdown;

/// Source of GPU worker health for readiness and metrics.
pub trait GpuHealthSource: Send + Sync {
    /// Returns the current GPU worker health snapshot.
    fn gpu_health_snapshot(&self) -> GpuHealthSnapshot;
}

impl GpuHealthSource for ModelPipelineRuntime {
    fn gpu_health_snapshot(&self) -> GpuHealthSnapshot {
        ModelPipelineRuntime::gpu_health(self)
    }
}

#[derive(Clone)]
struct HealthState {
    source: Option<Arc<dyn GpuHealthSource>>,
    shutdown: Shutdown,
}

/// Returns why this process is not ready, or `Ok(())` when it can serve work.
pub(crate) fn readiness(
    pipeline: Option<&Arc<ModelPipelineRuntime>>,
    shutdown: &Shutdown,
) -> Result<(), &'static str> {
    readiness_from_source(
        pipeline.map(|pipeline| pipeline.as_ref() as &dyn GpuHealthSource),
        shutdown,
    )
}

pub(crate) fn readiness_from_source(
    source: Option<&dyn GpuHealthSource>,
    shutdown: &Shutdown,
) -> Result<(), &'static str> {
    if shutdown.is_draining() {
        return Err("draining");
    }
    if let Some(source) = source {
        let health = source.gpu_health_snapshot();
        if health.has_models() && !health.healthy {
            return Err("gpu worker unhealthy");
        }
    }
    Ok(())
}

/// Renders current GPU worker Prometheus metrics (empty when no pipeline is configured).
pub(crate) fn metrics_text(pipeline: Option<&Arc<ModelPipelineRuntime>>) -> String {
    metrics_text_from_source(pipeline.map(|pipeline| pipeline.as_ref() as &dyn GpuHealthSource))
}

pub(crate) fn metrics_text_from_source(source: Option<&dyn GpuHealthSource>) -> String {
    source.map_or_else(String::new, |source| {
        source.gpu_health_snapshot().prometheus_text()
    })
}

/// Builds a lightweight health server for worker/GPU roles.
pub fn router(pipeline: Option<Arc<ModelPipelineRuntime>>, shutdown: Shutdown) -> Router {
    router_with_source(
        pipeline.map(|pipeline| pipeline as Arc<dyn GpuHealthSource>),
        shutdown,
    )
}

pub(crate) fn router_with_source(
    source: Option<Arc<dyn GpuHealthSource>>,
    shutdown: Shutdown,
) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .with_state(HealthState { source, shutdown })
}

async fn health() -> &'static str {
    "ok"
}

async fn ready(State(state): State<HealthState>) -> (StatusCode, &'static str) {
    match readiness_from_source(state.source.as_deref(), &state.shutdown) {
        Ok(()) => (StatusCode::OK, "ready"),
        Err(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason),
    }
}

async fn metrics(State(state): State<HealthState>) -> impl IntoResponse {
    let body = metrics_text_from_source(state.source.as_deref());
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tower::ServiceExt;

    struct FakeHealth {
        unhealthy: AtomicBool,
    }

    impl GpuHealthSource for FakeHealth {
        fn gpu_health_snapshot(&self) -> GpuHealthSnapshot {
            let loaded = !self.unhealthy.load(Ordering::SeqCst);
            GpuHealthSnapshot {
                healthy: loaded,
                crashes_total: u64::from(!loaded),
                restarts_total: 0,
                last_restart_seconds: None,
                consecutive_crashes: u32::from(!loaded),
                requests_total: 0,
                failures_total: 0,
                batch_requests_total: 0,
                clips_total: 0,
                max_batch_clips: 0,
                last_error: (!loaded).then(|| "child crashed".to_owned()),
                models: BTreeMap::from([(
                    "asr".to_owned(),
                    sap_gpu_worker::ModelHealth {
                        id: "asr".into(),
                        version: "1.0.0".into(),
                        precision: "q4_k_m".into(),
                        backend: "fake".into(),
                        gpu_memory_mb: Some(1024),
                        loaded,
                        last_error: None,
                    },
                )]),
            }
        }
    }

    #[test]
    fn readiness_reports_draining_and_gpu_unhealthy() {
        let shutdown = Shutdown::new();
        assert!(readiness(None, &shutdown).is_ok());
        let _deadline = shutdown.begin(std::time::Duration::from_secs(5));
        assert_eq!(readiness(None, &shutdown), Err("draining"));
        assert_eq!(metrics_text(None), "");
    }

    #[tokio::test]
    async fn ready_returns_503_when_gpu_circuit_is_open_and_metrics_cover_model() {
        let source = Arc::new(FakeHealth {
            unhealthy: AtomicBool::new(true),
        });
        let app = router_with_source(Some(source.clone()), Shutdown::new());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"gpu worker unhealthy");

        let metrics = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(metrics.status(), StatusCode::OK);
        let body = axum::body::to_bytes(metrics.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("sap_gpu_healthy 0"), "{text}");
        assert!(
            text.contains(
                "sap_gpu_model_ready{model=\"asr\",version=\"1.0.0\",precision=\"q4_k_m\",backend=\"fake\"} 0"
            ),
            "{text}"
        );

        source.unhealthy.store(false, Ordering::SeqCst);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
