//! Model call spans and GenAI metric helpers.

use std::time::Instant;

use crate::metrics::{Span, SpanKind, SpanStatus, Telemetry, global};
use crate::spec::{
    GEN_AI_CLIENT_OPERATION_DURATION, SAP_MODEL_AUDIO_SECONDS, SAP_MODEL_AUDIO_THROUGHPUT,
    SAP_MODEL_BATCH_SIZE, SAP_MODEL_ERRORS,
};

/// Guard that records one outbound model call span and its metrics.
pub struct ModelCall {
    operation: &'static str,
    model: String,
    telemetry: Telemetry,
    span: Option<Span>,
    started: Instant,
    error_type: Option<&'static str>,
    finished: bool,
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
        }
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

    /// Sets a low-cardinality error class for a failing call.
    pub fn set_error_type(&mut self, error_type: &'static str) {
        self.error_type = Some(error_type);
    }

    /// Finishes a successful call with optional processed audio seconds.
    pub fn success(mut self, audio_seconds: Option<f64>) {
        self.finish(true, audio_seconds);
    }

    fn finish(&mut self, ok: bool, audio_seconds: Option<f64>) {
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
            1.0,
        );
        let quantity = audio_seconds.unwrap_or(1.0);
        let unit = if audio_seconds.is_some() {
            crate::measurement::MeasurementUnit::AudioSeconds
        } else {
            crate::measurement::MeasurementUnit::Items
        };
        self.telemetry
            .emit_measurement(&crate::measurement::MeasurementEvent::new(
                self.operation,
                Some(self.model.clone()),
                quantity,
                unit,
                if ok {
                    crate::measurement::MeasurementOutcome::Succeeded
                } else {
                    crate::measurement::MeasurementOutcome::Failed
                },
                if ok { None } else { Some(error_type) },
            ));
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
        self.finish(false, None);
    }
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
    let telemetry = global();
    let status = if error_type.is_some() { "error" } else { "ok" };
    if let Some(error_type) = error_type {
        telemetry.record_duration(
            crate::spec::GEN_AI_SERVER_REQUEST_DURATION,
            &[
                ("gen_ai.operation.name", operation),
                ("gen_ai.request.model", model),
                ("status", status),
                ("error.type", error_type),
            ],
            duration,
        );
        telemetry.increment_counter(
            SAP_MODEL_ERRORS,
            &[
                ("gen_ai.operation.name", operation),
                ("gen_ai.request.model", model),
                ("error.type", error_type),
            ],
        );
    } else {
        telemetry.record_duration(
            crate::spec::GEN_AI_SERVER_REQUEST_DURATION,
            &[
                ("gen_ai.operation.name", operation),
                ("gen_ai.request.model", model),
                ("status", status),
            ],
            duration,
        );
    }
    if let Some(audio_seconds) = audio_seconds.filter(|value| value.is_finite() && *value >= 0.0) {
        telemetry.record_counter_value(
            SAP_MODEL_AUDIO_SECONDS,
            &[
                ("gen_ai.operation.name", operation),
                ("gen_ai.request.model", model),
            ],
            audio_seconds,
        );
        telemetry.record_histogram(
            SAP_MODEL_AUDIO_THROUGHPUT,
            &[
                ("gen_ai.operation.name", operation),
                ("gen_ai.request.model", model),
            ],
            if duration.as_secs_f64() > 0.0 {
                audio_seconds / duration.as_secs_f64()
            } else {
                0.0
            },
        );
    }
    telemetry.record_histogram(
        SAP_MODEL_BATCH_SIZE,
        &[
            ("gen_ai.operation.name", operation),
            ("gen_ai.request.model", model),
        ],
        1.0,
    );
    telemetry.emit_measurement(&crate::measurement::MeasurementEvent::new(
        operation,
        Some(model.to_owned()),
        audio_seconds.unwrap_or(1.0),
        if audio_seconds.is_some() {
            crate::measurement::MeasurementUnit::AudioSeconds
        } else {
            crate::measurement::MeasurementUnit::Items
        },
        if error_type.is_some() {
            crate::measurement::MeasurementOutcome::Failed
        } else {
            crate::measurement::MeasurementOutcome::Succeeded
        },
        error_type,
    ));
}

/// Records a model load duration and optional load error.
pub fn record_load(model: &str, started: Instant, error_type: Option<&'static str>) {
    let telemetry = global();
    let elapsed = started.elapsed();
    let status = if error_type.is_some() { "error" } else { "ok" };
    telemetry.record_duration(
        crate::spec::SAP_MODEL_LOAD_DURATION,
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
