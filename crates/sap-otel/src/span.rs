//! Span helpers that tag `tracing` spans with usage context.

use opentelemetry::KeyValue;
use sap_core::usage::{UsageContext, UsageLimits, flatten_metadata};

/// Builds the `OTel` attribute set for a run.
///
/// Always includes `run.id`; includes `external.id` only when the context
/// carries a non-empty external identifier; appends flattened `metadata` keys
/// (`.`-separated) as additional attributes.
#[must_use]
pub fn span_attrs(run_id: &str, ctx: &UsageContext) -> Vec<KeyValue> {
    let mut attrs = vec![KeyValue::new("run.id", run_id.to_string())];
    if let Some(external_id) = ctx.external_id.as_deref().filter(|e| !e.is_empty()) {
        attrs.push(KeyValue::new("external.id", external_id.to_string()));
    }
    if let Some(metadata) = &ctx.metadata {
        for (key, value) in flatten_metadata(metadata, &UsageLimits::default()) {
            attrs.push(KeyValue::new(key, value));
        }
    }
    attrs
}

/// Creates a `tracing::Span` carrying `run_id`, `external_id`, and the
/// caller-supplied `name`.
///
/// `tracing` span names must be `'static`, so the span itself is named
/// `sap.usage` and the requested name is recorded as the `name` field. Field
/// names use underscores (`run_id`, `external_id`) because `tracing` field
/// names cannot contain `.`. Flattened `metadata` keys are NOT embedded as
/// tracing fields for the same reason — obtain them as dotted `OTel` attributes
/// via [`span_attrs`] instead.
#[must_use]
pub fn span(name: &str, run_id: &str, ctx: &UsageContext) -> tracing::Span {
    let span = tracing::info_span!(
        "sap.usage",
        name = %name,
        run_id = %run_id,
        external_id = tracing::field::Empty,
    );
    if let Some(external_id) = ctx.external_id.as_deref().filter(|e| !e.is_empty()) {
        span.record("external_id", external_id);
    }
    span
}
