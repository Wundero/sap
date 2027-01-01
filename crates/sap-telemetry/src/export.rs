//! Optional OTLP/HTTP JSON export and protected Prometheus exposition.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::metrics::{
    AttributeValue, MetricPoint, MetricValue, SpanData, Telemetry, TelemetryConfig,
};
use crate::spec::MetricKind;

impl Telemetry {
    /// Starts optional exporter tasks when configured.
    ///
    /// Returns false when no exporter is configured or no Tokio runtime is active.
    pub fn start_exporters(&self) -> bool {
        let config = self.config().clone();
        if config.otlp_endpoint.is_none() && config.prometheus_bind.is_none() {
            return false;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            warn!("telemetry exporters require a Tokio runtime");
            return false;
        }
        if let Some(endpoint) = config.otlp_endpoint.clone() {
            let telemetry = self.clone();
            let timeout = config.otlp_timeout;
            let interval = config.export_interval;
            tokio::spawn(async move {
                run_otlp_exporter(telemetry, endpoint, timeout, interval).await;
            });
        }
        if let Some(bind) = config.prometheus_bind {
            let telemetry = self.clone();
            let token = config.prometheus_token.clone();
            tokio::spawn(async move {
                match tokio::net::TcpListener::bind(bind).await {
                    Ok(listener) => {
                        tracing::info!(%bind, "telemetry Prometheus listener started");
                        serve_prometheus(telemetry, listener, token).await;
                    }
                    Err(error) => {
                        warn!(%bind, %error, "telemetry Prometheus listener failed to bind")
                    }
                }
            });
        }
        true
    }

    /// Immediately drains spans and attempts one export cycle.
    pub async fn flush_exporters(&self) {
        let config = self.config().clone();
        let Some(endpoint) = config.otlp_endpoint.as_deref() else {
            return;
        };
        let client = match reqwest::Client::builder()
            .timeout(config.otlp_timeout)
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                debug!(%error, "failed to build OTLP HTTP client");
                return;
            }
        };
        if config.otlp_traces {
            let spans = self.take_spans();
            if !spans.is_empty() {
                let payload = traces_payload(self, &spans);
                post_otlp(&client, &signal_url(endpoint, "traces"), &payload).await;
            }
        }
        if config.otlp_metrics {
            let points = self.snapshot();
            if !points.is_empty() {
                let payload = metrics_payload(self, &points);
                post_otlp(&client, &signal_url(endpoint, "metrics"), &payload).await;
            }
        }
    }
}

async fn run_otlp_exporter(
    telemetry: Telemetry,
    endpoint: String,
    timeout: Duration,
    interval: Duration,
) {
    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(client) => client,
        Err(error) => {
            warn!(%error, "failed to build OTLP HTTP client; export disabled");
            return;
        }
    };
    let mut tick = tokio::time::interval(interval);
    tick.tick().await;
    loop {
        tick.tick().await;
        let config = telemetry.config();
        if config.otlp_traces {
            let spans = telemetry.take_spans();
            if !spans.is_empty() {
                let body = traces_payload(&telemetry, &spans);
                post_otlp(&client, &signal_url(&endpoint, "traces"), &body).await;
            }
        }
        if config.otlp_metrics {
            let points = telemetry.snapshot();
            if !points.is_empty() {
                let body = metrics_payload(&telemetry, &points);
                post_otlp(&client, &signal_url(&endpoint, "metrics"), &body).await;
            }
        }
    }
}

fn signal_url(base: &str, signal: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if let Some((root, _)) = trimmed.rsplit_once("/v1/")
        && (trimmed.ends_with("/v1/traces") || trimmed.ends_with("/v1/metrics"))
    {
        return format!("{root}/v1/{signal}");
    }
    format!("{trimmed}/v1/{signal}")
}

async fn post_otlp(client: &reqwest::Client, url: &str, body: &Value) {
    match client
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .json(body)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => debug!(%url, status = %response.status(), "OTLP export rejected"),
        Err(error) => debug!(%url, %error, "OTLP export failed"),
    }
}

fn resource_attributes(config: &TelemetryConfig) -> Vec<(String, AttributeValue)> {
    vec![
        (
            "service.name".into(),
            AttributeValue::String(config.service_name.clone()),
        ),
        (
            "service.version".into(),
            AttributeValue::String(config.service_version.clone()),
        ),
        (
            "service.instance.id".into(),
            AttributeValue::String(config.instance_id.clone()),
        ),
        (
            "service.namespace".into(),
            AttributeValue::String("sap".into()),
        ),
        (
            "deployment.environment.name".into(),
            AttributeValue::String(config.environment.clone()),
        ),
        (
            "telemetry.sdk.name".into(),
            AttributeValue::String("sap-telemetry".into()),
        ),
        (
            "telemetry.sdk.language".into(),
            AttributeValue::String("rust".into()),
        ),
    ]
}

fn otlp_attributes<'a>(
    attributes: impl IntoIterator<Item = (&'a str, &'a AttributeValue)>,
) -> Vec<Value> {
    attributes
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                AttributeValue::String(value) => json!({"stringValue": value}),
                AttributeValue::Int(value) => json!({"intValue": value.to_string()}),
                AttributeValue::Double(value) => json!({"doubleValue": value}),
                AttributeValue::Bool(value) => json!({"boolValue": value}),
            };
            json!({"key": key, "value": value})
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64
}

fn traces_payload(telemetry: &Telemetry, spans: &[SpanData]) -> Value {
    let resource = resource_attributes(telemetry.config());
    let resource_attrs = otlp_attributes(resource.iter().map(|(key, value)| (key.as_str(), value)));
    let spans: Vec<Value> = spans
        .iter()
        .map(|span| {
            let attributes: Vec<Value> = otlp_attributes(
                span.attributes
                    .iter()
                    .map(|(key, value)| (key.as_str(), value)),
            );
            let mut span_json = json!({
                "traceId": hex(&span.trace_id),
                "spanId": hex(&span.span_id),
                "name": span.name,
                "kind": span.kind.otlp_value(),
                "startTimeUnixNano": span.start_unix_ns.to_string(),
                "endTimeUnixNano": span.end_unix_ns.to_string(),
                "attributes": attributes,
                "status": {"code": span.status.otlp_code()},
            });
            if let Some(parent) = span.parent_span_id {
                span_json["parentSpanId"] = Value::String(hex(&parent));
            }
            if let Some(trace_state) = &span.trace_state {
                span_json["traceState"] = Value::String(trace_state.clone());
            }
            span_json
        })
        .collect();
    json!({
        "resourceSpans": [{
            "resource": {"attributes": resource_attrs},
            "scopeSpans": [{
                "scope": {
                    "name": "sap-telemetry",
                    "version": telemetry.config().service_version,
                },
                "spans": spans,
            }],
        }],
    })
}

fn metrics_payload(telemetry: &Telemetry, points: &[MetricPoint]) -> Value {
    let resource = resource_attributes(telemetry.config());
    let resource_attrs = otlp_attributes(resource.iter().map(|(key, value)| (key.as_str(), value)));
    let now = now_unix_ns().to_string();
    let start = telemetry.start_unix_ns().to_string();
    let metrics: Vec<Value> = points
        .iter()
        .map(|point| {
            let label_values: Vec<(String, AttributeValue)> = point
                .labels
                .iter()
                .map(|(key, value)| (key.clone(), AttributeValue::String(value.clone())))
                .collect();
            let attributes = otlp_attributes(
                label_values
                    .iter()
                    .map(|(key, value)| (key.as_str(), value)),
            );
            let mut metric = json!({
                "name": point.spec.name,
                "unit": point.spec.unit,
                "description": point.spec.description,
            });
            match &point.value {
                MetricValue::Counter(value) => {
                    metric["sum"] = json!({
                        "dataPoints": [{
                            "attributes": attributes,
                            "startTimeUnixNano": start,
                            "timeUnixNano": now,
                            "asDouble": value,
                        }],
                        "aggregationTemporality": 2,
                        "isMonotonic": true,
                    });
                }
                MetricValue::Updown(value) => {
                    metric["sum"] = json!({
                        "dataPoints": [{
                            "attributes": attributes,
                            "startTimeUnixNano": start,
                            "timeUnixNano": now,
                            "asDouble": value,
                        }],
                        "aggregationTemporality": 2,
                        "isMonotonic": false,
                    });
                }
                MetricValue::Gauge(value) => {
                    metric["gauge"] = json!({
                        "dataPoints": [{
                            "attributes": attributes,
                            "startTimeUnixNano": start,
                            "timeUnixNano": now,
                            "asDouble": value,
                        }],
                    });
                }
                MetricValue::Histogram {
                    count,
                    sum,
                    min,
                    max,
                    buckets,
                } => {
                    let bucket_counts: Vec<String> =
                        buckets.iter().map(ToString::to_string).collect();
                    let mut point_json = json!({
                        "attributes": attributes,
                        "startTimeUnixNano": start,
                        "timeUnixNano": now,
                        "count": count.to_string(),
                        "sum": sum,
                        "bucketCounts": bucket_counts,
                        "explicitBounds": point.spec.bounds,
                    });
                    if let Some(min) = min {
                        point_json["min"] = json!(min);
                    }
                    if let Some(max) = max {
                        point_json["max"] = json!(max);
                    }
                    metric["histogram"] = json!({
                        "dataPoints": [point_json],
                        "aggregationTemporality": 2,
                    });
                }
            }
            metric
        })
        .collect();
    json!({
        "resourceMetrics": [{
            "resource": {"attributes": resource_attrs},
            "scopeMetrics": [{
                "scope": {
                    "name": "sap-telemetry",
                    "version": telemetry.config().service_version,
                },
                "metrics": metrics,
            }],
        }],
    })
}

/// Renders Prometheus text exposition for the current metrics.
#[must_use]
pub fn render_prometheus(telemetry: &Telemetry) -> String {
    let mut points = telemetry.snapshot();
    points.sort_by(|left, right| {
        (left.spec.name, &left.labels).cmp(&(right.spec.name, &right.labels))
    });
    let config = telemetry.config();
    let mut output = String::new();
    output.push_str("# HELP sap_build_info Service and version information.\n");
    output.push_str("# TYPE sap_build_info gauge\n");
    output.push_str(&format!(
        "sap_build_info{{service=\"{}\",version=\"{}\",instance=\"{}\"}} 1\n",
        escape_label(&config.service_name),
        escape_label(&config.service_version),
        escape_label(&config.instance_id),
    ));
    let mut previous_metric = "";
    for point in &points {
        if previous_metric != point.spec.name {
            output.push_str(&format!(
                "# HELP {} {}\n",
                prometheus_name(point.spec.name),
                point.spec.description
            ));
            output.push_str(&format!(
                "# TYPE {} {}\n",
                prometheus_name(point.spec.name),
                prometheus_type(point.spec.kind)
            ));
            previous_metric = point.spec.name;
        }
        let labels = prometheus_labels(&point.labels);
        let name = prometheus_name(point.spec.name);
        match &point.value {
            MetricValue::Counter(value)
            | MetricValue::Updown(value)
            | MetricValue::Gauge(value) => {
                output.push_str(&format!("{name}{labels} {}\n", format_number(*value)));
            }
            MetricValue::Histogram {
                count,
                sum,
                buckets,
                ..
            } => {
                let mut cumulative = 0_u64;
                for (index, bound) in point.spec.bounds.iter().enumerate() {
                    cumulative =
                        cumulative.saturating_add(buckets.get(index).copied().unwrap_or(0));
                    let bucket_labels = add_label(&point.labels, "le", &format_number(*bound));
                    output.push_str(&format!("{name}_bucket{bucket_labels} {cumulative}\n"));
                }
                cumulative = cumulative.saturating_add(buckets.last().copied().unwrap_or(0));
                let inf_labels = add_label(&point.labels, "le", "+Inf");
                output.push_str(&format!("{name}_bucket{inf_labels} {cumulative}\n"));
                output.push_str(&format!("{name}_sum{labels} {}\n", format_number(*sum)));
                output.push_str(&format!("{name}_count{labels} {count}\n"));
            }
        }
    }
    output
}

fn prometheus_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == ':' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

const fn prometheus_type(kind: MetricKind) -> &'static str {
    match kind {
        MetricKind::Counter => "counter",
        MetricKind::UpdownCounter | MetricKind::Gauge => "gauge",
        MetricKind::Histogram => "histogram",
    }
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn prometheus_labels(labels: &std::collections::BTreeMap<String, String>) -> String {
    if labels.is_empty() {
        return String::new();
    }
    let pairs: Vec<String> = labels
        .iter()
        .map(|(key, value)| format!("{}=\"{}\"", prometheus_name(key), escape_label(value)))
        .collect();
    format!("{{{}}}", pairs.join(","))
}

fn add_label(
    labels: &std::collections::BTreeMap<String, String>,
    key: &str,
    value: &str,
) -> String {
    let mut owned: Vec<(String, String)> = labels
        .iter()
        .map(|(key, value)| (prometheus_name(key), escape_label(value)))
        .collect();
    owned.push((prometheus_name(key), escape_label(value)));
    let pairs: Vec<String> = owned
        .into_iter()
        .map(|(key, value)| format!("{key}=\"{value}\""))
        .collect();
    format!("{{{}}}", pairs.join(","))
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        let formatted = format!("{value:.12}");
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

async fn serve_prometheus(
    telemetry: Telemetry,
    listener: tokio::net::TcpListener,
    token: Option<String>,
) {
    let app = Router::new()
        .route("/metrics", get(prometheus_handler))
        .with_state(PrometheusState { telemetry, token });
    if let Err(error) = axum::serve(listener, app).await {
        debug!(%error, "Prometheus listener stopped");
    }
}

#[derive(Clone)]
struct PrometheusState {
    telemetry: Telemetry,
    token: Option<String>,
}

async fn prometheus_handler(State(state): State<PrometheusState>, headers: HeaderMap) -> Response {
    if let Some(expected) = &state.token {
        let provided = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        if provided != Some(expected.as_str()) {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
                "unauthorized",
            )
                .into_response();
        }
    }
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        render_prometheus(&state.telemetry),
    )
        .into_response()
}

/// Starts an isolated Prometheus listener on an already-bound socket.
pub async fn serve_prometheus_listener(
    telemetry: Telemetry,
    listener: tokio::net::TcpListener,
    token: Option<String>,
) {
    serve_prometheus(telemetry, listener, token).await;
}

/// Returns a bound address for a Prometheus test listener.
pub fn prometheus_bind_addr(config: &TelemetryConfig) -> Option<SocketAddr> {
    config.prometheus_bind
}
