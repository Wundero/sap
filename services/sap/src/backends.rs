//! Built-in backend registry for this server build.

use std::sync::Arc;
use std::time::Duration;

use sap_processing::BackendRegistry;

const DEFAULT_QUEUE_TIMEOUT_MS: u64 = 30_000;

/// Creates the backend registry with HTTP sidecars and the in-process Candle backend.
///
/// `SAP_CANDLE_CONCURRENCY` bounds in-flight in-process inference and
/// `SAP_CANDLE_QUEUE_TIMEOUT_MS` bounds how long live/worker calls wait for a permit.
pub(crate) fn registry() -> BackendRegistry {
    let mut backends = BackendRegistry::with_sidecar();
    let max_concurrency = env_u64("SAP_CANDLE_CONCURRENCY")
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or(1);
    let queue_timeout_ms = env_u64("SAP_CANDLE_QUEUE_TIMEOUT_MS")
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_QUEUE_TIMEOUT_MS);
    let factory = sap_candle::CandleBackendFactory::new()
        .with_limits(max_concurrency, Duration::from_millis(queue_timeout_ms));
    backends.register(Arc::new(factory));
    backends
}

fn env_u64(name: &str) -> Option<u64> {
    let value = std::env::var(name).ok()?;
    match value.trim().parse() {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            tracing::warn!(%name, %error, "ignoring invalid numeric environment value");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::BackendKind;

    #[test]
    fn registry_contains_sidecar_and_native_backends() {
        let backends = registry();
        assert!(backends.factory(BackendKind::Sidecar).is_some());
        assert!(backends.factory(BackendKind::Native).is_some());
    }
}
