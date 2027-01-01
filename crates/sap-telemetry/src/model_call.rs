//! Model call spans and GenAI metric helpers.

use std::time::Instant;

use crate::measurement::{MeasurementEvent, MeasurementOutcome, MeasurementUnit};
use crate::metrics::{Span, SpanKind, SpanStatus, Telemetry, global};
use crate::spec::{
    GEN_AI_CLIENT_OPERATION_DURATION, GEN_AI_SERVER_REQUEST_DURATION, SAP_MODEL_AUDIO_SECONDS,
    SAP_MODEL_AUDIO_THROUGHPUT, SAP_MODEL_BATCH_SIZE, SAP_MODEL_CPU_SECONDS, SAP_MODEL_ERRORS,
    SAP_MODEL_GPU_MEMORY_GB_SECONDS, SAP_MODEL_GPU_SECONDS, SAP_MODEL_LOAD_DURATION,
    SAP_MODEL_QUEUE_DURATION, SAP_MODEL_RAM_GB_SECONDS,
};
use crate::usage::ModelUsageReport;

/// Guard that records one outbound model call span and its metrics.
pub struct ModelCall {
    operation: &'static str,
    model: String,
    telemetry: Telemetry,
    span: Option<Span>,
    started: Instant,
    error_type: Option<&'static str>,
    finished: bool,
    report: Option<ModelUsageReport>,
    emit_report_event: bool,
}

impl ModelCall {
    /// Starts a client span and timer for one model operation.
    #[must_use]
    pub fn start(operation: &'static str, model: impl Into<String>, base_url: &str) -> Self {
        let telemetry = global();
        let model = model.into();
        let mut span = telemetry.start_span(&format!("{operation} {model}"), SpanKind::Client);
        span.add_attribute("gen_ai.operation.name", operation);
        span.add_attribute("gen_ai.request.model", model.clone());
        span.add_attribute("gen_ai.system", "sap");
        if let Some((host, port)) = endpoint_host_port(base_url) {
            span.add_attribute("server.address", host);
            if let Some(port) = port {
                span.add_attribute("server.port", i64::from(port));
            }
        }
        Self {
            operation,
            model,
            telemetry,
            span: Some(span),
            started: Instant::now(),
            error_type: None,
            finished: false,
            report: None,
            emit_report_event: true,
        }
    }

    /// Suppresses the automatic measurement event when the caller emitted explicit
    /// streaming interval reports.
    pub fn without_report_measurement(mut self) -> Self {
        self.emit_report_event = false;
        self
    }

    /// Suppresses the automatic measurement event in place.
    pub fn suppress_report_measurement(&mut self) {
        self.emit_report_event = false;
    }

    /// Injects W3C trace headers into an outbound request.
    pub fn attach(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let Some(span) = &self.span else {
            return request;
        };
        let context = span.context();
        let mut request = request.header("traceparent", context.traceparent());
        if let Some(trace_state) = context.trace_state {
            request = request.header("tracestate", trace_state);
        }
        request
    }

    /// Returns the model label used by this call.
    #[must_use]
    pub fn model_name(&self) -> &str {
        &self.model
    }

    /// Sets a low-cardinality error class for a failing call.
    pub fn set_error_type(&mut self, error_type: &'static str) {
        self.error_type = Some(error_type);
    }

    /// Attaches the parsed model-service usage report before finishing.
    pub fn set_report(&mut self, report: Option<ModelUsageReport>) {
        self.report = report;
    }

    /// Finishes a successful call with optional processed audio seconds.
    pub fn success(mut self, audio_seconds: Option<f64>) {
        self.finish(true, audio_seconds, None);
    }

    /// Finishes a successful call with the returned versioned usage report.
    pub fn success_with_usage(
        mut self,
        audio_seconds: Option<f64>,
        report: Option<ModelUsageReport>,
    ) {
        if report.is_some() {
            self.report = report;
        }
        self.finish(true, audio_seconds, None);
    }

    /// Finishes a failed call with an optional error report from the service.
    pub fn fail_with_usage(mut self, error_type: &'static str, report: Option<ModelUsageReport>) {
        self.error_type = Some(error_type);
        if report.is_some() {
            self.report = report;
        }
        self.finish(false, None, None);
    }

    fn finish(
        &mut self,
        ok: bool,
        audio_seconds: Option<f64>,
        explicit_report: Option<ModelUsageReport>,
    ) {
        if self.finished {
            return;
        }
        self.finished = true;
        let duration = self.started.elapsed();
        let error_type = self.error_type.unwrap_or("model_error");
        let status = if ok { "ok" } else { "error" };
        if ok {
            self.telemetry.record_duration(
                GEN_AI_CLIENT_OPERATION_DURATION,
                &[
                    ("gen_ai.operation.name", self.operation),
                    ("gen_ai.request.model", self.model.as_str()),
                    ("status", status),
                ],
                duration,
            );
        } else {
            self.telemetry.record_duration(
                GEN_AI_CLIENT_OPERATION_DURATION,
                &[
                    ("gen_ai.operation.name", self.operation),
                    ("gen_ai.request.model", self.model.as_str()),
                    ("status", status),
                    ("error.type", error_type),
                ],
                duration,
            );
            self.telemetry.increment_counter(
                SAP_MODEL_ERRORS,
                &[
                    ("gen_ai.operation.name", self.operation),
                    ("gen_ai.request.model", self.model.as_str()),
                    ("error.type", error_type),
                ],
            );
        }
        let report = explicit_report
            .or_else(|| self.report.take())
            .unwrap_or_else(|| {
                ModelUsageReport::estimate(
                    self.operation,
                    self.model.clone(),
                    audio_seconds,
                    duration.as_secs_f64(),
                    0.0,
                    if ok {
                        MeasurementOutcome::Succeeded
                    } else {
                        MeasurementOutcome::Failed
                    },
                    if ok { None } else { Some(error_type) },
                )
            });
        let mut report = report;
        if report.contract_version == 0 {
            report.contract_version = crate::usage::MODEL_USAGE_CONTRACT_VERSION;
        }
        if report.operation.is_empty() {
            report.operation = self.operation.to_owned();
        }
        if report.model.is_empty() {
            report.model = self.model.clone();
        }
        if !ok && report.error_type.is_none() {
            report.error_type = Some(error_type.to_owned());
        }
        report.normalize();
        let audio_seconds = audio_seconds.or(report.audio_seconds);
        if let Some(audio_seconds) =
            audio_seconds.filter(|value| value.is_finite() && *value >= 0.0)
        {
            self.telemetry.record_counter_value(
                SAP_MODEL_AUDIO_SECONDS,
                &[
                    ("gen_ai.operation.name", self.operation),
                    ("gen_ai.request.model", self.model.as_str()),
                ],
                audio_seconds,
            );
            self.telemetry.record_histogram(
                SAP_MODEL_AUDIO_THROUGHPUT,
                &[
                    ("gen_ai.operation.name", self.operation),
                    ("gen_ai.request.model", self.model.as_str()),
                ],
                if duration.as_secs_f64() > 0.0 {
                    audio_seconds / duration.as_secs_f64()
                } else {
                    0.0
                },
            );
        }
        self.telemetry.record_histogram(
            SAP_MODEL_BATCH_SIZE,
            &[
                ("gen_ai.operation.name", self.operation),
                ("gen_ai.request.model", self.model.as_str()),
            ],
            f64::from(report.batch_size.max(1)),
        );
        if self.emit_report_event {
            record_report_metrics(&self.telemetry, &report);
            emit_report_event(self.operation, &self.model, report);
        }
        if let Some(mut span) = self.span.take() {
            if ok {
                span.end(SpanStatus::Ok);
            } else {
                span.add_attribute("error.type", error_type);
                span.end(SpanStatus::Error);
            }
        }
    }
}

impl Drop for ModelCall {
    fn drop(&mut self) {
        self.finish(false, None, None);
    }
}

fn record_report_metrics(telemetry: &Telemetry, report: &ModelUsageReport) {
    let labels = [
        ("gen_ai.operation.name", report.operation.as_str()),
        ("gen_ai.request.model", report.model.as_str()),
    ];
    for (metric, value) in [
        (SAP_MODEL_GPU_SECONDS, report.gpu_seconds),
        (
            SAP_MODEL_GPU_MEMORY_GB_SECONDS,
            report.gpu_memory_gb_seconds,
        ),
        (SAP_MODEL_CPU_SECONDS, report.cpu_seconds),
        (SAP_MODEL_RAM_GB_SECONDS, report.ram_gb_seconds),
    ] {
        if value.is_finite() && value >= 0.0 {
            telemetry.record_counter_value(metric, &labels, value);
        }
    }
    if report.queue_seconds.is_finite() && report.queue_seconds >= 0.0 {
        telemetry.record_histogram(SAP_MODEL_QUEUE_DURATION, &labels, report.queue_seconds);
    }
}

fn emit_report_event(operation: &str, model: &str, report: ModelUsageReport) {
    let quantity = report
        .audio_seconds
        .or_else(|| report.tokens.map(|tokens| tokens as f64))
        .unwrap_or(1.0);
    let unit = if report.audio_seconds.is_some() {
        MeasurementUnit::AudioSeconds
    } else {
        MeasurementUnit::Items
    };
    let outcome = report.outcome;
    let error_type = report.error_type.clone();
    let is_audio = report.audio_seconds.is_some();
    let event = MeasurementEvent::new(
        operation,
        Some(model.to_owned()),
        quantity,
        if is_audio {
            unit
        } else {
            MeasurementUnit::Items
        },
        outcome,
        error_type.as_deref().map(|value| match value {
            "model_error" => "model_error",
            "http_status" => "http_status",
            "transport" => "transport",
            _ => "model_error",
        }),
    )
    .with_report(report);
    crate::metrics::emit_measurement(&event);
}

/// Emits a reported usage object through the measurement seam and metrics.
pub fn record_reported_usage(report: &ModelUsageReport) {
    let mut report = report.clone();
    report.normalize();
    let telemetry = global();
    record_report_metrics(&telemetry, &report);
    let labels = [
        ("gen_ai.operation.name", report.operation.as_str()),
        ("gen_ai.request.model", report.model.as_str()),
    ];
    if let Some(audio) = report.audio_seconds
        && audio.is_finite()
        && audio >= 0.0
    {
        telemetry.record_counter_value(SAP_MODEL_AUDIO_SECONDS, &labels, audio);
    }
    telemetry.record_histogram(
        SAP_MODEL_BATCH_SIZE,
        &labels,
        f64::from(report.batch_size.max(1)),
    );
    let operation = report.operation.clone();
    let model = report.model.clone();
    emit_report_event(&operation, &model, report);
}

/// Emits a reported usage object with explicit caller attribution (for streams
/// whose response is polled outside the originating request task).
pub fn record_reported_usage_with_attribution(
    report: &ModelUsageReport,
    attribution: crate::measurement::MeasurementAttribution,
) {
    let mut report = report.clone();
    report.normalize();
    let telemetry = global();
    record_report_metrics(&telemetry, &report);
    let labels = [
        ("gen_ai.operation.name", report.operation.as_str()),
        ("gen_ai.request.model", report.model.as_str()),
    ];
    if let Some(audio) = report.audio_seconds
        && audio.is_finite()
        && audio >= 0.0
    {
        telemetry.record_counter_value(SAP_MODEL_AUDIO_SECONDS, &labels, audio);
    }
    telemetry.record_histogram(
        SAP_MODEL_BATCH_SIZE,
        &labels,
        f64::from(report.batch_size.max(1)),
    );
    let quantity = report.audio_seconds.unwrap_or(1.0);
    let unit = if report.audio_seconds.is_some() {
        MeasurementUnit::AudioSeconds
    } else {
        MeasurementUnit::Items
    };
    let outcome = report.outcome;
    let error_type = report.error_type.clone();
    let operation = report.operation.clone();
    let model = report.model.clone();
    let mut event = MeasurementEvent::new(
        operation,
        Some(model),
        quantity,
        unit,
        outcome,
        error_type.as_deref().map(|value| match value {
            "model_error" => "model_error",
            "http_status" => "http_status",
            "transport" => "transport",
            _ => "model_error",
        }),
    )
    .with_report(report);
    event.attribution = Some(attribution);
    crate::metrics::emit_measurement(&event);
}

fn endpoint_host_port(base_url: &str) -> Option<(String, Option<u16>)> {
    let parsed = reqwest::Url::parse(base_url).ok()?;
    Some((
        parsed.host_str()?.to_owned(),
        parsed.port_or_known_default(),
    ))
}

/// Converts milliseconds to fractional seconds.
#[must_use]
pub fn audio_seconds(ms: u64) -> Option<f64> {
    Some(ms as f64 / 1000.0)
}

/// Records a server-side model operation (request duration, audio seconds, batch size and errors).
pub fn record_server_operation(
    operation: &'static str,
    model: &str,
    duration: std::time::Duration,
    audio_seconds: Option<f64>,
    error_type: Option<&'static str>,
) {
    let report = ModelUsageReport::estimate(
        operation,
        model,
        audio_seconds,
        duration.as_secs_f64(),
        0.0,
        if error_type.is_some() {
            MeasurementOutcome::Failed
        } else {
            MeasurementOutcome::Succeeded
        },
        error_type,
    );
    record_server_operation_report(
        operation,
        model,
        duration,
        audio_seconds,
        error_type,
        report,
    );
}

/// Records a server-side model operation with an explicit measured usage report.
pub fn record_server_operation_report(
    operation: &'static str,
    model: &str,
    duration: std::time::Duration,
    audio_seconds: Option<f64>,
    error_type: Option<&'static str>,
    mut report: ModelUsageReport,
) {
    let telemetry = global();
    let status = if error_type.is_some() { "error" } else { "ok" };
    let base = [
        ("gen_ai.operation.name", operation),
        ("gen_ai.request.model", model),
    ];
    let mut labels = base.to_vec();
    labels.push(("status", status));
    if let Some(error_type) = error_type {
        labels.push(("error.type", error_type));
        telemetry.increment_counter(
            SAP_MODEL_ERRORS,
            &[
                ("gen_ai.operation.name", operation),
                ("gen_ai.request.model", model),
                ("error.type", error_type),
            ],
        );
        report.failed(error_type);
    }
    telemetry.record_duration(GEN_AI_SERVER_REQUEST_DURATION, &labels, duration);
    if let Some(audio_seconds) = audio_seconds.filter(|value| value.is_finite() && *value >= 0.0) {
        telemetry.record_counter_value(SAP_MODEL_AUDIO_SECONDS, &base, audio_seconds);
        telemetry.record_histogram(
            SAP_MODEL_AUDIO_THROUGHPUT,
            &base,
            if duration.as_secs_f64() > 0.0 {
                audio_seconds / duration.as_secs_f64()
            } else {
                0.0
            },
        );
    }
    telemetry.record_histogram(
        SAP_MODEL_BATCH_SIZE,
        &base,
        f64::from(report.batch_size.max(1)),
    );
    report.normalize();
    record_report_metrics(&telemetry, &report);
    emit_report_event(operation, model, report);
}

/// Records a model load duration and optional load error.
pub fn record_load(model: &str, started: Instant, error_type: Option<&'static str>) {
    let telemetry = global();
    let elapsed = started.elapsed();
    let status = if error_type.is_some() { "error" } else { "ok" };
    telemetry.record_duration(
        SAP_MODEL_LOAD_DURATION,
        &[("gen_ai.request.model", model), ("status", status)],
        elapsed,
    );
    if let Some(error_type) = error_type {
        telemetry.increment_counter(
            SAP_MODEL_ERRORS,
            &[
                ("gen_ai.operation.name", "load"),
                ("gen_ai.request.model", model),
                ("error.type", error_type),
            ],
        );
    }
}
