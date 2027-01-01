//! Axum HTTP middleware emitting standard HTTP server metrics and trace spans.

use std::time::Instant;

use axum::extract::{MatchedPath, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;

use crate::context::TraceContext;
use crate::metrics::{SpanKind, SpanStatus, global};
use crate::spec::{
    HTTP_SERVER_ACTIVE_REQUESTS, HTTP_SERVER_REQUEST_DURATION, SAP_API_ERRORS, SAP_API_REQUESTS,
};

/// Instruments an HTTP request with a server span, trace propagation and metrics.
pub async fn track_http_request(request: Request, next: Next) -> Response {
    let telemetry = global();
    let parent = TraceContext::from_headers(
        request
            .headers()
            .get("traceparent")
            .and_then(|value| value.to_str().ok()),
        request
            .headers()
            .get("tracestate")
            .and_then(|value| value.to_str().ok()),
    );
    let method = request.method().as_str().to_owned();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "unmatched".to_owned(), |path| path.as_str().to_owned());
    let mut span = telemetry.start_span_with_parent(
        parent.as_ref(),
        &format!("{method} {route}"),
        SpanKind::Server,
    );
    span.add_attribute("http.request.method", method.clone());
    span.add_attribute("http.route", route.clone());
    let active_labels = [
        ("http.request.method", method.as_str()),
        ("http.route", route.as_str()),
    ];
    telemetry.record_updown(HTTP_SERVER_ACTIVE_REQUESTS, &active_labels, 1);
    let started = Instant::now();
    let context = span.context();
    let response = crate::context::with_trace_context(context, next.run(request)).await;
    let duration = started.elapsed();
    let status = response.status();
    telemetry.record_updown(HTTP_SERVER_ACTIVE_REQUESTS, &active_labels, -1);
    let status_code = status.as_u16().to_string();
    let request_labels = [
        ("http.request.method", method.as_str()),
        ("http.route", route.as_str()),
        ("http.response.status_code", status_code.as_str()),
    ];
    telemetry.record_duration(HTTP_SERVER_REQUEST_DURATION, &request_labels, duration);
    telemetry.increment_counter(SAP_API_REQUESTS, &request_labels);
    if status.is_client_error() || status.is_server_error() {
        telemetry.increment_counter(SAP_API_ERRORS, &request_labels);
    }
    span.add_attribute("http.response.status_code", i64::from(status.as_u16()));
    if status.is_server_error() {
        span.add_attribute("error.type", "server_error");
        span.end(SpanStatus::Error);
    } else {
        span.end(SpanStatus::Ok);
    }
    response
}

/// Returns whether a status code represents an HTTP error.
#[must_use]
pub fn is_error_status(status: StatusCode) -> bool {
    status.is_client_error() || status.is_server_error()
}

use crate::usage::{MODEL_USAGE_CONTRACT_HEADER, MODEL_USAGE_CONTRACT_VERSION};

/// Adds the model usage contract version header to every response.
pub async fn add_usage_contract_header(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    if let Ok(value) = axum::http::HeaderValue::from_str(&MODEL_USAGE_CONTRACT_VERSION.to_string())
    {
        response
            .headers_mut()
            .insert(MODEL_USAGE_CONTRACT_HEADER, value);
    }
    response
}
