//! `BackendFactory` adapter registering `transcribe_cpp` models behind the pipeline.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use sap_processing::{
    AsrStage, BackendFactory, BackendKind, BackendOptions, BoundAsr, ModelBinding, ModelError,
    StageKind,
};

use crate::protocol::ModelSpec;
use crate::supervisor::{ChildCommand, GpuSupervisor, SupervisorConfig};
use crate::transcriber::GpuTranscriber;

/// Configuration for building a [`GpuBackendFactory`].
#[derive(Debug, Clone)]
pub struct GpuFactoryConfig {
    /// Child command and crash-recovery limits.
    pub supervisor: SupervisorConfig,
    /// Default compute backend requested from `transcribe-cpp`.
    pub backend: String,
    /// Optional exact device selector.
    pub device: Option<String>,
}

impl GpuFactoryConfig {
    /// Creates defaults for the supplied child command.
    #[must_use]
    pub fn new(command: ChildCommand) -> Self {
        Self {
            supervisor: SupervisorConfig::new(command),
            backend: "auto".into(),
            device: None,
        }
    }
}

/// Factory that lazily loads `transcribe_cpp` models into shared child processes.
pub struct GpuBackendFactory {
    supervisor: Arc<GpuSupervisor>,
    backend: String,
    device: Option<String>,
}

impl std::fmt::Debug for GpuBackendFactory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GpuBackendFactory")
            .field("supervisor", &self.supervisor)
            .field("backend", &self.backend)
            .field("device", &self.device)
            .finish()
    }
}

impl GpuBackendFactory {
    /// Creates a factory backed by one shared supervisor for all configured models.
    #[must_use]
    pub fn new(config: GpuFactoryConfig) -> Self {
        Self {
            supervisor: Arc::new(GpuSupervisor::new(config.supervisor)),
            backend: config.backend,
            device: config.device,
        }
    }

    /// Returns the shared supervisor used for health, metrics, and shutdown.
    #[must_use]
    pub fn supervisor(&self) -> Arc<GpuSupervisor> {
        self.supervisor.clone()
    }

    /// Ensures one `transcribe_cpp` binding is loaded in the shared supervisor.
    ///
    /// Used by pipeline builds and by failed-build rollback to restore a previous
    /// model version after a same-id upgrade fails partway through a build.
    ///
    /// # Errors
    ///
    /// Returns [`ModelError::BackendUnavailable`] when the binding is invalid or
    /// the supervisor cannot load it.
    pub async fn ensure_binding(
        &self,
        binding: &ModelBinding,
        weights_path: &Path,
    ) -> Result<(), ModelError> {
        self.validate_stage(binding, StageKind::Asr, None)?;
        let precision = binding.precision.clone().ok_or_else(|| {
            Self::unavailable(
                binding,
                StageKind::Asr,
                "transcribe_cpp models must declare a precision label",
            )
        })?;
        let spec = ModelSpec {
            id: binding.id.clone(),
            version: binding.version.clone(),
            precision,
            architecture: binding.architecture.clone(),
            weights_path: weights_path.to_path_buf(),
            backend: self.backend.clone(),
            device: self.device.clone(),
            gpu_memory_mb: binding.gpu_memory_mb,
        };
        self.supervisor
            .ensure_model(spec)
            .await
            .map_err(|error| Self::unavailable(binding, StageKind::Asr, error.to_string()))
    }

    fn unavailable(
        binding: &ModelBinding,
        stage: StageKind,
        message: impl Into<String>,
    ) -> ModelError {
        ModelError::BackendUnavailable {
            backend: BackendKind::TranscribeCpp,
            stage,
            id: binding.id.clone(),
            message: message.into(),
        }
    }
}

#[async_trait]
impl BackendFactory for GpuBackendFactory {
    fn kind(&self) -> BackendKind {
        BackendKind::TranscribeCpp
    }

    fn validate_stage(
        &self,
        binding: &ModelBinding,
        stage: StageKind,
        _url: Option<&str>,
    ) -> Result<(), ModelError> {
        if stage != StageKind::Asr {
            return Err(Self::unavailable(
                binding,
                stage,
                "the transcribe_cpp backend currently supports only the asr stage",
            ));
        }
        if binding.precision.as_deref().is_none_or(str::is_empty) {
            return Err(Self::unavailable(
                binding,
                stage,
                "transcribe_cpp models must declare a precision label",
            ));
        }
        if binding.gpu_memory_mb.is_none_or(|mb| mb == 0) {
            return Err(Self::unavailable(
                binding,
                stage,
                "transcribe_cpp models must declare gpu_memory_mb greater than zero",
            ));
        }
        Ok(())
    }

    async fn build_asr(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AsrStage>, ModelError> {
        self.validate_stage(&binding, StageKind::Asr, options.base_url.as_deref())?;
        let Some(weights_path) = options.weights_path.clone() else {
            return Err(Self::unavailable(
                &binding,
                StageKind::Asr,
                "transcribe_cpp backend requires a verified cached weights path; ensure pipeline weights are prepared before building",
            ));
        };
        self.ensure_binding(&binding, &weights_path).await?;
        let precision = binding.precision.clone().ok_or_else(|| {
            Self::unavailable(
                &binding,
                StageKind::Asr,
                "transcribe_cpp models must declare a precision label",
            )
        })?;
        let transcriber = GpuTranscriber::new(
            self.supervisor.clone(),
            binding.id.clone(),
            binding.version.clone(),
            precision,
            Some(format!("{}@{}", binding.id, binding.version)),
            &binding.capabilities.languages,
        );
        Ok(Box::new(BoundAsr::new(binding, Box::new(transcriber))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::{CompliancePolicy, ModelManifest, StageKind};

    fn binding() -> ModelBinding {
        let manifest = ModelManifest::parse(
            r#"
schema = 1
id = "qwen3-asr"
version = "1.7.0"
precision = "q4_k_m"
gpu_memory_mb = 8192
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/qwen3-asr.gguf"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
        )
        .unwrap();
        let _ = CompliancePolicy::default();
        manifest.binding()
    }

    #[test]
    fn validates_only_transcribe_cpp_asr_stage() {
        let factory = GpuBackendFactory::new(GpuFactoryConfig::new(ChildCommand::new(
            "/bin/false",
            vec![],
        )));
        factory
            .validate_stage(&binding(), StageKind::Asr, None)
            .unwrap();
        let error = factory
            .validate_stage(&binding(), StageKind::Diarization, None)
            .unwrap_err();
        assert!(error.to_string().contains("only the asr stage"), "{error}");
    }

    #[tokio::test]
    async fn build_requires_verified_weights_path() {
        let factory = GpuBackendFactory::new(GpuFactoryConfig::new(ChildCommand::new(
            "/bin/false",
            vec![],
        )));
        let error = factory
            .build_asr(binding(), &BackendOptions::default())
            .await
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("verified cached weights path"),
            "{error}"
        );
    }
}
