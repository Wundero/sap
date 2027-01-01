//! In-memory metrics, minute summaries and trace spans.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::context::{TraceContext, current_trace_context};
use crate::measurement::{MeasurementEvent, MeasurementSink};
use crate::spec::{
    MetricKind, MetricSpec, SENSITIVE_ATTRIBUTES, metric_spec, sensitive_attribute_key,
    validate_metric_labels,
};

/// Maximum spans retained in memory before the oldest are dropped.
const MAX_BUFFERED_SPANS: usize = 4096;
/// Maximum completed minutes retained per series while waiting for the persister.
const MAX_COMPLETED_MINUTES: usize = 180;

/// Runtime telemetry configuration.
#[derive(Debug, Clone)]
pub struct TelemetryConfig {
    /// Logical service name used in resource attributes.
    pub service_name: String,
    /// Service role (`api`, `worker`, `api+worker`, or `model`).
    pub service_role: String,
    /// Service version used in resource attributes.
    pub service_version: String,
    /// Unique process instance identifier used as replica identity.
    pub instance_id: String,
    /// Deployment environment name used in resource attributes.
    pub environment: String,
    /// Optional OTLP/HTTP base endpoint; exporters are off when unset.
    pub otlp_endpoint: Option<String>,
    /// Whether traces are exported to OTLP.
    pub otlp_traces: bool,
    /// Whether metrics are exported to OTLP.
    pub otlp_metrics: bool,
    /// Per-request exporter timeout.
    pub otlp_timeout: Duration,
    /// Interval between exporter and summary flush attempts.
    pub export_interval: Duration,
    /// Optional separate Prometheus listener; off when unset.
    pub prometheus_bind: Option<SocketAddr>,
    /// Optional bearer token required by the Prometheus listener.
    pub prometheus_token: Option<String>,
}

impl TelemetryConfig {
    /// Creates a configuration with exporters disabled.
    #[must_use]
    pub fn new(service_name: impl Into<String>, service_role: impl Into<String>) -> Self {
        let service_name = service_name.into();
        let instance_id = format!("{service_name}-{}", std::process::id());
        Self {
            service_name,
            service_role: service_role.into(),
            service_version: env!("CARGO_PKG_VERSION").to_owned(),
            instance_id,
            environment: "default".into(),
            otlp_endpoint: None,
            otlp_traces: false,
            otlp_metrics: false,
            otlp_timeout: Duration::from_secs(3),
            export_interval: Duration::from_secs(15),
            prometheus_bind: None,
            prometheus_token: None,
        }
    }

    /// Builds configuration from environment variables shared with Python services.
    #[must_use]
    pub fn from_env(service_name: &str, service_role: &str) -> Self {
        let mut config = Self::new(service_name, service_role);
        if let Ok(value) = std::env::var("SAP_SERVICE_VERSION")
            && !value.trim().is_empty()
        {
            config.service_version = value;
        }
        if let Ok(value) = std::env::var("SAP_SERVICE_INSTANCE_ID")
            && !value.trim().is_empty()
        {
            config.instance_id = value;
        } else if let Ok(value) = std::env::var("HOSTNAME")
            && !value.trim().is_empty()
        {
            config.instance_id = format!("{value}-{}", std::process::id());
        }
        if let Ok(value) = std::env::var("SAP_DEPLOYMENT_ENVIRONMENT")
            && !value.trim().is_empty()
        {
            config.environment = value;
        }
        config.otlp_endpoint = std::env::var("SAP_OTEL_EXPORTER_OTLP_ENDPOINT")
            .ok()
            .or_else(|| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok())
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if config.otlp_endpoint.is_some() {
            config.otlp_traces = env_bool("SAP_OTEL_TRACES").unwrap_or(true);
            config.otlp_metrics = env_bool("SAP_OTEL_METRICS").unwrap_or(true);
        }
        if let Some(timeout_ms) = env_parse::<u64>("SAP_OTEL_EXPORT_TIMEOUT_MS") {
            config.otlp_timeout = Duration::from_millis(timeout_ms.max(1));
        }
        if let Some(interval_ms) = env_parse::<u64>("SAP_OTEL_EXPORT_INTERVAL_MS") {
            config.export_interval = Duration::from_millis(interval_ms.max(100));
        }
        config.prometheus_bind = std::env::var("SAP_TELEMETRY_PROMETHEUS_BIND")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .and_then(|value| match value.parse::<SocketAddr>() {
                Ok(address) => Some(address),
                Err(error) => {
                    debug!(%value, %error, "ignoring invalid SAP_TELEMETRY_PROMETHEUS_BIND");
                    None
                }
            });
        config.prometheus_token = std::env::var("SAP_TELEMETRY_PROMETHEUS_TOKEN")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        config
    }
}

fn env_bool(name: &str) -> Option<bool> {
    let value = std::env::var(name).ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// One minute aggregate persisted for durable performance reporting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MinuteSummary {
    /// Unix minute bucket (seconds divided by 60).
    pub minute: i64,
    /// Unique process instance identifier.
    pub replica_id: String,
    /// Logical service name.
    pub service_name: String,
    /// Service role.
    pub service_role: String,
    /// Metric name.
    pub metric: String,
    /// Metric unit.
    pub unit: String,
    /// Instrument kind.
    pub kind: MetricKind,
    /// Labels in canonical order.
    pub labels: BTreeMap<String, String>,
    /// Canonical label key used for idempotent replica-local upserts.
    pub labels_key: String,
    /// Number of observations in the minute.
    pub count: u64,
    /// Sum of observed values.
    pub sum: f64,
    /// Minimum observed value.
    pub min: Option<f64>,
    /// Maximum observed value.
    pub max: Option<f64>,
    /// Histogram bucket bounds.
    pub bucket_bounds: Vec<f64>,
    /// Non-cumulative histogram bucket counts.
    pub bucket_counts: Vec<u64>,
}

#[derive(Debug, Clone, Default)]
struct Aggregate {
    count: u64,
    sum: f64,
    min: Option<f64>,
    max: Option<f64>,
    last: Option<f64>,
    buckets: Vec<u64>,
}

impl Aggregate {
    fn observe(&mut self, kind: MetricKind, value: f64, bounds_len: usize) {
        self.count = self.count.saturating_add(1);
        self.sum += value;
        self.min = Some(self.min.map_or(value, |current| current.min(value)));
        self.max = Some(self.max.map_or(value, |current| current.max(value)));
        self.last = Some(value);
        if kind == MetricKind::Histogram {
            if self.buckets.len() != bounds_len + 1 {
                self.buckets.resize(bounds_len + 1, 0);
            }
            // Bounds are looked up by the caller through the stored index.
            self.buckets[0] = self.buckets[0].saturating_add(1);
        }
    }

    fn observe_histogram(&mut self, value: f64, bounds: &[f64]) {
        self.count = self.count.saturating_add(1);
        self.sum += value;
        self.min = Some(self.min.map_or(value, |current| current.min(value)));
        self.max = Some(self.max.map_or(value, |current| current.max(value)));
        self.last = Some(value);
        if self.buckets.len() != bounds.len() + 1 {
            self.buckets.resize(bounds.len() + 1, 0);
        }
        let index = bounds
            .iter()
            .position(|bound| value <= *bound)
            .unwrap_or(bounds.len());
        self.buckets[index] = self.buckets[index].saturating_add(1);
    }
}

#[derive(Debug)]
struct Series {
    spec: &'static MetricSpec,
    labels: BTreeMap<String, String>,
    labels_key: String,
    current: Aggregate,
    minute: i64,
    minute_agg: Aggregate,
    completed: VecDeque<(i64, Aggregate)>,
}

#[derive(Debug, Default)]
struct Registry {
    series: BTreeMap<(String, String), Series>,
}

impl Registry {
    fn observe(
        &mut self,
        name: &str,
        labels: &BTreeMap<String, String>,
        value: f64,
        bounds: &'static [f64],
        kind: MetricKind,
        minute: i64,
    ) {
        let labels_key = serde_json::to_string(labels).unwrap_or_default();
        let key = (name.to_owned(), labels_key.clone());
        let spec = metric_spec(name).expect("metric spec validated by caller");
        let series = self.series.entry(key).or_insert_with(|| Series {
            spec,
            labels: labels.clone(),
            labels_key,
            current: Aggregate::default(),
            minute,
            minute_agg: Aggregate::default(),
            completed: VecDeque::new(),
        });
        if series.minute != minute {
            if series.minute_agg.count > 0 {
                series
                    .completed
                    .push_back((series.minute, std::mem::take(&mut series.minute_agg)));
                while series.completed.len() > MAX_COMPLETED_MINUTES {
                    series.completed.pop_front();
                }
            }
            series.minute = minute;
            series.minute_agg = Aggregate::default();
        }
        if kind == MetricKind::Histogram {
            series.current.observe_histogram(value, bounds);
            series.minute_agg.observe_histogram(value, bounds);
        } else {
            series.current.observe(kind, value, 0);
            series.minute_agg.observe(kind, value, 0);
        }
    }

    fn snapshot(&self) -> Vec<MetricPoint> {
        self.series
            .values()
            .map(|series| {
                let value = match series.spec.kind {
                    MetricKind::Counter => MetricValue::Counter(series.current.sum),
                    MetricKind::UpdownCounter => MetricValue::Updown(series.current.sum),
                    MetricKind::Gauge => MetricValue::Gauge(series.current.last.unwrap_or(0.0)),
                    MetricKind::Histogram => MetricValue::Histogram {
                        count: series.current.count,
                        sum: series.current.sum,
                        min: series.current.min,
                        max: series.current.max,
                        buckets: series.current.buckets.clone(),
                    },
                };
                MetricPoint {
                    spec: series.spec,
                    labels: series.labels.clone(),
                    value,
                }
            })
            .collect()
    }
}

/// A snapshot metric value for export.
#[derive(Debug, Clone)]
pub enum MetricValue {
    /// Monotonic cumulative counter value.
    Counter(f64),
    /// Non-monotonic cumulative sum value.
    Updown(f64),
    /// Last gauge value.
    Gauge(f64),
    /// Cumulative histogram state.
    Histogram {
        /// Observation count.
        count: u64,
        /// Sum of observations.
        sum: f64,
        /// Minimum observation.
        min: Option<f64>,
        /// Maximum observation.
        max: Option<f64>,
        /// Non-cumulative bucket counts.
        buckets: Vec<u64>,
    },
}

/// One current metric point for Prometheus or OTLP export.
#[derive(Debug, Clone)]
pub struct MetricPoint {
    /// Static metric specification.
    pub spec: &'static MetricSpec,
    /// Labels in canonical order.
    pub labels: BTreeMap<String, String>,
    /// Current value.
    pub value: MetricValue,
}

/// Typed span attribute value.
#[derive(Debug, Clone, PartialEq)]
pub enum AttributeValue {
    /// UTF-8 string.
    String(String),
    /// Signed integer.
    Int(i64),
    /// Floating-point value.
    Double(f64),
    /// Boolean value.
    Bool(bool),
}

impl From<&str> for AttributeValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for AttributeValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<i64> for AttributeValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<i32> for AttributeValue {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<u32> for AttributeValue {
    fn from(value: u32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<bool> for AttributeValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<f64> for AttributeValue {
    fn from(value: f64) -> Self {
        Self::Double(value)
    }
}

/// Span kind matching OTLP span kind values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    /// Internal operation.
    Internal,
    /// Server request span.
    Server,
    /// Outbound client span.
    Client,
    /// Producer span.
    Producer,
    /// Consumer span.
    Consumer,
}

impl SpanKind {
    /// OTLP JSON enum value.
    #[must_use]
    pub const fn otlp_value(self) -> u8 {
        match self {
            Self::Internal => 1,
            Self::Server => 2,
            Self::Client => 3,
            Self::Producer => 4,
            Self::Consumer => 5,
        }
    }
}

/// Span completion status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanStatus {
    /// Unset status.
    Unset,
    /// Successful span.
    Ok,
    /// Failed span.
    Error,
}

impl SpanStatus {
    /// OTLP JSON status code.
    #[must_use]
    pub const fn otlp_code(self) -> u8 {
        match self {
            Self::Unset => 0,
            Self::Ok => 1,
            Self::Error => 2,
        }
    }
}

/// Finished span ready for OTLP export.
#[derive(Debug, Clone)]
pub struct SpanData {
    /// Trace identifier.
    pub trace_id: [u8; 16],
    /// Span identifier.
    pub span_id: [u8; 8],
    /// Parent span identifier when this is a child span.
    pub parent_span_id: Option<[u8; 8]>,
    /// Optional trace state.
    pub trace_state: Option<String>,
    /// Span name.
    pub name: String,
    /// Span kind.
    pub kind: SpanKind,
    /// Start time in Unix nanoseconds.
    pub start_unix_ns: u64,
    /// End time in Unix nanoseconds.
    pub end_unix_ns: u64,
    /// Sanitized attributes.
    pub attributes: Vec<(String, AttributeValue)>,
    /// Completion status.
    pub status: SpanStatus,
}

/// Active span whose Drop records an unset completion.
pub struct Span {
    telemetry: Telemetry,
    data: SpanData,
    trace_flags: u8,
    started: Instant,
    ended: bool,
}

impl Span {
    /// Returns this span's trace context for propagation.
    #[must_use]
    pub fn context(&self) -> TraceContext {
        TraceContext {
            trace_id: self.data.trace_id,
            span_id: self.data.span_id,
            trace_flags: self.trace_flags,
            trace_state: self.data.trace_state.clone(),
        }
    }

    /// Adds an attribute if it is not sensitive.
    pub fn add_attribute(&mut self, key: &str, value: impl Into<AttributeValue>) {
        if sensitive_attribute_key(key)
            || SENSITIVE_ATTRIBUTES.contains(&key.to_ascii_lowercase().as_str())
        {
            return;
        }
        self.data.attributes.push((key.to_owned(), value.into()));
    }

    /// Builder-style attribute addition.
    #[must_use]
    pub fn with_attribute(mut self, key: &str, value: impl Into<AttributeValue>) -> Self {
        self.add_attribute(key, value);
        self
    }

    /// Marks the span status before completion.
    pub fn set_status(&mut self, status: SpanStatus) {
        self.data.status = status;
    }

    /// Ends the span and records it for export.
    pub fn end(mut self, status: SpanStatus) {
        self.finish(status);
    }

    fn finish(&mut self, status: SpanStatus) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.data.status = status;
        let elapsed = self.started.elapsed().as_nanos();
        self.data.end_unix_ns = self
            .data
            .start_unix_ns
            .saturating_add(u64::try_from(elapsed).unwrap_or(u64::MAX));
        let mut spans = self
            .telemetry
            .inner
            .spans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if spans.len() >= MAX_BUFFERED_SPANS {
            spans.pop_front();
        }
        spans.push_back(self.data.clone());
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.finish(self.data.status);
    }
}

struct Inner {
    config: TelemetryConfig,
    registry: Mutex<Registry>,
    spans: Mutex<VecDeque<SpanData>>,
    measurement_sink: Mutex<Option<std::sync::Arc<dyn MeasurementSink>>>,
    start_unix_ns: u64,
}

/// Telemetry recorder and exporter handle.
#[derive(Clone)]
pub struct Telemetry {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Telemetry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Telemetry")
            .field("service_name", &self.inner.config.service_name)
            .field("instance_id", &self.inner.config.instance_id)
            .finish()
    }
}

static GLOBAL: OnceLock<Telemetry> = OnceLock::new();

/// Installs the process-global telemetry handle or returns the existing one.
pub fn install_global(config: TelemetryConfig) -> Telemetry {
    GLOBAL.get_or_init(|| Telemetry::new(config)).clone()
}

/// Returns the process-global telemetry handle, creating a default when unset.
pub fn global() -> Telemetry {
    GLOBAL
        .get_or_init(|| Telemetry::new(TelemetryConfig::new("sap-process", "unknown")))
        .clone()
}

/// Returns the installed telemetry handle without creating one.
#[must_use]
pub fn try_global() -> Option<Telemetry> {
    GLOBAL.get().cloned()
}

impl Telemetry {
    /// Creates a telemetry instance with exporters disabled.
    #[must_use]
    pub fn new(config: TelemetryConfig) -> Self {
        let start_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        Self {
            inner: Arc::new(Inner {
                config,
                registry: Mutex::new(Registry::default()),
                spans: Mutex::new(VecDeque::new()),
                measurement_sink: Mutex::new(None),
                start_unix_ns,
            }),
        }
    }

    /// Returns the active configuration.
    #[must_use]
    pub fn config(&self) -> &TelemetryConfig {
        &self.inner.config
    }

    /// Process start time in Unix nanoseconds.
    #[must_use]
    pub fn start_unix_ns(&self) -> u64 {
        self.inner.start_unix_ns
    }

    /// Logical service name used in resource attributes.
    #[must_use]
    pub fn service_name(&self) -> &str {
        &self.inner.config.service_name
    }

    /// Service role used in resource attributes.
    #[must_use]
    pub fn service_role(&self) -> &str {
        &self.inner.config.service_role
    }

    fn observe(&self, name: &str, labels: &[(&str, &str)], value: f64, kind: MetricKind) {
        if !value.is_finite() {
            return;
        }
        let Some(spec) = metric_spec(name) else {
            debug!(metric = name, "ignoring unknown metric");
            return;
        };
        if spec.kind != kind {
            debug!(metric = name, "ignoring metric recorded with wrong kind");
            return;
        }
        if let Err(error) = validate_metric_labels(name, labels) {
            debug!(metric = name, %error, "dropping metric with invalid labels");
            return;
        }
        let labels: BTreeMap<String, String> = labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .filter(|(key, _)| !crate::spec::disallowed_label_key(key))
            .collect();
        let minute = unix_minute();
        let mut registry = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.observe(name, &labels, value, spec.bounds, kind, minute);
    }

    /// Records a counter increment.
    pub fn record_counter(&self, name: &str, labels: &[(&str, &str)], value: u64) {
        self.record_counter_value(name, labels, value as f64);
    }

    /// Records a fractional counter increment.
    pub fn record_counter_value(&self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.observe(name, labels, value, MetricKind::Counter);
    }

    /// Increments a counter by one.
    pub fn increment_counter(&self, name: &str, labels: &[(&str, &str)]) {
        self.record_counter(name, labels, 1);
    }

    /// Records a non-monotonic sum delta.
    pub fn record_updown(&self, name: &str, labels: &[(&str, &str)], delta: i64) {
        self.observe(name, labels, delta as f64, MetricKind::UpdownCounter);
    }

    /// Records a gauge value.
    pub fn record_gauge(&self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.observe(name, labels, value, MetricKind::Gauge);
    }

    /// Records a histogram observation.
    pub fn record_histogram(&self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.observe(name, labels, value, MetricKind::Histogram);
    }

    /// Records duration seconds as a histogram.
    pub fn record_duration(&self, name: &str, labels: &[(&str, &str)], duration: Duration) {
        self.record_histogram(name, labels, duration.as_secs_f64());
    }

    /// Returns a snapshot of current metric values.
    #[must_use]
    pub fn snapshot(&self) -> Vec<MetricPoint> {
        self.inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Starts a span using the current task trace context as parent.
    #[must_use]
    pub fn start_span(&self, name: &str, kind: SpanKind) -> Span {
        let parent = current_trace_context();
        self.start_span_with_parent(parent.as_ref(), name, kind)
    }

    /// Starts a span with an explicit parent context.
    #[must_use]
    pub fn start_span_with_parent(
        &self,
        parent: Option<&TraceContext>,
        name: &str,
        kind: SpanKind,
    ) -> Span {
        let (trace_id, parent_span_id, trace_flags, trace_state) = match parent {
            Some(parent) => (
                parent.trace_id,
                Some(parent.span_id),
                parent.trace_flags,
                parent.trace_state.clone(),
            ),
            None => {
                let root = TraceContext::new_root();
                (root.trace_id, None, root.trace_flags, root.trace_state)
            }
        };
        let span_id = TraceContext::new_root().span_id;
        let start_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        Span {
            telemetry: self.clone(),
            trace_flags,
            data: SpanData {
                trace_id,
                span_id,
                parent_span_id,
                trace_state,
                name: name.to_owned(),
                kind,
                start_unix_ns,
                end_unix_ns: start_unix_ns,
                attributes: Vec::new(),
                status: SpanStatus::Unset,
            },
            started: Instant::now(),
            ended: false,
        }
    }

    /// Registers the measurement sink used by the future usage-ledger slice.
    pub fn set_measurement_sink(&self, sink: std::sync::Arc<dyn MeasurementSink>) {
        *self
            .inner
            .measurement_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
    }

    /// Emits a measurement event to the configured sink, if any.
    ///
    /// Sink failures are logged and never fail or block the caller's request path.
    pub fn emit_measurement(&self, event: &MeasurementEvent) {
        let sink = self
            .inner
            .measurement_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink
            && let Err(error) = sink.record(event)
        {
            debug!(%error, "measurement sink rejected event");
        }
    }

    /// Drains buffered finished spans for export or tests.
    pub fn take_spans(&self) -> Vec<SpanData> {
        let mut spans = self
            .inner
            .spans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        spans.drain(..).collect()
    }

    /// Drains completed minute summaries and snapshots the current minute.
    ///
    /// Rows are keyed by replica, minute, metric and labels so retries overwrite
    /// the same values instead of double counting.
    #[must_use]
    pub fn take_minute_summaries(&self) -> Vec<MinuteSummary> {
        let now_minute = unix_minute();
        let mut registry = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = &self.inner.config;
        let mut rows = Vec::new();
        for series in registry.series.values_mut() {
            if series.minute < now_minute && series.minute_agg.count > 0 {
                let minute = series.minute;
                let aggregate = std::mem::take(&mut series.minute_agg);
                series.completed.push_back((minute, aggregate));
                series.minute = now_minute;
            }
            if series.minute_agg.count > 0 && series.minute == now_minute {
                rows.push(summary_row(
                    config,
                    series,
                    series.minute,
                    &series.minute_agg,
                ));
            }
            let completed = std::mem::take(&mut series.completed);
            for (minute, aggregate) in completed {
                rows.push(summary_row(config, series, minute, &aggregate));
            }
        }
        rows
    }

    /// Removes all buffered data; used only by isolated tests.
    #[doc(hidden)]
    pub fn reset_for_tests(&self) {
        self.inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .series
            .clear();
        self.inner
            .spans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

fn summary_row(
    config: &TelemetryConfig,
    series: &Series,
    minute: i64,
    aggregate: &Aggregate,
) -> MinuteSummary {
    MinuteSummary {
        minute,
        replica_id: config.instance_id.clone(),
        service_name: config.service_name.clone(),
        service_role: config.service_role.clone(),
        metric: series.spec.name.to_owned(),
        unit: series.spec.unit.to_owned(),
        kind: series.spec.kind,
        labels: series.labels.clone(),
        labels_key: series.labels_key.clone(),
        count: aggregate.count,
        sum: aggregate.sum,
        min: aggregate.min,
        max: aggregate.max,
        bucket_bounds: series.spec.bounds.to_vec(),
        bucket_counts: aggregate.buckets.clone(),
    }
}

fn unix_minute() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(seconds / 60).unwrap_or(i64::MAX)
}

/// Starts an internal span on the global telemetry handle.
#[must_use]
pub fn start_span(name: &str, kind: SpanKind) -> Span {
    global().start_span(name, kind)
}

/// Starts a span with an explicit parent on the global telemetry handle.
#[must_use]
pub fn start_span_with_parent(parent: Option<&TraceContext>, name: &str, kind: SpanKind) -> Span {
    global().start_span_with_parent(parent, name, kind)
}

/// Records a metric on the global telemetry handle.
pub fn record_histogram(name: &str, labels: &[(&str, &str)], value: f64) {
    global().record_histogram(name, labels, value);
}

/// Records a counter on the global telemetry handle.
pub fn record_counter(name: &str, labels: &[(&str, &str)], value: u64) {
    global().record_counter(name, labels, value);
}

/// Records a fractional counter increment on the global telemetry handle.
pub fn record_counter_value(name: &str, labels: &[(&str, &str)], value: f64) {
    global().record_counter_value(name, labels, value);
}

/// Increments a counter on the global telemetry handle.
pub fn increment_counter(name: &str, labels: &[(&str, &str)]) {
    global().increment_counter(name, labels);
}

/// Records a gauge on the global telemetry handle.
pub fn record_gauge(name: &str, labels: &[(&str, &str)], value: f64) {
    global().record_gauge(name, labels, value);
}

/// Records an up/down counter delta on the global telemetry handle.
pub fn record_updown(name: &str, labels: &[(&str, &str)], delta: i64) {
    global().record_updown(name, labels, delta);
}

/// Records a duration histogram on the global telemetry handle.
pub fn record_duration(name: &str, labels: &[(&str, &str)], duration: Duration) {
    global().record_duration(name, labels, duration);
}

/// Emits a measurement event on the global telemetry handle.
pub fn emit_measurement(event: &MeasurementEvent) {
    global().emit_measurement(event);
}

/// Guard that increments an up/down gauge on creation and decrements on drop.
pub struct GaugeGuard {
    name: &'static str,
    labels: Vec<(String, String)>,
    telemetry: Telemetry,
}

impl GaugeGuard {
    /// Creates a gauge guard and increments the gauge.
    #[must_use]
    pub fn increment(telemetry: Telemetry, name: &'static str, labels: &[(&str, &str)]) -> Self {
        let labels: Vec<(String, String)> = labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let borrowed: Vec<(&str, &str)> = labels
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        telemetry.record_updown(name, &borrowed, 1);
        Self {
            name,
            labels,
            telemetry,
        }
    }
}

impl Drop for GaugeGuard {
    fn drop(&mut self) {
        let borrowed: Vec<(&str, &str)> = self
            .labels
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        self.telemetry.record_updown(self.name, &borrowed, -1);
    }
}

/// Returns whether a configuration has any exporter enabled.
#[must_use]
pub fn exporters_enabled(config: &TelemetryConfig) -> bool {
    config.otlp_endpoint.is_some() || config.prometheus_bind.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{
        DB_CLIENT_OPERATION_DURATION, HTTP_SERVER_REQUEST_DURATION, SAP_JOBS_COMPLETED,
        SENSITIVE_ATTRIBUTES,
    };

    #[test]
    fn records_counters_gauges_and_histograms_without_sensitive_labels() {
        let telemetry = Telemetry::new(TelemetryConfig::new("test", "api"));
        telemetry.record_counter(
            SAP_JOBS_COMPLETED,
            &[("queue", "default"), ("work_kind", "transcribe")],
            2,
        );
        telemetry.record_counter(
            SAP_JOBS_COMPLETED,
            &[("queue", "default"), ("work_kind", "transcribe")],
            3,
        );
        telemetry.record_histogram(
            HTTP_SERVER_REQUEST_DURATION,
            &[
                ("http.request.method", "GET"),
                ("http.route", "/health"),
                ("http.response.status_code", "200"),
            ],
            0.25,
        );
        telemetry.record_histogram(
            HTTP_SERVER_REQUEST_DURATION,
            &[
                ("http.request.method", "GET"),
                ("http.route", "/health"),
                ("http.response.status_code", "200"),
            ],
            0.75,
        );
        // Disallowed labels are dropped and the observation is ignored rather than leaking.
        telemetry.record_counter(
            SAP_JOBS_COMPLETED,
            &[("queue", "default"), ("tenant_id", "secret")],
            100,
        );

        let snapshot = telemetry.snapshot();
        let completed = snapshot
            .iter()
            .find(|point| point.spec.name == SAP_JOBS_COMPLETED)
            .unwrap();
        assert_eq!(completed.labels.len(), 2);
        assert!(matches!(completed.value, MetricValue::Counter(value) if value == 5.0));
        let request = snapshot
            .iter()
            .find(|point| point.spec.name == HTTP_SERVER_REQUEST_DURATION)
            .unwrap();
        assert!(matches!(
            &request.value,
            MetricValue::Histogram { count: 2, sum, buckets, .. }
                if (*sum - 1.0).abs() < 1e-9
                    && buckets.iter().sum::<u64>() == 2
        ));
    }

    #[test]
    fn minute_summaries_keep_combinable_histogram_buckets() {
        let telemetry = Telemetry::new(TelemetryConfig {
            instance_id: "replica-a".into(),
            ..TelemetryConfig::new("sap-server", "api")
        });
        let labels = [
            ("http.request.method", "POST"),
            ("http.route", "/v1/jobs"),
            ("http.response.status_code", "200"),
        ];
        telemetry.record_histogram(HTTP_SERVER_REQUEST_DURATION, &labels, 0.02);
        telemetry.record_histogram(HTTP_SERVER_REQUEST_DURATION, &labels, 0.4);
        telemetry.record_histogram(
            DB_CLIENT_OPERATION_DURATION,
            &[
                ("db.system", "postgresql"),
                ("db.operation.name", "claim"),
                ("status", "ok"),
            ],
            0.01,
        );
        let summaries = telemetry.take_minute_summaries();
        let http = summaries
            .iter()
            .find(|row| row.metric == HTTP_SERVER_REQUEST_DURATION)
            .unwrap();
        assert_eq!(http.replica_id, "replica-a");
        assert_eq!(http.count, 2);
        assert!((http.sum - 0.42).abs() < 1e-9);
        assert_eq!(http.bucket_counts.iter().sum::<u64>(), 2);
        assert_eq!(http.bucket_counts.len(), http.bucket_bounds.len() + 1);
        assert!(!http.labels_key.contains("tenant"));
    }

    #[test]
    fn spans_drop_sensitive_attributes_and_keep_trace_links() {
        let telemetry = Telemetry::new(TelemetryConfig::new("test", "api"));
        let parent = TraceContext::new_root();
        let mut span =
            telemetry.start_span_with_parent(Some(&parent), "POST /v1/jobs", SpanKind::Server);
        span.add_attribute("http.request.method", "POST");
        for sensitive in SENSITIVE_ATTRIBUTES {
            span.add_attribute(sensitive, "must-not-leak");
        }
        span.add_attribute("prompt", "must-not-leak");
        let child_ctx = span.context();
        span.end(SpanStatus::Ok);
        let spans = telemetry.take_spans();
        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.trace_id, parent.trace_id);
        assert_eq!(span.parent_span_id, Some(parent.span_id));
        assert_eq!(span.span_id, child_ctx.span_id);
        assert!(
            span.attributes.iter().all(|(key, _)| {
                !SENSITIVE_ATTRIBUTES.contains(&key.as_str()) && key != "prompt"
            })
        );
        assert!(
            span.attributes
                .iter()
                .any(|(key, _)| key == "http.request.method")
        );
    }

    #[tokio::test]
    async fn exporters_are_off_by_default() {
        let config = TelemetryConfig::from_env("sap-server", "api");
        assert!(!config.otlp_traces);
        assert!(!config.otlp_metrics);
        assert!(!exporters_enabled(&config));
    }
}
