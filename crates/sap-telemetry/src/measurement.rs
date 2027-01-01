//! Measurement event seam consumed by the durable usage ledger.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::context::current_trace_context;
use crate::usage::{MODEL_USAGE_CONTRACT_VERSION, ModelUsageReport};

tokio::task_local! {
    static MEASUREMENT_ATTRIBUTION: MeasurementAttribution;
}

/// Tenant/resource attribution attached to measurement events by the caller boundary.
///
/// The ledger sink consumes this without putting identifiers on metric labels.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MeasurementAttribution {
    /// Owning tenant.
    pub tenant_id: Option<Uuid>,
    /// Owning app.
    pub app_id: Option<Uuid>,
    /// App-local user reference; resolved by the ledger.
    pub user_ref: Option<String>,
    /// Stable internal app user id.
    pub app_user_id: Option<Uuid>,
    /// Recording attribution.
    pub recording_id: Option<Uuid>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Conversation attribution.
    pub conversation_id: Option<Uuid>,
    /// Job attribution.
    pub job_id: Option<Uuid>,
    /// Explicit resource kind.
    pub resource_kind: Option<String>,
    /// Explicit resource identifier.
    pub resource_id: Option<Uuid>,
    /// Stage inside the operation.
    pub stage: Option<String>,
    /// Attempt number.
    pub attempt: i32,
    /// Stable machine identifier.
    pub machine: Option<String>,
    /// Overhead cause when the work is deployment overhead.
    pub overhead_cause: Option<String>,
    /// Stable idempotency key prefix for records written from this scope.
    pub key_prefix: Option<String>,
}

/// Runs a future with measurement attribution available to emitted events.
pub async fn with_measurement_attribution<F: Future>(
    attribution: MeasurementAttribution,
    future: F,
) -> F::Output {
    MEASUREMENT_ATTRIBUTION.scope(attribution, future).await
}

/// Runs a blocking closure with measurement attribution available to emitted events.
pub fn with_measurement_attribution_blocking<F, T>(attribution: MeasurementAttribution, f: F) -> T
where
    F: FnOnce() -> T,
{
    MEASUREMENT_ATTRIBUTION.sync_scope(attribution, f)
}

/// Returns the active measurement attribution, if any.
#[must_use]
pub fn current_measurement_attribution() -> Option<MeasurementAttribution> {
    MEASUREMENT_ATTRIBUTION.try_with(Clone::clone).ok()
}

/// Unit of a measured quantity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementUnit {
    /// Audio seconds processed or synthesized.
    AudioSeconds,
    /// Text characters synthesized or processed.
    Characters,
    /// Generic items (documents, requests, batches).
    Items,
}

/// Outcome of the measured operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementOutcome {
    /// Operation succeeded.
    Succeeded,
    /// Operation failed.
    Failed,
}

/// One metered operation emitted before export.
///
/// Identity (tenant, app, user, recording) is carried in `attribution`, and
/// billing class belongs to the usage-ledger slice. This event carries only
/// low-cardinality operation metadata, optional versioned model usage report and
/// trace correlation without putting identifiers on metric labels or spans.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeasurementEvent {
    /// Operation name such as `transcribe`, `embed`, `diarize`, `synthesize`.
    pub operation: String,
    /// Model or service that performed the operation.
    pub model: Option<String>,
    /// Measured quantity in `unit`.
    pub quantity: f64,
    /// Measurement unit.
    pub unit: MeasurementUnit,
    /// Outcome of the operation.
    pub outcome: MeasurementOutcome,
    /// Low-cardinality error class when failed.
    pub error_type: Option<String>,
    /// Optional quality score or confidence in `0.0..=1.0`.
    pub quality: Option<f64>,
    /// Additional non-sensitive billing or attribution metadata added by a sink.
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    /// W3C trace identifier when emitted inside a trace.
    pub trace_id: Option<String>,
    /// Span identifier when emitted inside a trace.
    #[serde(default)]
    pub span_id: Option<String>,
    /// Unix timestamp in milliseconds.
    pub timestamp_unix_ms: u64,
    /// Versioned usage report from a model service or in-process model.
    #[serde(default)]
    pub report: Option<ModelUsageReport>,
    /// Attribution captured from the active caller scope.
    #[serde(default)]
    pub attribution: Option<MeasurementAttribution>,
}

/// Destination for measurement events, implemented by the durable usage ledger.
pub trait MeasurementSink: Send + Sync {
    /// Records one measurement event. Errors are logged and never fail requests.
    fn record(&self, event: &MeasurementEvent) -> Result<(), String>;
}

impl MeasurementEvent {
    /// Creates a measurement correlated with the active trace context.
    #[must_use]
    pub fn new(
        operation: impl Into<String>,
        model: Option<String>,
        quantity: f64,
        unit: MeasurementUnit,
        outcome: MeasurementOutcome,
        error_type: Option<&'static str>,
    ) -> Self {
        let trace = current_trace_context();
        let trace_id = trace.as_ref().map(|context| {
            context
                .trace_id
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
        let span_id = trace.as_ref().map(|context| {
            context
                .span_id
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
        let timestamp_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        Self {
            operation: operation.into(),
            model,
            quantity,
            unit,
            outcome,
            error_type: error_type.map(str::to_owned),
            quality: None,
            fields: BTreeMap::new(),
            trace_id,
            span_id,
            timestamp_unix_ms,
            report: None,
            attribution: current_measurement_attribution(),
        }
    }

    /// Attaches a versioned model usage report.
    #[must_use]
    pub fn with_report(mut self, report: ModelUsageReport) -> Self {
        self.report = Some(report);
        self
    }

    /// Returns the contract version when a report is present.
    #[must_use]
    pub fn report_contract_version(&self) -> Option<u32> {
        self.report.as_ref().map(|_| MODEL_USAGE_CONTRACT_VERSION)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{Telemetry, TelemetryConfig};

    struct Capture(Arc<Mutex<Vec<MeasurementEvent>>>);

    impl MeasurementSink for Capture {
        fn record(&self, event: &MeasurementEvent) -> Result<(), String> {
            self.0.lock().unwrap().push(event.clone());
            Err("ignored sink failure".into())
        }
    }

    #[tokio::test]
    async fn measurement_sink_receives_events_with_trace_and_ignores_errors() {
        let telemetry = Telemetry::new(TelemetryConfig::new("test", "worker"));
        let captured = Arc::new(Mutex::new(Vec::new()));
        telemetry.set_measurement_sink(Arc::new(Capture(captured.clone())));
        let context = crate::TraceContext::new_root();
        let trace_id: String = context
            .trace_id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        crate::with_trace_context(context, async {
            let event = MeasurementEvent::new(
                "transcribe",
                Some("whisper-large-v3".into()),
                2.5,
                MeasurementUnit::AudioSeconds,
                MeasurementOutcome::Succeeded,
                None,
            );
            telemetry.emit_measurement(&event);
        })
        .await;
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].operation, "transcribe");
        assert_eq!(events[0].quantity, 2.5);
        assert_eq!(events[0].unit, MeasurementUnit::AudioSeconds);
        assert_eq!(events[0].trace_id.as_deref(), Some(trace_id.as_str()));
    }

    #[tokio::test]
    async fn attribution_flows_to_emitted_events() {
        let telemetry = Telemetry::new(TelemetryConfig::new("test", "worker"));
        let captured = Arc::new(Mutex::new(Vec::new()));
        telemetry.set_measurement_sink(Arc::new(Capture(captured.clone())));
        let tenant = Uuid::new_v4();
        let attribution = MeasurementAttribution {
            tenant_id: Some(tenant),
            app_id: Some(Uuid::new_v4()),
            key_prefix: Some("job:1".into()),
            ..MeasurementAttribution::default()
        };
        with_measurement_attribution(attribution, async {
            telemetry.emit_measurement(&MeasurementEvent::new(
                "transcribe",
                Some("model".into()),
                1.0,
                MeasurementUnit::AudioSeconds,
                MeasurementOutcome::Succeeded,
                None,
            ));
        })
        .await;
        let events = captured.lock().unwrap();
        assert_eq!(
            events[0].attribution.as_ref().unwrap().tenant_id,
            Some(tenant)
        );
    }
}
