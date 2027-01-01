//! Measures always-on instrumentation overhead with telemetry layers on and off.
//!
//! Run with: `cargo run --release -p sap-telemetry --example benchmark`

use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::get;
use sap_telemetry::{SpanKind, SpanStatus, Telemetry, TelemetryConfig, spec};
use tower::ServiceExt;

#[tokio::main]
async fn main() {
    let telemetry = Telemetry::new(TelemetryConfig::new("benchmark", "api"));
    let iterations = 100_000_u32;

    let started = Instant::now();
    let mut total = 0_u64;
    for index in 0..iterations {
        total = std::hint::black_box(total.wrapping_add(std::hint::black_box(u64::from(index))));
    }
    let baseline = started.elapsed();
    println!(
        "baseline loop: {:.1} ns/iteration ({total})",
        baseline.as_nanos() as f64 / f64::from(iterations)
    );

    let started = Instant::now();
    for _ in 0..iterations {
        telemetry.record_histogram(
            spec::HTTP_SERVER_REQUEST_DURATION,
            &[
                ("http.request.method", "GET"),
                ("http.route", "/health"),
                ("http.response.status_code", "200"),
            ],
            0.01,
        );
    }
    println!(
        "histogram record: {:.1} ns/observation",
        started.elapsed().as_nanos() as f64 / f64::from(iterations)
    );

    let started = Instant::now();
    for _ in 0..iterations {
        let mut span = telemetry.start_span("GET /health", SpanKind::Server);
        span.add_attribute("http.request.method", "GET");
        span.add_attribute("http.route", "/health");
        span.end(SpanStatus::Ok);
        let _ = telemetry.take_spans();
    }
    println!(
        "span start+attrs+end: {:.1} ns/span",
        started.elapsed().as_nanos() as f64 / f64::from(iterations)
    );

    let plain = Router::new().route("/health", get(|| async { "ok" }));
    let instrumented = Router::new()
        .route("/health", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn(
            sap_telemetry::axum_support::track_http_request,
        ));
    let requests = 20_000_u32;
    for (name, app) in [
        ("plain router", plain),
        ("instrumented router", instrumented),
    ] {
        let started = Instant::now();
        for _ in 0..requests {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/health")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
        }
        println!(
            "{name}: {:.1} ns/request",
            started.elapsed().as_nanos() as f64 / f64::from(requests)
        );
    }
}
