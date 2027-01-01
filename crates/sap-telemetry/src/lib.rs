//! Always-on metrics, traces, durable minute summaries and optional exporters.
//!
//! Instrumentation never depends on an external collector. Measurements are
//! recorded in memory first, exported in bounded background batches only when the
//! matching exporter is configured, and minute summaries are persisted by the
//! server into Postgres.

pub mod axum_support;
pub mod context;
pub mod export;
pub mod measurement;
pub mod metrics;
pub mod model_call;
pub mod spec;

pub use context::{
    TraceContext, current_trace_context, current_traceparent, format_traceparent,
    parse_traceparent, with_trace_context,
};
pub use measurement::{MeasurementEvent, MeasurementOutcome, MeasurementSink, MeasurementUnit};
pub use metrics::{
    AttributeValue, GaugeGuard, MetricPoint, MetricValue, MinuteSummary, Span, SpanData, SpanKind,
    SpanStatus, Telemetry, TelemetryConfig, emit_measurement, exporters_enabled, global,
    increment_counter, install_global, record_counter, record_counter_value, record_duration,
    record_gauge, record_histogram, record_updown, start_span, start_span_with_parent, try_global,
};
pub use spec::{
    HTTP_SERVER_ACTIVE_REQUESTS, HTTP_SERVER_REQUEST_DURATION, MetricKind, MetricSpec,
    SAP_API_ERRORS, SAP_API_REQUESTS, metric_spec, validate_metric_labels,
};
