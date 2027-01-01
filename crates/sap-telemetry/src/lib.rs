//! Always-on metrics, traces, durable minute summaries and optional exporters.
//!
//! Instrumentation never depends on an external collector. Measurements are
//! recorded in memory first, exported in bounded background batches only when the
//! matching exporter is configured, and minute summaries are persisted by the
//! server into Postgres.

pub mod axum_support;
pub mod context;
pub mod export;
pub mod machine;
pub mod measurement;
pub mod metrics;
pub mod model_call;
pub mod spec;
pub mod usage;

pub use context::{
    TraceContext, current_trace_context, current_traceparent, format_traceparent,
    parse_traceparent, with_trace_context,
};
pub use machine::{
    GpuInfo, MachineHardware, MachineHeartbeat, MachineSummary, machine_id, probe_machine,
    record_machine_metrics, spawn_machine_metrics_sampler,
};
pub use measurement::{
    MeasurementAttribution, MeasurementEvent, MeasurementOutcome, MeasurementSink, MeasurementUnit,
    current_measurement_attribution, with_measurement_attribution,
    with_measurement_attribution_blocking,
};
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
pub use usage::{
    BatchBasis, MODEL_USAGE_CONTRACT_HEADER, MODEL_USAGE_CONTRACT_VERSION,
    MODEL_USAGE_RESPONSE_FIELD, ModelUsageReport, ReportQuality, UsageQuantity, UsageTracker,
};
