use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::routing::post;
use axum::{Json, Router};
use sap_telemetry::{SpanKind, SpanStatus, Telemetry, TelemetryConfig, spec};

async fn spawn_collector() -> (String, Arc<Mutex<Vec<(String, serde_json::Value)>>>) {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let state = captured.clone();
    let app = Router::new()
        .route(
            "/v1/traces",
            post(move |body: Bytes| {
                let state = state.clone();
                async move {
                    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    state.lock().unwrap().push(("/v1/traces".into(), value));
                    Json(serde_json::json!({}))
                }
            }),
        )
        .route(
            "/v1/metrics",
            post({
                let state = captured.clone();
                move |body: Bytes| {
                    let state = state.clone();
                    async move {
                        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        state.lock().unwrap().push(("/v1/metrics".into(), value));
                        Json(serde_json::json!({}))
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), captured)
}

#[tokio::test]
async fn otlp_export_sends_standard_json_and_resource_attributes_when_configured() {
    let (endpoint, captured) = spawn_collector().await;
    let telemetry = Telemetry::new(TelemetryConfig {
        service_name: "sap-server".into(),
        service_role: "api".into(),
        instance_id: "replica-1".into(),
        environment: "test".into(),
        otlp_endpoint: Some(endpoint),
        otlp_traces: true,
        otlp_metrics: true,
        otlp_timeout: Duration::from_secs(1),
        export_interval: Duration::from_millis(50),
        ..TelemetryConfig::new("sap-server", "api")
    });
    assert!(telemetry.start_exporters());
    telemetry.record_histogram(
        spec::HTTP_SERVER_REQUEST_DURATION,
        &[
            ("http.request.method", "GET"),
            ("http.route", "/health"),
            ("http.response.status_code", "200"),
        ],
        0.05,
    );
    let parent = sap_telemetry::TraceContext::new_root();
    let mut span = telemetry.start_span_with_parent(Some(&parent), "GET /health", SpanKind::Server);
    span.add_attribute("http.request.method", "GET");
    span.add_attribute("prompt", "must not be exported");
    span.end(SpanStatus::Ok);

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let ready = {
            let bodies = captured.lock().unwrap();
            bodies.iter().any(|(path, _)| path == "/v1/traces")
                && bodies.iter().any(|(path, _)| path == "/v1/metrics")
        };
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "collector did not receive both signals"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let bodies = captured.lock().unwrap().clone();
    let (_, traces) = bodies
        .iter()
        .find(|(path, _)| path == "/v1/traces")
        .unwrap();
    let spans = traces["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0]["name"], "GET /health");
    assert_eq!(spans[0]["traceId"], span_trace_id(&parent));
    assert_eq!(spans[0]["parentSpanId"], span_id_hex(&parent.span_id));
    let trace_text = serde_json::to_string(traces).unwrap();
    assert!(!trace_text.contains("must not be exported"));
    let resource = traces["resourceSpans"][0]["resource"]["attributes"]
        .as_array()
        .unwrap();
    let keys: Vec<&str> = resource
        .iter()
        .map(|attribute| attribute["key"].as_str().unwrap())
        .collect();
    for key in [
        "service.name",
        "service.version",
        "service.instance.id",
        "deployment.environment.name",
        "telemetry.sdk.name",
        "telemetry.sdk.language",
    ] {
        assert!(keys.contains(&key), "missing resource attribute {key}");
    }
    let (_, metrics) = bodies
        .iter()
        .find(|(path, _)| path == "/v1/metrics")
        .unwrap();
    let exported = metrics["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .unwrap();
    let http = exported
        .iter()
        .find(|metric| metric["name"] == spec::HTTP_SERVER_REQUEST_DURATION)
        .unwrap();
    assert_eq!(http["unit"], "s");
    assert!(http["histogram"]["dataPoints"][0]["bucketCounts"].is_array());
}

fn span_trace_id(context: &sap_telemetry::TraceContext) -> String {
    context
        .trace_id
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn span_id_hex(bytes: &[u8; 8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn slow_or_failing_collector_never_blocks_recording() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let app = Router::new()
            .route(
                "/v1/traces",
                post(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Json(serde_json::json!({}))
                }),
            )
            .route(
                "/v1/metrics",
                post(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Json(serde_json::json!({}))
                }),
            );
        axum::serve(listener, app).await.unwrap();
    });
    let telemetry = Telemetry::new(TelemetryConfig {
        otlp_endpoint: Some(format!("http://{address}")),
        otlp_traces: true,
        otlp_metrics: true,
        otlp_timeout: Duration::from_millis(250),
        export_interval: Duration::from_millis(20),
        ..TelemetryConfig::new("sap-server", "api")
    });
    assert!(telemetry.start_exporters());
    let started = Instant::now();
    for _ in 0..200 {
        telemetry.record_histogram(
            spec::HTTP_SERVER_REQUEST_DURATION,
            &[
                ("http.request.method", "GET"),
                ("http.route", "/health"),
                ("http.response.status_code", "200"),
            ],
            0.01,
        );
        let mut span = telemetry.start_span("work", SpanKind::Internal);
        span.add_attribute("http.route", "/health");
        span.end(SpanStatus::Ok);
        tokio::task::yield_now().await;
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "recording blocked on collector: {elapsed:?}"
    );
}

#[tokio::test]
async fn prometheus_listener_requires_configured_bearer_token() {
    let telemetry = Telemetry::new(TelemetryConfig::new("sap-server", "api"));
    telemetry.record_counter(
        spec::SAP_JOBS_COMPLETED,
        &[("queue", "default"), ("work_kind", "transcribe")],
        1,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let serving = sap_telemetry::export::serve_prometheus_listener(
        telemetry.clone(),
        listener,
        Some("secret".into()),
    );
    tokio::spawn(serving);
    let client = reqwest::Client::new();
    let base = format!("http://{address}");
    let unauthorized = client.get(format!("{base}/metrics")).send().await.unwrap();
    assert_eq!(unauthorized.status(), 401);
    let response = client
        .get(format!("{base}/metrics"))
        .bearer_auth("secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains("sap_jobs_completed"), "{body}");
    assert!(!body.contains("tenant"));
    let missing = client.get(format!("{base}/other")).send().await.unwrap();
    assert_eq!(missing.status(), 404);
}
