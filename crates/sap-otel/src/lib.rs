//! OpenTelemetry SDK initialization, tracing subscriber wiring, and usage
//! metric instruments for SAP services.
//!
//! [`init`] builds and installs the three OTLP providers (traces, metrics,
//! logs), registers them globally, and wires a `tracing` subscriber so spans
//! become `OTel` spans and events become `OTel` logs. [`UsageMeter`] exposes the
//! usage instruments; [`span`] / [`span_attrs`] tag spans and records with the
//! run and external identifiers plus flattened metadata.

mod meter;
mod span;

use std::sync::OnceLock;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::{LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

pub use meter::UsageMeter;
pub use sap_core::usage::{UsageContext, flatten_metadata};
pub use span::{span, span_attrs};

/// Process-wide usage meter, initialized on first use.
///
/// Call [`init`] before the first call so the meter is backed by the
/// configured provider; without init the instruments are no-ops. Handlers
/// reuse this handle instead of rebuilding instruments per message (which
/// would re-register the observable gauge callback each time).
#[must_use]
pub fn usage_meter() -> &'static UsageMeter {
    static METER: OnceLock<UsageMeter> = OnceLock::new();
    METER.get_or_init(UsageMeter::new)
}

/// Default OTLP HTTP endpoint when `OTEL_EXPORTER_OTLP_ENDPOINT` is unset.
const DEFAULT_ENDPOINT: &str = "http://vector:4318";
/// Environment variable gating the whole OpenTelemetry SDK.
const SDK_DISABLED_ENV: &str = "OTEL_SDK_DISABLED";
/// Environment variable selecting the OTLP HTTP endpoint.
const ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
/// Environment variable overriding the service name.
const SERVICE_NAME_ENV: &str = "OTEL_SERVICE_NAME";

/// Errors produced while initializing OpenTelemetry providers.
#[derive(Debug, thiserror::Error)]
pub enum OtelError {
    /// Failed to build one of the OTLP exporters.
    #[error("failed to build OTLP exporter: {0}")]
    Exporter(String),
}

/// Initializes the OpenTelemetry providers and the `tracing` subscriber for one
/// service.
///
/// Reads `OTEL_EXPORTER_OTLP_ENDPOINT` (default `http://vector:4318`),
/// `OTEL_SERVICE_NAME` (overrides `service_name`), and `OTEL_SDK_DISABLED`
/// (case-insensitive `true`). When the SDK is disabled, only the `fmt` +
/// `EnvFilter` subscriber is installed and the returned guard carries no
/// providers, so every recording is a no-op.
///
/// The subscriber is installed at most once per process via `try_init`; if a
/// subscriber is already registered the OpenTelemetry layers are skipped and
/// this only logs a warning (services that install their own subscriber do not
/// crash).
///
/// # Errors
///
/// Returns [`OtelError::Exporter`] if any OTLP exporter cannot be constructed
/// (for example when the configured endpoint is unusable).
pub fn init(service_name: &str) -> Result<OtelGuard, OtelError> {
    if is_sdk_disabled() {
        install_disabled_subscriber();
        return Ok(OtelGuard::disabled());
    }

    let service_name = resolve_service_name(service_name);
    let endpoint = endpoint_from_env();

    let resource = Resource::builder().with_service_name(service_name).build();

    // Register the meter provider before building the logger provider so the
    // logger's internal batch processor observes a real meter (not a no-op).
    let meter_provider = build_meter_provider(&resource, &endpoint)?;
    opentelemetry::global::set_meter_provider(meter_provider.clone());
    let logger_provider = build_logger_provider(&resource, &endpoint)?;
    let tracer_provider = build_tracer_provider(&resource, &endpoint)?;
    opentelemetry::global::set_tracer_provider(tracer_provider.clone());

    install_otel_subscriber(&tracer_provider, &logger_provider);

    Ok(OtelGuard {
        tracer: Some(tracer_provider),
        meter: Some(meter_provider),
        logger: Some(logger_provider),
    })
}

/// Owns the OpenTelemetry providers for the lifetime of the process.
///
/// Dropping the guard flushes and shuts down all three providers so buffered
/// telemetry is exported before process exit.
pub struct OtelGuard {
    tracer: Option<SdkTracerProvider>,
    meter: Option<SdkMeterProvider>,
    logger: Option<SdkLoggerProvider>,
}

impl OtelGuard {
    /// Builds a guard that owns no providers (SDK disabled).
    const fn disabled() -> Self {
        Self {
            tracer: None,
            meter: None,
            logger: None,
        }
    }

    /// Builds a [`UsageMeter`] from the global meter provider.
    #[must_use]
    pub fn usage_meter(&self) -> UsageMeter {
        UsageMeter::new()
    }

    /// Flushes all buffered telemetry without shutting the providers down.
    pub fn force_flush(&self) {
        if let Some(provider) = &self.tracer {
            let _ = provider.force_flush();
        }
        if let Some(provider) = &self.meter {
            let _ = provider.force_flush();
        }
        if let Some(provider) = &self.logger {
            let _ = provider.force_flush();
        }
    }
}

impl Drop for OtelGuard {
    fn drop(&mut self) {
        self.force_flush();
        if let Some(provider) = &self.tracer {
            let _ = provider.shutdown();
        }
        if let Some(provider) = &self.meter {
            let _ = provider.shutdown();
        }
        if let Some(provider) = &self.logger {
            let _ = provider.shutdown();
        }
    }
}

/// Builds the trace exporter and provider.
fn build_tracer_provider(
    resource: &Resource,
    endpoint: &str,
) -> Result<SdkTracerProvider, OtelError> {
    let exporter = SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .build()
        .map_err(|err| OtelError::Exporter(err.to_string()))?;
    Ok(SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(resource.clone())
        .build())
}

/// Builds the metric exporter and provider.
fn build_meter_provider(
    resource: &Resource,
    endpoint: &str,
) -> Result<SdkMeterProvider, OtelError> {
    let exporter = MetricExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .build()
        .map_err(|err| OtelError::Exporter(err.to_string()))?;
    Ok(SdkMeterProvider::builder()
        .with_periodic_exporter(exporter)
        .with_resource(resource.clone())
        .build())
}

/// Builds the log exporter and provider.
fn build_logger_provider(
    resource: &Resource,
    endpoint: &str,
) -> Result<SdkLoggerProvider, OtelError> {
    let exporter = LogExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .build()
        .map_err(|err| OtelError::Exporter(err.to_string()))?;
    Ok(SdkLoggerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(resource.clone())
        .build())
}

/// Installs the full `tracing` subscriber: `fmt` + `OTel` trace + `OTel` log layers.
fn install_otel_subscriber(
    tracer_provider: &SdkTracerProvider,
    logger_provider: &SdkLoggerProvider,
) {
    let tracer = tracer_provider.tracer("sap");
    let trace_layer = tracing_opentelemetry::layer().with_tracer(tracer);
    let log_layer = OpenTelemetryTracingBridge::new(logger_provider).with_filter(env_filter());
    let fmt_layer = tracing_subscriber::fmt::layer().with_filter(env_filter());

    let subscriber = tracing_subscriber::registry()
        .with(fmt_layer)
        .with(trace_layer)
        .with(log_layer);

    if let Err(err) = subscriber.try_init() {
        tracing::warn!(%err, "tracing subscriber already initialized; OpenTelemetry layers skipped");
    }
}

/// Installs a `fmt` + `EnvFilter` subscriber only (SDK disabled path).
fn install_disabled_subscriber() {
    let subscriber = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(env_filter()));

    if let Err(err) = subscriber.try_init() {
        tracing::warn!(%err, "tracing subscriber already initialized; fmt layer skipped");
    }
}

/// Builds the process `EnvFilter`: `RUST_LOG` (or `info`) plus directives that
/// silence OpenTelemetry exporter self-telemetry.
fn env_filter() -> EnvFilter {
    let mut filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    for directive in ["hyper=off", "tonic=off", "reqwest=off", "h2=off"] {
        if let Ok(directive) = directive.parse() {
            filter = filter.add_directive(directive);
        }
    }
    filter
}

/// Returns `true` when `OTEL_SDK_DISABLED` is set to a case-insensitive "true".
fn is_sdk_disabled() -> bool {
    std::env::var(SDK_DISABLED_ENV).is_ok_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

/// Resolves the OTLP HTTP endpoint from the environment or a default.
fn endpoint_from_env() -> String {
    std::env::var(ENDPOINT_ENV).unwrap_or_else(|_| DEFAULT_ENDPOINT.to_string())
}

/// Resolves the service name, honouring `OTEL_SERVICE_NAME` over the argument.
fn resolve_service_name(fallback: &str) -> String {
    std::env::var(SERVICE_NAME_ENV).unwrap_or_else(|_| fallback.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Serializes tests that mutate process-global environment variables.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[allow(unsafe_code)]
    fn set_var(key: &str, value: &str) {
        unsafe { std::env::set_var(key, value) };
    }

    #[allow(unsafe_code)]
    fn remove_var(key: &str) {
        unsafe { std::env::remove_var(key) };
    }

    #[test]
    fn init_disabled_returns_ok_and_records_without_panic() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_var("OTEL_SDK_DISABLED", "true");

        let guard = init("test-service").expect("disabled init must succeed");
        let meter = guard.usage_meter();
        let ctx = UsageContext {
            external_id: Some("ext-1".to_string()),
            metadata: Some(serde_json::json!({ "customer": { "tier": "gold" } })),
        };

        meter.record_llm("run-1", &ctx, 10, 2, 5, Duration::from_secs(1));
        meter.record_model(
            "run-1",
            &ctx,
            "whisper",
            "v2",
            1.5,
            8000,
            Duration::from_secs(2),
        );
        meter.record_stage("run-1", &ctx, "align", Duration::from_millis(10));
        meter.record_pipeline_duration("run-1", &ctx, Duration::from_secs(3));
        meter.record_queue_wait("run-1", &ctx, Duration::from_millis(5));
        meter.record_escalations("run-1", &ctx, 2);
        meter.record_failure("run-1", &ctx);
        meter.record_turn("run-1", &ctx);
        meter.record_usage_write_failure("run-1", &ctx);
        meter.set_active_runs(5);

        remove_var("OTEL_SDK_DISABLED");
    }

    #[test]
    fn span_builds_without_panic() {
        let ctx = UsageContext {
            external_id: Some("ext-2".to_string()),
            metadata: None,
        };
        let _span = span("test.span", "run-2", &ctx);
    }

    #[test]
    fn span_attrs_includes_external_id_only_when_set() {
        let with_ext = UsageContext {
            external_id: Some("ext-3".to_string()),
            metadata: None,
        };
        let attrs = span_attrs("run-3", &with_ext);
        assert!(attrs.iter().any(|kv| kv.key.as_str() == "external.id"));

        let without_ext = UsageContext::default();
        let attrs = span_attrs("run-3", &without_ext);
        assert!(attrs.iter().all(|kv| kv.key.as_str() != "external.id"));
    }
}
