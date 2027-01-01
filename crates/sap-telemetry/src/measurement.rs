//! Measurement event seam consumed by the future durable usage ledger.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::context::current_trace_context;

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
/// Identity (tenant, app, user, recording) and billing class belong to the
/// usage-ledger slice. This event carries only the operation, quantity,
/// quality/outcome and trace correlation needed to connect both paths without
/// putting identifiers on metric labels or spans.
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
    /// Unix timestamp in milliseconds.
    pub timestamp_unix_ms: u64,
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
        let trace_id = current_trace_context().map(|context| {
            context
                .trace_id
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
            timestamp_unix_ms,
        }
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
}
