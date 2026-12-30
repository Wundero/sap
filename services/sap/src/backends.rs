//! Built-in backend registry for this server build.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sap_processing::{
    AsrStage, BackendFactory, BackendKind, BackendOptions, BackendRegistry, ModelBinding,
    ModelError, StageKind,
};

const DEFAULT_QUEUE_TIMEOUT_MS: u64 = 30_000;

/// Creates the backend registry with HTTP sidecars and the in-process native backends.
///
/// Candle: `SAP_CANDLE_CONCURRENCY`, `SAP_CANDLE_QUEUE_TIMEOUT_MS`.
/// tinyasr: `SAP_TINYASR_CONCURRENCY`, `SAP_TINYASR_QUEUE_TIMEOUT_MS`,
/// `SAP_TINYASR_THREADS`, `SAP_TINYASR_MAX_PACKS`.
pub(crate) fn registry() -> BackendRegistry {
    let mut backends = BackendRegistry::with_sidecar();
    let candle_concurrency = positive_env("SAP_CANDLE_CONCURRENCY", 1);
    let candle_queue_timeout = env_u64("SAP_CANDLE_QUEUE_TIMEOUT_MS")
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_QUEUE_TIMEOUT_MS);
    let candle = sap_candle::CandleBackendFactory::new().with_limits(
        candle_concurrency,
        Duration::from_millis(candle_queue_timeout),
    );
    let tinyasr = sap_tinyasr::TinyAsrBackendFactory::new()
        .with_limits(
            positive_env("SAP_TINYASR_CONCURRENCY", 1),
            Duration::from_millis(
                env_u64("SAP_TINYASR_QUEUE_TIMEOUT_MS")
                    .filter(|value| *value > 0)
                    .unwrap_or(DEFAULT_QUEUE_TIMEOUT_MS),
            ),
        )
        .with_worker_threads(positive_env("SAP_TINYASR_THREADS", 1))
        .with_max_loaded_packs(positive_env("SAP_TINYASR_MAX_PACKS", 1));
    backends.register(Arc::new(NativeBackendFactory { candle, tinyasr }));
    backends
}

struct NativeBackendFactory {
    candle: sap_candle::CandleBackendFactory,
    tinyasr: sap_tinyasr::TinyAsrBackendFactory,
}

impl NativeBackendFactory {
    fn unsupported_architecture(
        binding: &ModelBinding,
        stage: StageKind,
        message: String,
    ) -> ModelError {
        ModelError::BackendUnavailable {
            backend: BackendKind::Native,
            stage,
            id: binding.id.clone(),
            message,
        }
    }

    fn architecture_error(&self, binding: &ModelBinding, stage: StageKind) -> ModelError {
        match binding.architecture.as_deref() {
            Some(other) => Self::unsupported_architecture(
                binding,
                stage,
                format!(
                    "the native backend does not implement architecture '{other}'; currently supported: whisper, tinyasr"
                ),
            ),
            None => Self::unsupported_architecture(
                binding,
                stage,
                "native models must declare architecture = \"whisper\" or \"tinyasr\" in their manifest".into(),
            ),
        }
    }
}

#[async_trait]
impl BackendFactory for NativeBackendFactory {
    fn kind(&self) -> BackendKind {
        BackendKind::Native
    }

    fn validate_stage(
        &self,
        binding: &ModelBinding,
        stage: StageKind,
        url: Option<&str>,
    ) -> Result<(), ModelError> {
        match binding.architecture.as_deref() {
            Some("whisper") => self.candle.validate_stage(binding, stage, url),
            Some("tinyasr") => self.tinyasr.validate_stage(binding, stage, url),
            _ => Err(self.architecture_error(binding, stage)),
        }
    }

    async fn build_asr(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AsrStage>, ModelError> {
        match binding.architecture.as_deref() {
            Some("whisper") => self.candle.build_asr(binding, options).await,
            Some("tinyasr") => self.tinyasr.build_asr(binding, options).await,
            _ => Err(self.architecture_error(&binding, StageKind::Asr)),
        }
    }
}

fn positive_env(name: &str, default: usize) -> usize {
    env_u64(name)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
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
    use sap_processing::{BackendKind, CompliancePolicy, ModelManifest, ModelRegistry, StageKind};

    fn binding(architecture: Option<&str>) -> sap_processing::ModelBinding {
        let architecture = architecture
            .map(|value| format!("architecture = \"{value}\"\n"))
            .unwrap_or_default();
        let manifest = ModelManifest::parse(&format!(
            r#"
schema = 1
id = "native-test"
version = "1.0.0"
backend = "native"
{architecture}
[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/native-test.tar"
sha256 = "{}"
"#,
            "a".repeat(64)
        ))
        .unwrap();
        ModelRegistry::from_manifests(vec![manifest.clone()], CompliancePolicy::default()).unwrap();
        manifest.binding()
    }

    #[test]
    fn registry_contains_sidecar_and_native_backends() {
        let backends = registry();
        assert!(backends.factory(BackendKind::Sidecar).is_some());
        assert!(backends.factory(BackendKind::Native).is_some());
    }

    #[test]
    fn native_factory_dispatches_by_architecture() {
        let backends = registry();
        backends
            .validate_stage(&binding(Some("whisper")), StageKind::Asr, None)
            .unwrap();
        backends
            .validate_stage(&binding(Some("tinyasr")), StageKind::Asr, None)
            .unwrap();
        let error = backends
            .validate_stage(&binding(Some("other")), StageKind::Asr, None)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not implement architecture")
        );
        assert!(error.to_string().contains("tinyasr"), "{error}");
        let error = backends
            .validate_stage(&binding(None), StageKind::Asr, None)
            .unwrap_err();
        assert!(error.to_string().contains("must declare architecture"));
    }
}
