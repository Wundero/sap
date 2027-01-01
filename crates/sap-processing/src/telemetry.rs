//! Re-exports shared model call telemetry helpers.

use sap_telemetry::ModelUsageReport;
pub(crate) use sap_telemetry::model_call::{ModelCall, audio_seconds};

/// Parses a `usage` object from a model-service error response body.
pub(crate) async fn error_usage(response: reqwest::Response) -> Option<ModelUsageReport> {
    let bytes = response.bytes().await.ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let usage = value.get("usage")?;
    serde_json::from_value(usage.clone()).ok()
}
