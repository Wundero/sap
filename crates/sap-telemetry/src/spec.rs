//! Metric names, units, labels and privacy guards shared by all services.

use serde::{Deserialize, Serialize};

/// Standard OpenTelemetry HTTP server request duration metric.
pub const HTTP_SERVER_REQUEST_DURATION: &str = "http.server.request.duration";
/// Standard OpenTelemetry in-flight HTTP server request count.
pub const HTTP_SERVER_ACTIVE_REQUESTS: &str = "http.server.active_requests";
/// HTTP API requests by method, route and status code.
pub const SAP_API_REQUESTS: &str = "sap.api.requests";
/// HTTP API error responses (status 400 and above).
pub const SAP_API_ERRORS: &str = "sap.api.errors";
/// Open WebSocket connections served by the API.
pub const SAP_API_WEBSOCKETS_OPEN: &str = "sap.api.websockets.open";
/// Time from first live audio to first words.
pub const SAP_LIVE_TIME_TO_FIRST_WORDS: &str = "sap.live.time_to_first_words";
/// Wall-clock delay behind the live audio position.
pub const SAP_LIVE_AUDIO_LAG: &str = "sap.live.audio_lag";
/// Live stream reconnections.
pub const SAP_LIVE_RECONNECTS: &str = "sap.live.reconnects";
/// Number of pending or leased work items by queue and kind.
pub const SAP_JOBS_QUEUE_DEPTH: &str = "sap.jobs.queue.depth";
/// Age of the oldest pending work item by queue and kind.
pub const SAP_JOBS_QUEUE_OLDEST_AGE: &str = "sap.jobs.queue.oldest_age";
/// Time a claimed work item spent waiting in the queue.
pub const SAP_JOBS_QUEUE_AGE: &str = "sap.jobs.queue.age";
/// Completed work items.
pub const SAP_JOBS_COMPLETED: &str = "sap.jobs.completed";
/// Failed work items.
pub const SAP_JOBS_FAILURES: &str = "sap.jobs.failures";
/// Work items scheduled for retry.
pub const SAP_JOBS_RETRIES: &str = "sap.jobs.retries";
/// Duration of a worker processing stage.
pub const SAP_WORKER_STAGE_DURATION: &str = "sap.worker.stage.duration";
/// Standard OpenTelemetry GenAI client operation duration.
pub const GEN_AI_CLIENT_OPERATION_DURATION: &str = "gen_ai.client.operation.duration";
/// Standard OpenTelemetry GenAI server request duration.
pub const GEN_AI_SERVER_REQUEST_DURATION: &str = "gen_ai.server.request.duration";
/// Audio seconds processed by a model operation.
pub const SAP_MODEL_AUDIO_SECONDS: &str = "sap.model.audio.seconds";
/// Audio seconds processed per wall-clock second of model work.
pub const SAP_MODEL_AUDIO_THROUGHPUT: &str = "sap.model.audio.throughput";
/// Number of audio items included in a model call.
pub const SAP_MODEL_BATCH_SIZE: &str = "sap.model.batch.size";
/// Model load duration.
pub const SAP_MODEL_LOAD_DURATION: &str = "sap.model.load.duration";
/// Model invocation errors.
pub const SAP_MODEL_ERRORS: &str = "sap.model.errors";
/// GPU seconds attributed to model invocations.
pub const SAP_MODEL_GPU_SECONDS: &str = "sap.model.gpu.seconds";
/// CPU seconds used by model invocations.
pub const SAP_MODEL_CPU_SECONDS: &str = "sap.model.cpu.seconds";
/// GPU memory GB-seconds attributed to model invocations.
pub const SAP_MODEL_GPU_MEMORY_GB_SECONDS: &str = "sap.model.gpu_memory.gb_seconds";
/// RAM GB-seconds attributed to model invocations.
pub const SAP_MODEL_RAM_GB_SECONDS: &str = "sap.model.ram.gb_seconds";
/// Time a model request waited before execution started.
pub const SAP_MODEL_QUEUE_DURATION: &str = "sap.model.queue.duration";
/// Machine GPU utilization ratio (`0..=1`); zero when no GPU is present.
pub const SAP_MACHINE_GPU_UTILIZATION: &str = "sap.machine.gpu.utilization";
/// Machine GPU memory used in bytes.
pub const SAP_MACHINE_GPU_MEMORY_USED: &str = "sap.machine.gpu.memory.used";
/// Machine GPU memory total in bytes.
pub const SAP_MACHINE_GPU_MEMORY_TOTAL: &str = "sap.machine.gpu.memory.total";
/// Machine CPU utilization ratio (`0..=1`).
pub const SAP_MACHINE_CPU_UTILIZATION: &str = "sap.machine.cpu.utilization";
/// Machine memory used in bytes.
pub const SAP_MACHINE_MEMORY_USED: &str = "sap.machine.memory.used";
/// Machine filesystem used bytes.
pub const SAP_MACHINE_DISK_USED: &str = "sap.machine.disk.used";
/// Machine filesystem total bytes.
pub const SAP_MACHINE_DISK_TOTAL: &str = "sap.machine.disk.total";
/// Machine network bytes received.
pub const SAP_MACHINE_NETWORK_RECEIVED: &str = "sap.machine.network.received";
/// Machine network bytes transmitted.
pub const SAP_MACHINE_NETWORK_TRANSMITTED: &str = "sap.machine.network.transmitted";
/// Standard OpenTelemetry database client operation duration.
pub const DB_CLIENT_OPERATION_DURATION: &str = "db.client.operation.duration";

/// Metric instrument kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    /// Monotonic counter.
    Counter,
    /// Non-monotonic sum.
    UpdownCounter,
    /// Last-value gauge.
    Gauge,
    /// Explicit-bucket histogram.
    Histogram,
}

impl MetricKind {
    /// Stable wire name used in durable summaries and the contract document.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::UpdownCounter => "updown_counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
        }
    }
}

/// Fixed bucket bounds in seconds for latency and duration histograms.
pub const LATENCY_BUCKETS_SECONDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];

/// Fixed bucket bounds for ratios and small counts.
pub const RATIO_BUCKETS: &[f64] = &[0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0];

/// Static description of one metric instrument.
#[derive(Debug, Clone, Copy)]
pub struct MetricSpec {
    /// Metric name including unit suffix for standard OpenTelemetry names.
    pub name: &'static str,
    /// Unit string (`s`, `1`, `s/s`, ...).
    pub unit: &'static str,
    /// Instrument kind.
    pub kind: MetricKind,
    /// Short human description.
    pub description: &'static str,
    /// Labels permitted on this metric.
    pub allowed_labels: &'static [&'static str],
    /// Explicit histogram bucket bounds; empty for non-histograms.
    pub bounds: &'static [f64],
}

const HTTP_LABELS: &[&str] = &[
    "http.request.method",
    "http.route",
    "http.response.status_code",
];
const HTTP_ACTIVE_LABELS: &[&str] = &["http.request.method", "http.route"];
const WS_LABELS: &[&str] = &["sap.websocket.operation"];
const LIVE_LABELS: &[&str] = &["sap.live.mode"];
const QUEUE_LABELS: &[&str] = &["queue", "work_kind"];
const QUEUE_STATE_LABELS: &[&str] = &["queue", "work_kind", "state"];
const FAILURE_LABELS: &[&str] = &["queue", "work_kind", "error.type"];
const STAGE_LABELS: &[&str] = &["stage", "status"];
const GENAI_DURATION_LABELS: &[&str] = &[
    "gen_ai.operation.name",
    "gen_ai.request.model",
    "status",
    "error.type",
];
const MODEL_LABELS: &[&str] = &["gen_ai.operation.name", "gen_ai.request.model"];
const LOAD_LABELS: &[&str] = &["gen_ai.request.model", "status"];
const MODEL_ERROR_LABELS: &[&str] = &[
    "gen_ai.operation.name",
    "gen_ai.request.model",
    "error.type",
];
const DB_LABELS: &[&str] = &["db.system", "db.operation.name", "status"];
const MACHINE_GPU_LABELS: &[&str] = &["gpu"];
const MACHINE_DISK_LABELS: &[&str] = &["mount"];
const MACHINE_NETWORK_LABELS: &[&str] = &["interface"];

/// All metrics documented for Rust and Python services.
pub const METRICS: &[MetricSpec] = &[
    MetricSpec {
        name: HTTP_SERVER_REQUEST_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "HTTP server request duration.",
        allowed_labels: HTTP_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: HTTP_SERVER_ACTIVE_REQUESTS,
        unit: "1",
        kind: MetricKind::UpdownCounter,
        description: "In-flight HTTP server requests.",
        allowed_labels: HTTP_ACTIVE_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_API_REQUESTS,
        unit: "1",
        kind: MetricKind::Counter,
        description: "HTTP API requests.",
        allowed_labels: HTTP_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_API_ERRORS,
        unit: "1",
        kind: MetricKind::Counter,
        description: "HTTP API error responses.",
        allowed_labels: HTTP_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_API_WEBSOCKETS_OPEN,
        unit: "1",
        kind: MetricKind::UpdownCounter,
        description: "Open API WebSocket connections.",
        allowed_labels: WS_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_LIVE_TIME_TO_FIRST_WORDS,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Time from first live audio chunk to first words.",
        allowed_labels: LIVE_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: SAP_LIVE_AUDIO_LAG,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Wall-clock delay behind the processed live audio position.",
        allowed_labels: LIVE_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: SAP_LIVE_RECONNECTS,
        unit: "1",
        kind: MetricKind::Counter,
        description: "Live WebSocket reconnections.",
        allowed_labels: WS_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_JOBS_QUEUE_DEPTH,
        unit: "1",
        kind: MetricKind::Gauge,
        description: "Work items by queue, kind and state.",
        allowed_labels: QUEUE_STATE_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_JOBS_QUEUE_OLDEST_AGE,
        unit: "s",
        kind: MetricKind::Gauge,
        description: "Age of the oldest pending work item.",
        allowed_labels: QUEUE_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_JOBS_QUEUE_AGE,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Queue delay before a work item was claimed.",
        allowed_labels: QUEUE_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: SAP_JOBS_COMPLETED,
        unit: "1",
        kind: MetricKind::Counter,
        description: "Completed work items.",
        allowed_labels: QUEUE_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_JOBS_FAILURES,
        unit: "1",
        kind: MetricKind::Counter,
        description: "Failed work items.",
        allowed_labels: FAILURE_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_JOBS_RETRIES,
        unit: "1",
        kind: MetricKind::Counter,
        description: "Work items scheduled for retry.",
        allowed_labels: QUEUE_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_WORKER_STAGE_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Worker stage duration.",
        allowed_labels: STAGE_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: GEN_AI_CLIENT_OPERATION_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "GenAI client model call duration.",
        allowed_labels: GENAI_DURATION_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: GEN_AI_SERVER_REQUEST_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "GenAI model service request duration.",
        allowed_labels: GENAI_DURATION_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: SAP_MODEL_AUDIO_SECONDS,
        unit: "s",
        kind: MetricKind::Counter,
        description: "Audio seconds processed by a model.",
        allowed_labels: MODEL_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MODEL_AUDIO_THROUGHPUT,
        unit: "s/s",
        kind: MetricKind::Histogram,
        description: "Audio seconds processed per wall-clock second.",
        allowed_labels: MODEL_LABELS,
        bounds: RATIO_BUCKETS,
    },
    MetricSpec {
        name: SAP_MODEL_BATCH_SIZE,
        unit: "1",
        kind: MetricKind::Histogram,
        description: "Audio items per model call.",
        allowed_labels: MODEL_LABELS,
        bounds: RATIO_BUCKETS,
    },
    MetricSpec {
        name: SAP_MODEL_LOAD_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Model load duration.",
        allowed_labels: LOAD_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: SAP_MODEL_ERRORS,
        unit: "1",
        kind: MetricKind::Counter,
        description: "Model invocation errors.",
        allowed_labels: MODEL_ERROR_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MODEL_GPU_SECONDS,
        unit: "s",
        kind: MetricKind::Counter,
        description: "GPU seconds attributed to model work.",
        allowed_labels: MODEL_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MODEL_CPU_SECONDS,
        unit: "s",
        kind: MetricKind::Counter,
        description: "CPU seconds used by model work.",
        allowed_labels: MODEL_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MODEL_GPU_MEMORY_GB_SECONDS,
        unit: "GB.s",
        kind: MetricKind::Counter,
        description: "GPU memory GB-seconds attributed to model work.",
        allowed_labels: MODEL_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MODEL_RAM_GB_SECONDS,
        unit: "GB.s",
        kind: MetricKind::Counter,
        description: "RAM GB-seconds attributed to model work.",
        allowed_labels: MODEL_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MODEL_QUEUE_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Time a model request waited in a queue before execution.",
        allowed_labels: MODEL_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
    MetricSpec {
        name: SAP_MACHINE_GPU_UTILIZATION,
        unit: "1",
        kind: MetricKind::Gauge,
        description: "Machine GPU utilization ratio; zero when no GPU is present.",
        allowed_labels: MACHINE_GPU_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_GPU_MEMORY_USED,
        unit: "By",
        kind: MetricKind::Gauge,
        description: "Machine GPU memory used in bytes.",
        allowed_labels: MACHINE_GPU_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_GPU_MEMORY_TOTAL,
        unit: "By",
        kind: MetricKind::Gauge,
        description: "Machine GPU memory total in bytes.",
        allowed_labels: MACHINE_GPU_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_CPU_UTILIZATION,
        unit: "1",
        kind: MetricKind::Gauge,
        description: "Machine CPU utilization ratio.",
        allowed_labels: &[],
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_MEMORY_USED,
        unit: "By",
        kind: MetricKind::Gauge,
        description: "Machine memory used in bytes.",
        allowed_labels: &[],
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_DISK_USED,
        unit: "By",
        kind: MetricKind::Gauge,
        description: "Machine filesystem used bytes.",
        allowed_labels: MACHINE_DISK_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_DISK_TOTAL,
        unit: "By",
        kind: MetricKind::Gauge,
        description: "Machine filesystem total bytes.",
        allowed_labels: MACHINE_DISK_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_NETWORK_RECEIVED,
        unit: "By",
        kind: MetricKind::Counter,
        description: "Machine network bytes received.",
        allowed_labels: MACHINE_NETWORK_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: SAP_MACHINE_NETWORK_TRANSMITTED,
        unit: "By",
        kind: MetricKind::Counter,
        description: "Machine network bytes transmitted.",
        allowed_labels: MACHINE_NETWORK_LABELS,
        bounds: &[],
    },
    MetricSpec {
        name: DB_CLIENT_OPERATION_DURATION,
        unit: "s",
        kind: MetricKind::Histogram,
        description: "Database client operation duration.",
        allowed_labels: DB_LABELS,
        bounds: LATENCY_BUCKETS_SECONDS,
    },
];

/// Looks up a metric specification by name.
#[must_use]
pub fn metric_spec(name: &str) -> Option<&'static MetricSpec> {
    METRICS.iter().find(|spec| spec.name == name)
}

/// Tokens that must never appear in a metric label key.
pub const DISALLOWED_LABEL_TOKENS: &[&str] = &[
    "tenant",
    "app",
    "user",
    "recording",
    "session",
    "transcript",
    "prompt",
    "speaker",
    "email",
    "cookie",
    "credential",
    "secret",
    "authorization",
    "password",
];

/// Attribute keys that must never be recorded on spans or exported.
pub const SENSITIVE_ATTRIBUTES: &[&str] = &[
    "transcript",
    "prompt",
    "speaker_name",
    "speaker_names",
    "user_ref",
    "user_reference",
    "content",
    "text",
    "authorization",
    "cookie",
    "audio_base64",
    "email",
    "secret",
    "password",
];

fn tokenize(key: &str) -> impl Iterator<Item = String> + '_ {
    key.split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Returns whether a metric label key violates the privacy or cardinality policy.
#[must_use]
pub fn disallowed_label_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if SENSITIVE_ATTRIBUTES.contains(&lower.as_str()) {
        return true;
    }
    tokenize(key).any(|token| DISALLOWED_LABEL_TOKENS.contains(&token.as_str()))
}

/// Returns whether a span attribute key is sensitive and must be dropped.
#[must_use]
pub fn sensitive_attribute_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if SENSITIVE_ATTRIBUTES.contains(&lower.as_str()) {
        return true;
    }
    tokenize(key).any(|token| {
        matches!(
            token.as_str(),
            "transcript"
                | "transcripts"
                | "prompt"
                | "prompts"
                | "speaker_name"
                | "speaker_names"
                | "user_ref"
                | "user_reference"
                | "content"
                | "text"
                | "authorization"
                | "cookie"
                | "password"
                | "secret"
        )
    })
}

/// Validates a label set against a metric specification and the global guard.
///
/// # Errors
///
/// Returns an error when a key is disallowed, unknown for the metric, or the metric is unknown.
pub fn validate_metric_labels(metric: &str, labels: &[(&str, &str)]) -> Result<(), String> {
    let spec = metric_spec(metric).ok_or_else(|| format!("unknown metric: {metric}"))?;
    for (key, _) in labels {
        if disallowed_label_key(key) {
            return Err(format!("disallowed metric label: {key}"));
        }
        if !spec.allowed_labels.contains(key) {
            return Err(format!("label {key} is not declared for metric {metric}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use serde_json::Value;

    use super::*;

    #[test]
    fn metric_table_has_unique_names_units_labels_and_no_disallowed_keys() {
        let mut names = BTreeSet::new();
        for spec in METRICS {
            assert!(names.insert(spec.name), "duplicate metric {}", spec.name);
            assert!(!spec.unit.is_empty());
            assert!(!spec.description.is_empty());
            for label in spec.allowed_labels {
                assert!(
                    !disallowed_label_key(label),
                    "disallowed label {label} on {}",
                    spec.name
                );
            }
            if spec.kind == MetricKind::Histogram {
                assert!(
                    !spec.bounds.is_empty(),
                    "histogram {} lacks buckets",
                    spec.name
                );
                assert!(spec.bounds.windows(2).all(|pair| pair[0] < pair[1]));
            } else {
                assert!(spec.bounds.is_empty());
            }
        }
    }

    #[test]
    fn contract_document_matches_rust_metric_specs() {
        let contract: Value =
            serde_json::from_str(include_str!("../../../docs/observability.json")).unwrap();
        let documented = contract["metrics"].as_object().unwrap();
        assert_eq!(documented.len(), METRICS.len());
        for spec in METRICS {
            let entry = documented
                .get(spec.name)
                .unwrap_or_else(|| panic!("missing contract entry for {}", spec.name));
            assert_eq!(entry["unit"], spec.unit, "{}", spec.name);
            assert_eq!(entry["kind"], spec.kind.as_str(), "{}", spec.name);
            let labels: Vec<String> = entry["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap().to_owned())
                .collect();
            let expected: Vec<String> = spec
                .allowed_labels
                .iter()
                .map(|label| (*label).to_owned())
                .collect();
            assert_eq!(labels, expected, "{}", spec.name);
        }
        let resource: BTreeMap<String, ()> = contract["resource_attributes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| (value.as_str().unwrap().to_owned(), ()))
            .collect();
        for attribute in [
            "service.name",
            "service.version",
            "service.instance.id",
            "deployment.environment.name",
        ] {
            assert!(resource.contains_key(attribute), "missing {attribute}");
        }
        for disallowed in contract["disallowed_label_tokens"].as_array().unwrap() {
            assert!(DISALLOWED_LABEL_TOKENS.contains(&disallowed.as_str().unwrap()));
        }
        for sensitive in contract["sensitive_attributes"].as_array().unwrap() {
            assert!(SENSITIVE_ATTRIBUTES.contains(&sensitive.as_str().unwrap()));
        }
    }

    #[test]
    fn guard_rejects_tenant_app_user_recording_and_sensitive_keys() {
        for key in [
            "tenant_id",
            "app_id",
            "user",
            "user_ref",
            "recording_id",
            "recording",
            "session_id",
            "transcript",
            "prompt",
            "speaker_name",
            "http.user_agent",
            "authorization",
        ] {
            assert!(disallowed_label_key(key), "{key}");
            assert!(validate_metric_labels(HTTP_SERVER_REQUEST_DURATION, &[(key, "x")]).is_err());
        }
        for key in [
            "transcript",
            "prompt",
            "speaker_name",
            "user_ref",
            "content",
            "text",
        ] {
            assert!(sensitive_attribute_key(key), "{key}");
        }
        assert!(!disallowed_label_key("http.route"));
        assert!(!disallowed_label_key("gen_ai.request.model"));
        assert!(
            validate_metric_labels(HTTP_SERVER_REQUEST_DURATION, &[("http.route", "/health")])
                .is_ok()
        );
        assert!(
            validate_metric_labels(HTTP_SERVER_REQUEST_DURATION, &[("queue", "default")]).is_err()
        );
    }
}
