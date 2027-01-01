//! Reloadable runtime snapshots for the configured model pipeline.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use sap_cluster::ModelKey;
use sap_domain::{JobId, ModelPurpose, ResourceOwner, SessionId};
use sap_gpu_worker::{GpuBackendFactory, GpuHealthSnapshot};
use sap_processing::{
    AudioInput, BackendRegistry, BuiltPipeline, ComplianceRequirements, ConfidenceConfig,
    DeploymentCompliance, LoudnessConfig, ModelBinding, ModelCache, ModelError, ModelInfo,
    ModelRegistry, PipelineSpec, StageStore, TranscribeError, TranscribePolicy, Transcriber,
    TranscriptionOutput, ValidatedPipeline, ensure_model_provenance, prepare_pipeline_weights,
};
use sap_store::{NewAdminShadowResult, Store};
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

use crate::config::{GpuWorkerConfig, ModelPipelineConfig};
use crate::upload::sha256_hex;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PermitKey {
    requirements: ComplianceRequirements,
    allowed_models: Vec<String>,
}

/// Mutable per-process pipeline parameters applied from runtime settings.
#[derive(Clone)]
struct PipelineRuntimeSettings {
    spec: PipelineSpec,
    window_ms: u64,
    confidence: ConfidenceConfig,
    speech_second_check: LoudnessConfig,
    filter_invented_text: bool,
}

impl PipelineRuntimeSettings {
    fn from_config(config: &ModelPipelineConfig) -> Self {
        Self {
            spec: config.spec.clone(),
            window_ms: config.window_ms,
            confidence: config.confidence.clone(),
            speech_second_check: config.speech_second_check,
            filter_invented_text: config.filter_invented_text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GpuBindingKey {
    id: String,
    version: String,
    precision: Option<String>,
}

impl GpuBindingKey {
    fn from_binding(binding: &ModelBinding) -> Self {
        Self {
            id: binding.id.clone(),
            version: binding.version.clone(),
            precision: binding.precision.clone(),
        }
    }
}

#[derive(Debug, Default)]
struct GpuActivity {
    generation: u64,
    gpu_bindings: BTreeSet<GpuBindingKey>,
    unloading: BTreeSet<String>,
}

fn gpu_binding_keys(pipeline: &ValidatedPipeline) -> BTreeSet<GpuBindingKey> {
    pipeline
        .model_bindings()
        .into_iter()
        .filter(|binding| binding.backend == sap_processing::BackendKind::TranscribeCpp)
        .map(GpuBindingKey::from_binding)
        .collect()
}

/// Holds the active immutable pipeline snapshot and observes manifest changes.
///
/// In standalone mode the full pipeline is built eagerly. In cluster-managed mode
/// models are loaded and unloaded through `load_model`/`unload_model` and the full
/// pipeline snapshot exists only while every pipeline model is loaded.
pub struct ModelPipelineRuntime {
    config: ModelPipelineConfig,
    runtime: std::sync::RwLock<PipelineRuntimeSettings>,
    cache: Arc<ModelCache>,
    backends: Arc<BackendRegistry>,
    gpu_factory: Arc<GpuBackendFactory>,
    gpu_activity: Arc<StdMutex<GpuActivity>>,
    gpu_lifecycle: Arc<tokio::sync::RwLock<()>>,
    shutdown: tokio::sync::watch::Sender<bool>,
    internal_token: Option<String>,
    current: RwLock<Option<Arc<BuiltPipeline>>>,
    permitted: RwLock<HashMap<PermitKey, (String, Arc<BuiltPipeline>)>>,
    registry: RwLock<ModelRegistry>,
    pipeline: RwLock<ValidatedPipeline>,
    stamp: RwLock<String>,
    reload_lock: Mutex<()>,
    compliance: DeploymentCompliance,
    supports_source: AtomicBool,
    loaded: RwLock<BTreeSet<ModelKey>>,
    weights: RwLock<BTreeMap<String, PathBuf>>,
    operations: Mutex<()>,
    managed: bool,
}

impl ModelPipelineRuntime {
    /// Loads manifests, fetches and verifies weights, and builds the initial pipeline.
    pub async fn load(
        config: ModelPipelineConfig,
        internal_token: Option<String>,
        compliance: DeploymentCompliance,
    ) -> Result<Self, ModelError> {
        Self::load_internal(config, internal_token, compliance, false).await
    }

    /// Validates manifests and pipeline without fetching weights or building models.
    ///
    /// Used when cluster placement decides which models this node loads.
    pub async fn load_managed(
        config: ModelPipelineConfig,
        internal_token: Option<String>,
        compliance: DeploymentCompliance,
    ) -> Result<Self, ModelError> {
        Self::load_internal(config, internal_token, compliance, true).await
    }

    #[cfg(test)]
    pub(crate) async fn load_for_test(
        config: ModelPipelineConfig,
        compliance: DeploymentCompliance,
        gpu_factory: Arc<GpuBackendFactory>,
        cache: Arc<ModelCache>,
    ) -> Result<Self, ModelError> {
        Self::load_internal_with_factory(
            config,
            None,
            compliance,
            false,
            Some(gpu_factory),
            Some(cache),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn load_managed_for_test(
        config: ModelPipelineConfig,
        compliance: DeploymentCompliance,
        gpu_factory: Arc<GpuBackendFactory>,
        cache: Arc<ModelCache>,
    ) -> Result<Self, ModelError> {
        Self::load_internal_with_factory(
            config,
            None,
            compliance,
            true,
            Some(gpu_factory),
            Some(cache),
        )
        .await
    }

    async fn load_internal(
        config: ModelPipelineConfig,
        internal_token: Option<String>,
        compliance: DeploymentCompliance,
        managed: bool,
    ) -> Result<Self, ModelError> {
        Self::load_internal_with_factory(config, internal_token, compliance, managed, None, None)
            .await
    }

    async fn load_internal_with_factory(
        config: ModelPipelineConfig,
        internal_token: Option<String>,
        compliance: DeploymentCompliance,
        managed: bool,
        gpu_factory_override: Option<Arc<GpuBackendFactory>>,
        cache_override: Option<Arc<ModelCache>>,
    ) -> Result<Self, ModelError> {
        let cache = match cache_override {
            Some(cache) => cache,
            None => Arc::new(ModelCache::from_s3(&config.cache_dir, &config.s3)?),
        };
        let (backends, gpu_factory) = match gpu_factory_override {
            Some(factory) => {
                let backends = crate::backends::registry_with_factory(factory.clone());
                (backends, factory)
            }
            None => crate::backends::registry_with_gpu(&config.gpu_worker),
        };
        let backends = Arc::new(backends);
        let registry = ModelRegistry::load_paths(&config.manifests, config.compliance)?;
        let pipeline = ValidatedPipeline::from_spec(&config.spec, &registry, &backends)?;
        if config.worker_role {
            validate_gpu_memory(&pipeline, available_gpu_memory_mb(&config.gpu_worker))?;
        }
        let stamp = manifest_stamp(&config.manifests)?;
        let (current, weights, loaded, supports_source) = if managed {
            (None, BTreeMap::new(), BTreeSet::new(), false)
        } else {
            let weights = prepare_pipeline_weights(&pipeline, &cache).await?;
            let built = pipeline
                .build_with_weights_and_settings_and_filter_and_batch(
                    &backends,
                    internal_token.as_deref(),
                    config.window_ms,
                    &weights,
                    &config.confidence,
                    &config.speech_second_check,
                    config.filter_invented_text,
                    &config.asr_batch,
                )
                .await?;
            let supports_source = built.transcriber.supports_source();
            (
                Some(Arc::new(built)),
                weights,
                pipeline_model_keys(&pipeline),
                supports_source,
            )
        };
        let runtime_settings = PipelineRuntimeSettings::from_config(&config);
        let gpu_activity = Arc::new(StdMutex::new(GpuActivity {
            generation: 1,
            gpu_bindings: gpu_binding_keys(&pipeline),
            unloading: BTreeSet::new(),
        }));
        let (shutdown, _) = tokio::sync::watch::channel(false);
        Ok(Self {
            config,
            runtime: std::sync::RwLock::new(runtime_settings),
            cache,
            backends,
            gpu_factory,
            gpu_activity,
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown,
            internal_token,
            current: RwLock::new(current),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            pipeline: RwLock::new(pipeline),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance,
            supports_source: AtomicBool::new(supports_source),
            loaded: RwLock::new(loaded),
            weights: RwLock::new(weights),
            operations: Mutex::new(()),
            managed,
        })
    }

    /// Returns the current ready snapshot, or an error when models are not fully loaded.
    pub async fn current_snapshot(&self) -> Result<Arc<BuiltPipeline>, ModelError> {
        if let Err(error) = self.refresh_if_changed().await {
            tracing::warn!(%error, "model pipeline reload failed; keeping the previous snapshot");
        }
        if let Some(current) = self.current.read().await.clone() {
            return Ok(current);
        }
        let required = self.required_models().await;
        let loaded = self.loaded.read().await.clone();
        let missing = required
            .difference(&loaded)
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        Err(ModelError::InvalidPipeline(format!(
            "model pipeline is not loaded on this node (missing: {})",
            if missing.is_empty() {
                "unknown".to_owned()
            } else {
                missing.join(", ")
            }
        )))
    }

    /// Returns the current ready snapshot without awaiting the reload lock.
    #[must_use]
    pub fn try_current_snapshot(&self) -> Option<Arc<BuiltPipeline>> {
        self.current.try_read().ok().and_then(|guard| guard.clone())
    }

    /// Returns the deployment default compliance requirements.
    #[must_use]
    pub const fn default_requirements(&self) -> ComplianceRequirements {
        self.compliance.default_requirements()
    }

    /// Returns the configured worker window bound in milliseconds.
    #[must_use]
    pub fn window_ms(&self) -> u64 {
        self.runtime
            .read()
            .map(|settings| settings.window_ms)
            .unwrap_or(self.config.window_ms)
    }

    /// Returns the current runtime pipeline parameters for settings serialization.
    #[must_use]
    pub fn runtime_settings(&self) -> Value {
        let runtime = self.runtime.read().ok();
        let spec = runtime
            .as_ref()
            .map_or(&self.config.spec, |settings| &settings.spec);
        let window_ms = runtime
            .as_ref()
            .map_or(self.config.window_ms, |settings| settings.window_ms);
        let confidence = runtime
            .as_ref()
            .map_or(&self.config.confidence, |settings| &settings.confidence);
        let second_check = runtime
            .as_ref()
            .map_or(&self.config.speech_second_check, |settings| {
                &settings.speech_second_check
            });
        let filter_invented_text = runtime
            .as_ref()
            .map_or(self.config.filter_invented_text, |settings| {
                settings.filter_invented_text
            });
        serde_json::json!({
            "pipeline": spec,
            "window_ms": window_ms,
            "confidence": confidence,
            "second_check": second_check,
            "filter_invented_text": filter_invented_text,
        })
    }

    #[cfg(test)]
    fn set_test_spec(&mut self, spec: PipelineSpec) {
        self.config.spec = spec.clone();
        if let Ok(mut runtime) = self.runtime.write() {
            runtime.spec = spec;
        }
    }

    /// Returns the registered model manifests currently known to this node.
    pub async fn known_models(&self) -> Vec<ModelBinding> {
        let registry = self.registry.read().await;
        registry.iter().map(ModelBinding::from).collect()
    }

    /// Validates a candidate pipeline specification against refreshed manifests.
    pub async fn validate_runtime_pipeline(
        &self,
        spec: &PipelineSpec,
    ) -> Result<ValidatedPipeline, ModelError> {
        let registry = {
            let current = self.registry.read().await;
            current.refresh(&self.config.manifests)?
        };
        ValidatedPipeline::from_spec(spec, &registry, &self.backends)
    }

    /// Validates and atomically applies new pipeline/runtime parameters for later work.
    pub async fn apply_runtime_settings(
        &self,
        spec: PipelineSpec,
        window_ms: u64,
        confidence: ConfidenceConfig,
        speech_second_check: LoudnessConfig,
        filter_invented_text: bool,
    ) -> Result<(), ModelError> {
        confidence.validate().map_err(ModelError::InvalidPipeline)?;
        speech_second_check
            .validate()
            .map_err(ModelError::InvalidPipeline)?;
        let _guard = self.reload_lock.lock().await;
        let _operations = self.operations.lock().await;
        let registry = {
            let current = self.registry.read().await;
            current.refresh(&self.config.manifests)?
        };
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &self.backends)?;
        if self.config.worker_role {
            validate_gpu_memory(&pipeline, available_gpu_memory_mb(&self.config.gpu_worker))?;
        }
        if self.managed {
            let keep: BTreeSet<ModelKey> = self
                .loaded
                .read()
                .await
                .intersection(&pipeline_model_keys(&pipeline))
                .cloned()
                .collect();
            *self.loaded.write().await = keep;
            *self.registry.write().await = registry;
            *self.pipeline.write().await = pipeline.clone();
            {
                let mut runtime = self
                    .runtime
                    .write()
                    .map_err(|_| ModelError::InvalidPipeline("settings lock poisoned".into()))?;
                runtime.spec = spec.clone();
                runtime.window_ms = window_ms;
                runtime.confidence = confidence.clone();
                runtime.speech_second_check = speech_second_check;
                runtime.filter_invented_text = filter_invented_text;
            }
            self.advance_gpu_generation(&pipeline);
            self.rebuild_if_complete_locked(&pipeline).await?;
        } else {
            let weights = prepare_pipeline_weights(&pipeline, &self.cache).await?;
            let previous = self.current.read().await.clone();
            let weights_before = self.weights.read().await.clone();
            let health_before = self.gpu_factory.supervisor().health_snapshot();
            let built = {
                let _lifecycle = self.acquire_gpu_build_lock().await;
                pipeline
                    .build_with_weights_and_settings_and_filter_and_batch(
                        &self.backends,
                        self.internal_token.as_deref(),
                        window_ms,
                        &weights,
                        &confidence,
                        &speech_second_check,
                        filter_invented_text,
                        &self.config.asr_batch,
                    )
                    .await
            };
            let built = match built {
                Ok(built) => built,
                Err(error) => {
                    self.rollback_failed_gpu_build(
                        previous.as_ref().map(|snapshot| &snapshot.bindings),
                        &pipeline,
                        &health_before,
                        &weights_before,
                    )
                    .await;
                    return Err(error);
                }
            };
            let departures = previous
                .as_ref()
                .map(|previous| gpu_model_departures(&previous.bindings, &built.bindings))
                .unwrap_or_default();
            if let Some(previous) = &previous {
                self.retire_removed_weights(&previous.bindings, &built.bindings)
                    .await;
            }
            let loaded = pipeline_model_keys(&pipeline);
            *self.registry.write().await = registry;
            *self.pipeline.write().await = pipeline.clone();
            *self.weights.write().await = weights;
            *self.loaded.write().await = loaded;
            self.supports_source
                .store(built.transcriber.supports_source(), Ordering::Relaxed);
            {
                let mut runtime = self
                    .runtime
                    .write()
                    .map_err(|_| ModelError::InvalidPipeline("settings lock poisoned".into()))?;
                runtime.spec = spec;
                runtime.window_ms = window_ms;
                runtime.confidence = confidence;
                runtime.speech_second_check = speech_second_check;
                runtime.filter_invented_text = filter_invented_text;
            }
            *self.current.write().await = Some(Arc::new(built));
            let generation = self.advance_gpu_generation(&pipeline);
            self.retire_removed_gpu_models(departures, generation)?;
        }
        *self.permitted.write().await = HashMap::new();
        *self.stamp.write().await = manifest_stamp(&self.config.manifests)?;
        Ok(())
    }

    /// Returns whether any shadow model is configured and could need raw audio bytes.
    pub async fn has_shadow_models(&self) -> bool {
        !self.pipeline.read().await.shadow.is_empty()
    }

    /// Returns the current snapshot, reloading it first when manifests changed.
    ///
    /// Panics if cluster-managed models are not fully loaded; server callers use
    /// [`Self::current_snapshot`] instead.
    pub async fn current(&self) -> Arc<BuiltPipeline> {
        self.current_snapshot()
            .await
            .expect("model pipeline is not loaded; use current_snapshot")
    }

    /// Returns the immutable model keys required by the validated pipeline.
    pub async fn required_models(&self) -> BTreeSet<ModelKey> {
        let pipeline = self.pipeline.read().await;
        pipeline_model_keys(&pipeline)
    }

    /// Returns all registered manifests for safe admin reads.
    pub async fn manifests(&self) -> Vec<sap_processing::ModelManifest> {
        self.registry.read().await.iter().cloned().collect()
    }

    /// Returns the directory holding the active manifest for a model.
    pub fn manifest_dir_for(&self, model_id: &str) -> Option<PathBuf> {
        for path in &self.config.manifests {
            if let Ok(manifest) = sap_processing::ModelManifest::load(path)
                && manifest.id == model_id
            {
                return Some(
                    path.parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
                );
            }
        }
        self.config.manifests.first().map(|path| {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        })
    }

    /// Validates a candidate manifest against licence policy and the configured pipeline.
    pub async fn validate_manifest(
        &self,
        candidate: &sap_processing::ModelManifest,
    ) -> Result<(), ModelError> {
        let mut manifests: Vec<_> = self.registry.read().await.iter().cloned().collect();
        if let Some(existing) = manifests
            .iter_mut()
            .find(|manifest| manifest.id == candidate.id)
        {
            *existing = candidate.clone();
        } else {
            manifests.push(candidate.clone());
        }
        let registry = ModelRegistry::from_manifests(manifests, self.config.compliance)?;
        registry.ensure_commercial_use(candidate)?;
        ValidatedPipeline::from_spec(&self.config.spec, &registry, &self.backends)?;
        Ok(())
    }

    /// Returns the models currently loaded and ready on this node.
    pub async fn loaded_models(&self) -> BTreeSet<ModelKey> {
        self.loaded.read().await.clone()
    }

    /// Returns whether the configured pipeline is fully loaded and ready to run.
    pub async fn is_ready(&self) -> bool {
        let required = {
            let pipeline = self.pipeline.read().await;
            pipeline_model_keys(&pipeline)
        };
        if self.current.read().await.is_none() {
            return false;
        }
        let loaded = self.loaded.read().await;
        required.is_subset(&loaded)
    }

    /// Fetches and loads one model version, rebuilding the pipeline when complete.
    pub async fn load_model(&self, key: &ModelKey) -> Result<(), ModelError> {
        let _guard = self.operations.lock().await;
        let pipeline = self.pipeline.read().await.clone();
        let binding = binding_for_key(&pipeline, key).ok_or_else(|| {
            ModelError::InvalidPipeline(format!(
                "model '{}' version '{}' is not part of the configured pipeline",
                key.id, key.version
            ))
        })?;
        if self.loaded.read().await.contains(key) {
            return Ok(());
        }
        let path = self.cache.ensure_cached(binding).await?;
        let weight_key = format!("{}@{}", key.id, key.version);
        self.weights.write().await.insert(weight_key.clone(), path);
        self.loaded.write().await.insert(key.clone());
        let gpu_loaded_before: BTreeSet<String> = self
            .gpu_factory
            .supervisor()
            .health_snapshot()
            .models
            .into_iter()
            .filter_map(|(id, model)| model.loaded.then_some(id))
            .collect();
        if let Err(error) = self.rebuild_if_complete_locked(&pipeline).await {
            self.loaded.write().await.remove(key);
            self.weights.write().await.remove(&weight_key);
            *self.current.write().await = None;
            *self.permitted.write().await = HashMap::new();
            self.supports_source.store(false, Ordering::Relaxed);
            let gpu_loaded_after = self.gpu_factory.supervisor().health_snapshot();
            for candidate in pipeline.model_bindings() {
                if candidate.backend != sap_processing::BackendKind::TranscribeCpp
                    || gpu_loaded_before.contains(&candidate.id)
                    || !gpu_loaded_after
                        .models
                        .get(&candidate.id)
                        .is_some_and(|model| model.loaded)
                {
                    continue;
                }
                self.wait_for_gpu_leases_zero(&candidate.id).await;
                if let Err(unload_error) = self
                    .gpu_factory
                    .supervisor()
                    .unload_model(&candidate.id)
                    .await
                {
                    tracing::warn!(
                        model_id = %candidate.id,
                        %unload_error,
                        "failed to unload GPU model after pipeline rebuild failure"
                    );
                }
            }
            return Err(error);
        }
        Ok(())
    }

    /// Unloads one model version and drops the pipeline snapshot until reloaded.
    ///
    /// Eviction coordinates with active GPU snapshots: the pipeline snapshot is
    /// rebuilt without the model first, then the child unload waits for the last
    /// live transcriber lease to drop so a valid snapshot is never pulled out
    /// from under in-flight work.
    pub async fn unload_model(&self, key: &ModelKey) -> Result<(), ModelError> {
        let _guard = self.operations.lock().await;
        let pipeline = self.pipeline.read().await.clone();
        let gpu_model = binding_for_key(&pipeline, key).and_then(|binding| {
            (binding.backend == sap_processing::BackendKind::TranscribeCpp).then(|| key.id.clone())
        });
        let removed = self.loaded.write().await.remove(key);
        self.weights
            .write()
            .await
            .remove(&format!("{}@{}", key.id, key.version));
        if removed {
            self.rebuild_if_complete_locked(&pipeline).await?;
        }
        if let Some(model_id) = gpu_model {
            self.wait_for_gpu_leases_zero(&model_id).await;
            self.gpu_factory
                .supervisor()
                .unload_model(&model_id)
                .await
                .map_err(|error| {
                    ModelError::InvalidPipeline(format!(
                        "GPU model '{model_id}' could not be unloaded: {error}"
                    ))
                })?;
        }
        Ok(())
    }

    /// Loads every model required by the configured pipeline.
    pub async fn load_all_models(&self) -> Result<(), ModelError> {
        for key in self.required_models().await {
            self.load_model(&key).await?;
        }
        Ok(())
    }

    async fn rebuild_if_complete_locked(
        &self,
        pipeline: &ValidatedPipeline,
    ) -> Result<(), ModelError> {
        let required = pipeline_model_keys(pipeline);
        let loaded = self.loaded.read().await.clone();
        if !required.is_subset(&loaded) {
            *self.current.write().await = None;
            *self.permitted.write().await = HashMap::new();
            self.supports_source.store(false, Ordering::Relaxed);
            return Ok(());
        }
        let weights = self.weights.read().await.clone();
        let built = self.build_locked(pipeline, &weights).await?;
        self.supports_source
            .store(built.transcriber.supports_source(), Ordering::Relaxed);
        *self.current.write().await = Some(Arc::new(built));
        *self.permitted.write().await = HashMap::new();
        Ok(())
    }

    async fn acquire_gpu_build_lock(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        loop {
            let guard = self.gpu_lifecycle.read().await;
            let unloading = {
                let activity = self
                    .gpu_activity
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                !activity.unloading.is_empty()
            };
            if !unloading {
                return guard;
            }
            drop(guard);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    async fn wait_for_gpu_leases_zero(&self, model_id: &str) {
        let supervisor = self.gpu_factory.supervisor();
        let mut logged = false;
        while supervisor.active_ref_count(model_id) > 0 {
            if !logged {
                tracing::debug!(
                    model_id,
                    "waiting for active GPU snapshots before unloading model"
                );
                logged = true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    async fn build_locked(
        &self,
        pipeline: &ValidatedPipeline,
        weights: &BTreeMap<String, PathBuf>,
    ) -> Result<BuiltPipeline, ModelError> {
        let (window_ms, confidence, second_check, filter) = {
            let runtime = self
                .runtime
                .read()
                .map_err(|_| ModelError::InvalidPipeline("settings lock poisoned".into()))?;
            (
                runtime.window_ms,
                runtime.confidence.clone(),
                runtime.speech_second_check,
                runtime.filter_invented_text,
            )
        };
        let _lifecycle = self.acquire_gpu_build_lock().await;
        pipeline
            .build_with_weights_and_settings_and_filter_and_batch(
                &self.backends,
                self.internal_token.as_deref(),
                window_ms,
                weights,
                &confidence,
                &second_check,
                filter,
                &self.config.asr_batch,
            )
            .await
    }

    /// Returns a snapshot containing only backends permitted by `requirements`.
    ///
    /// The full snapshot is reused when every configured backend is permitted.
    /// Filtered snapshots are cached per compliance requirement set and cleared
    /// whenever a reload produces a new manifest snapshot.
    pub async fn pipeline_for(
        &self,
        requirements: &ComplianceRequirements,
    ) -> Result<Arc<BuiltPipeline>, ModelError> {
        self.pipeline_for_allowed(requirements, &[]).await
    }

    /// Returns a permitted pipeline further restricted to a tenant's allowed models.
    pub async fn pipeline_for_tenant(
        &self,
        requirements: &ComplianceRequirements,
        allowed_models: &[String],
    ) -> Result<Arc<BuiltPipeline>, ModelError> {
        let mut allowed: Vec<String> = allowed_models
            .iter()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect();
        allowed.sort();
        allowed.dedup();
        self.pipeline_for_allowed(requirements, &allowed).await
    }

    async fn pipeline_for_allowed(
        &self,
        requirements: &ComplianceRequirements,
        allowed_models: &[String],
    ) -> Result<Arc<BuiltPipeline>, ModelError> {
        let current = self.current_snapshot().await?;
        let stamp = self.stamp.read().await.clone();
        let mut permitted = current.bindings.permit(requirements)?;
        if !allowed_models.is_empty() {
            permit_allowed_models(&mut permitted, allowed_models)?;
        }
        if permitted == current.bindings {
            return Ok(current);
        }
        let key = PermitKey {
            requirements: *requirements,
            allowed_models: allowed_models.to_vec(),
        };
        if let Some((cached_stamp, cached)) = self.permitted.read().await.get(&key).cloned()
            && cached_stamp == stamp
        {
            return Ok(cached);
        }
        let runtime = self
            .runtime
            .read()
            .map_err(|_| ModelError::InvalidPipeline("settings lock poisoned".into()))?
            .clone();
        let built = {
            let _lifecycle = self.acquire_gpu_build_lock().await;
            Arc::new(
                build_snapshot_with_runtime(
                    &self.config,
                    &permitted,
                    &self.cache,
                    &self.backends,
                    self.internal_token.as_deref(),
                    &runtime,
                )
                .await?,
            )
        };
        // Entries are tagged with the manifest stamp; a concurrent reload clears
        // the map and changes the stamp, so an in-flight build from the old
        // snapshot can never be served after the reload completes.
        if *self.stamp.read().await == stamp {
            self.permitted
                .write()
                .await
                .insert(key, (stamp, built.clone()));
        }
        Ok(built)
    }

    /// Reloads manifests if their contents changed, returning whether a new snapshot was built.
    pub async fn refresh_if_changed(&self) -> Result<bool, ModelError> {
        let stamp = manifest_stamp(&self.config.manifests)?;
        if *self.stamp.read().await == stamp {
            return Ok(false);
        }
        let _guard = self.reload_lock.lock().await;
        let stamp = manifest_stamp(&self.config.manifests)?;
        if *self.stamp.read().await == stamp {
            return Ok(false);
        }
        let result = async {
            let _operations = self.operations.lock().await;
            let registry = {
                let current = self.registry.read().await;
                current.refresh(&self.config.manifests)?
            };
            let spec = {
                let runtime = self
                    .runtime
                    .read()
                    .map_err(|_| ModelError::InvalidPipeline("settings lock poisoned".into()))?;
                runtime.spec.clone()
            };
            let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &self.backends)?;
            if self.config.worker_role {
                validate_gpu_memory(&pipeline, available_gpu_memory_mb(&self.config.gpu_worker))?;
            }
            if self.managed {
                let previous_pipeline = self.pipeline.read().await.clone();
                let previous_loaded = self.loaded.read().await.clone();
                let keep: BTreeSet<ModelKey> = previous_loaded
                    .intersection(&pipeline_model_keys(&pipeline))
                    .cloned()
                    .collect();
                let removed: Vec<ModelKey> = previous_loaded.difference(&keep).cloned().collect();
                let mut release_gpu_ids: BTreeSet<String> = removed
                    .iter()
                    .filter(|key| {
                        previous_pipeline
                            .model_bindings()
                            .into_iter()
                            .any(|binding| {
                                binding.id == key.id
                                    && binding.version == key.version
                                    && binding.backend == sap_processing::BackendKind::TranscribeCpp
                            })
                    })
                    .map(|key| key.id.clone())
                    .collect();
                // A kept key can still move from transcribe_cpp to another backend;
                // release the GPU child model when the replacement is not GPU-backed.
                for previous_binding in previous_pipeline.model_bindings() {
                    if previous_binding.backend != sap_processing::BackendKind::TranscribeCpp
                        || !keep.contains(&ModelKey::new(
                            previous_binding.id.clone(),
                            previous_binding.version.clone(),
                        ))
                        || release_gpu_ids.contains(&previous_binding.id)
                    {
                        continue;
                    }
                    let next_is_gpu = pipeline.model_bindings().into_iter().any(|binding| {
                        binding.id == previous_binding.id
                            && binding.version == previous_binding.version
                            && binding.backend == sap_processing::BackendKind::TranscribeCpp
                    });
                    if !next_is_gpu {
                        release_gpu_ids.insert(previous_binding.id.clone());
                    }
                }
                *self.loaded.write().await = keep;
                *self.registry.write().await = registry;
                *self.pipeline.write().await = pipeline.clone();
                self.advance_gpu_generation(&pipeline);
                self.rebuild_if_complete_locked(&pipeline).await?;
                for model_id in release_gpu_ids {
                    self.wait_for_gpu_leases_zero(&model_id).await;
                    self.gpu_factory
                        .supervisor()
                        .unload_model(&model_id)
                        .await
                        .map_err(|error| {
                            ModelError::InvalidPipeline(format!(
                                "GPU model '{model_id}' could not be unloaded during refresh: {error}"
                            ))
                        })?;
                }
            } else {
                let weights = prepare_pipeline_weights(&pipeline, &self.cache).await?;
                let previous = self.current.read().await.clone();
                let weights_before = self.weights.read().await.clone();
                let health_before = self.gpu_factory.supervisor().health_snapshot();
                let built = match self.build_locked(&pipeline, &weights).await {
                    Ok(built) => built,
                    Err(error) => {
                        self.rollback_failed_gpu_build(
                            previous.as_ref().map(|snapshot| &snapshot.bindings),
                            &pipeline,
                            &health_before,
                            &weights_before,
                        )
                        .await;
                        return Err(error);
                    }
                };
                let loaded = pipeline_model_keys(&pipeline);
                let departures = previous
                    .as_ref()
                    .map(|previous| {
                        gpu_model_departures(&previous.bindings, &built.bindings)
                    })
                    .unwrap_or_default();
                if let Some(previous) = &previous {
                    self.retire_removed_weights(&previous.bindings, &built.bindings)
                        .await;
                }
                self.supports_source
                    .store(built.transcriber.supports_source(), Ordering::Relaxed);
                *self.registry.write().await = registry;
                *self.pipeline.write().await = pipeline.clone();
                *self.weights.write().await = weights;
                *self.loaded.write().await = loaded;
                *self.current.write().await = Some(Arc::new(built));
                *self.permitted.write().await = HashMap::new();
                let generation = self.advance_gpu_generation(&pipeline);
                self.retire_removed_gpu_models(departures, generation)?;
            }
            *self.permitted.write().await = HashMap::new();
            Ok(())
        }
        .await;
        // Record the attempted stamp even on failure so an invalid edit is not
        // retried on every new session or job until the manifests change again.
        *self.stamp.write().await = stamp;
        result.map(|()| true)
    }

    async fn rollback_failed_gpu_build(
        &self,
        previous: Option<&ValidatedPipeline>,
        attempted: &ValidatedPipeline,
        health_before: &GpuHealthSnapshot,
        weights_before: &BTreeMap<String, PathBuf>,
    ) {
        let previous_gpu: BTreeMap<&str, &ModelBinding> = previous
            .into_iter()
            .flat_map(ValidatedPipeline::model_bindings)
            .filter(|binding| binding.backend == sap_processing::BackendKind::TranscribeCpp)
            .map(|binding| (binding.id.as_str(), binding))
            .collect();
        let supervisor = self.gpu_factory.supervisor();
        for binding in attempted.model_bindings() {
            if binding.backend != sap_processing::BackendKind::TranscribeCpp {
                continue;
            }
            match previous_gpu.get(binding.id.as_str()).copied() {
                Some(previous_binding) if !same_gpu_binding(previous_binding, binding) => {
                    let weights_path = if let Some(path) = weights_before.get(&format!(
                        "{}@{}",
                        previous_binding.id, previous_binding.version
                    )) {
                        Ok(path.clone())
                    } else {
                        self.cache.ensure_cached(previous_binding).await
                    };
                    match weights_path {
                        Ok(path) => {
                            if let Err(error) = self
                                .gpu_factory
                                .ensure_binding(previous_binding, &path)
                                .await
                            {
                                tracing::warn!(
                                    model_id = %previous_binding.id,
                                    version = %previous_binding.version,
                                    %error,
                                    "failed to restore previous GPU model after build failure"
                                );
                            }
                        }
                        Err(error) => tracing::warn!(
                            model_id = %previous_binding.id,
                            version = %previous_binding.version,
                            %error,
                            "missing previous GPU weights for build-failure rollback"
                        ),
                    }
                }
                None if !health_before
                    .models
                    .get(&binding.id)
                    .is_some_and(|model| model.loaded) =>
                {
                    let loaded_now = supervisor
                        .health_snapshot()
                        .models
                        .get(&binding.id)
                        .is_some_and(|model| model.loaded);
                    if loaded_now {
                        self.wait_for_gpu_leases_zero(&binding.id).await;
                        if let Err(error) = supervisor.unload_model(&binding.id).await {
                            tracing::warn!(
                                model_id = %binding.id,
                                %error,
                                "failed to unload new GPU model after build failure"
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn advance_gpu_generation(&self, pipeline: &ValidatedPipeline) -> u64 {
        let mut activity = self
            .gpu_activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        activity.generation = activity.generation.saturating_add(1);
        activity.gpu_bindings = gpu_binding_keys(pipeline);
        activity.generation
    }

    fn retire_removed_gpu_models(
        &self,
        mut departures: Vec<GpuModelDeparture>,
        generation: u64,
    ) -> Result<(), ModelError> {
        if departures.is_empty() {
            return Ok(());
        }
        for departure in &mut departures {
            departure.generation = generation;
        }
        let supervisor = self.gpu_factory.supervisor();
        let activity = self.gpu_activity.clone();
        let lifecycle = self.gpu_lifecycle.clone();
        let mut shutdown = self.shutdown.subscribe();
        tokio::spawn(async move {
            let mut retry_delay = std::time::Duration::from_millis(25);
            loop {
                if *shutdown.borrow() {
                    return;
                }
                {
                    let state = activity
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    departures.retain(|departure| {
                        let current = state
                            .gpu_bindings
                            .iter()
                            .any(|binding| binding.id == departure.id);
                        if current {
                            tracing::debug!(
                                model_id = %departure.id,
                                generation = departure.generation,
                                current_generation = state.generation,
                                "cancelling deferred GPU unload; model is current again"
                            );
                        }
                        !current
                    });
                }
                if departures.is_empty() {
                    return;
                }
                let mut remaining = Vec::with_capacity(departures.len());
                let mut had_error = false;
                for departure in departures {
                    if *shutdown.borrow() {
                        return;
                    }
                    enum DeferredAction {
                        Cancel,
                        Wait,
                        Unload,
                    }
                    let action = {
                        let _guard = lifecycle.write().await;
                        let mut activity_state = activity
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let current_binding = activity_state
                            .gpu_bindings
                            .iter()
                            .any(|binding| binding.id == departure.id);
                        let current_generation = activity_state.generation;
                        if current_binding {
                            tracing::debug!(
                                model_id = %departure.id,
                                generation = departure.generation,
                                current_generation,
                                "cancelling deferred GPU unload; model is current again"
                            );
                            DeferredAction::Cancel
                        } else if activity_state.unloading.contains(&departure.id)
                            || supervisor.active_ref_count(&departure.id) > 0
                        {
                            DeferredAction::Wait
                        } else {
                            activity_state.unloading.insert(departure.id.clone());
                            tracing::debug!(
                                model_id = %departure.id,
                                generation = departure.generation,
                                current_generation,
                                "unloading deferred departed GPU model"
                            );
                            DeferredAction::Unload
                        }
                    };
                    match action {
                        DeferredAction::Cancel => {}
                        DeferredAction::Wait => remaining.push(departure),
                        DeferredAction::Unload => {
                            let result =
                                unload_gpu_departure(supervisor.as_ref(), &departure).await;
                            {
                                let mut state = activity
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                state.unloading.remove(&departure.id);
                            }
                            match result {
                                Ok(()) => {
                                    retry_delay = std::time::Duration::from_millis(25);
                                }
                                Err(error) => {
                                    had_error = true;
                                    tracing::warn!(
                                        model_id = %departure.id,
                                        %error,
                                        "deferred GPU model unload failed; retrying"
                                    );
                                    remaining.push(departure);
                                }
                            }
                        }
                    }
                }
                if remaining.is_empty() {
                    return;
                }
                departures = remaining;
                if had_error {
                    retry_delay = (retry_delay * 2).min(std::time::Duration::from_secs(2));
                } else {
                    retry_delay = std::time::Duration::from_millis(25);
                }
                tokio::select! {
                    () = tokio::time::sleep(retry_delay) => {}
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return;
                        }
                    }
                }
            }
        });
        Ok(())
    }

    async fn retire_removed_weights(&self, previous: &ValidatedPipeline, next: &ValidatedPipeline) {
        let keys: BTreeSet<(String, String, String)> = next
            .model_bindings()
            .into_iter()
            .map(|binding| {
                (
                    binding.id.clone(),
                    binding.version.clone(),
                    binding.checksum.to_ascii_lowercase(),
                )
            })
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for binding in previous.model_bindings() {
            let key = (
                binding.id.clone(),
                binding.version.clone(),
                binding.checksum.to_ascii_lowercase(),
            );
            if keys.contains(&key) {
                continue;
            }
            match self.cache.mark_retired(binding, now).await {
                Ok(true) => tracing::info!(
                    model_id = %binding.id,
                    version = %binding.version,
                    checksum = %binding.checksum,
                    "retired model weights kept for audit retention"
                ),
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    model_id = %binding.id,
                    version = %binding.version,
                    %error,
                    "could not mark retired model weights"
                ),
            }
        }
    }

    /// Returns GPU worker health for readiness checks, metrics, and cluster status.
    #[must_use]
    pub fn gpu_health(&self) -> GpuHealthSnapshot {
        self.gpu_factory.supervisor().health_snapshot()
    }

    /// Returns Prometheus metrics for the configured GPU worker.
    #[must_use]
    pub fn gpu_metrics_text(&self) -> String {
        self.gpu_health().prometheus_text()
    }

    /// Stops GPU child processes during graceful shutdown.
    pub async fn shutdown_gpu(&self) {
        let _ = self.shutdown.send(true);
        self.gpu_factory.supervisor().shutdown().await;
    }

    /// Prunes cached weights retired longer ago than `retention`.
    pub async fn prune_retired_weights(
        &self,
        retention: std::time::Duration,
    ) -> Result<usize, ModelError> {
        let bindings: Vec<_> = self
            .pipeline
            .read()
            .await
            .model_bindings()
            .into_iter()
            .cloned()
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.cache.prune_retired(retention, &bindings, now).await
    }
}

/// Periodically prunes retired model weights once audit retention expires.
pub async fn run_weight_retention(
    runtime: Arc<ModelPipelineRuntime>,
    fallback_retention_seconds: u64,
    settings: crate::settings::SettingsRuntime,
) {
    loop {
        let retention_seconds = settings
            .audit_retention_seconds(fallback_retention_seconds)
            .await;
        if retention_seconds > 0 {
            let retention = std::time::Duration::from_secs(retention_seconds);
            match runtime.prune_retired_weights(retention).await {
                Ok(deleted) if deleted > 0 => {
                    tracing::info!(deleted, "pruned retired model weights past audit retention");
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "model weight retention failed"),
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    }
}

fn permit_allowed_models(
    pipeline: &mut ValidatedPipeline,
    allowed_models: &[String],
) -> Result<(), ModelError> {
    let allowed = |binding: &ModelBinding| {
        allowed_models.iter().any(|entry| {
            entry == &binding.id || *entry == format!("{}@{}", binding.id, binding.version)
        })
    };
    let denied: Vec<String> = pipeline
        .model_bindings()
        .into_iter()
        .filter(|binding| !allowed(binding))
        .map(|binding| format!("{}@{}", binding.id, binding.version))
        .collect();
    pipeline.asr.retain(|slot| allowed(&slot.model));
    if pipeline.asr.is_empty() {
        return Err(ModelError::InvalidPipeline(format!(
            "no configured ASR model is allowed for this tenant (allowed: {}; denied: {})",
            allowed_models.join(", "),
            denied.join(", ")
        )));
    }
    pipeline.shadow.retain(|slot| allowed(&slot.model));
    pipeline.alignment.retain(|stage| allowed(&stage.model));
    if let Some(diarization) = &mut pipeline.diarization {
        if let Some(model) = &diarization.model {
            if !allowed(&model.model) {
                return Err(ModelError::InvalidPipeline(format!(
                    "diarization model '{}@{}' is not allowed for this tenant",
                    model.model.id, model.model.version
                )));
            }
        } else {
            for (name, stage) in [
                ("segmentation", &diarization.segmentation),
                ("speaker_embedding", &diarization.speaker_embedding),
                ("clustering", &diarization.clustering),
            ] {
                if let Some(stage) = stage
                    && !allowed(&stage.model)
                {
                    return Err(ModelError::InvalidPipeline(format!(
                        "diarization {name} model '{}@{}' is not allowed for this tenant",
                        stage.model.id, stage.model.version
                    )));
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GpuModelDeparture {
    id: String,
    version: String,
    precision: Option<String>,
    generation: u64,
}

fn gpu_model_departures(
    previous: &ValidatedPipeline,
    next: &ValidatedPipeline,
) -> Vec<GpuModelDeparture> {
    let next_gpu: BTreeMap<&str, &ModelBinding> = next
        .model_bindings()
        .into_iter()
        .filter(|binding| binding.backend == sap_processing::BackendKind::TranscribeCpp)
        .map(|binding| (binding.id.as_str(), binding))
        .collect();
    let mut departures = Vec::new();
    for binding in previous.model_bindings() {
        if binding.backend != sap_processing::BackendKind::TranscribeCpp {
            continue;
        }
        match next_gpu.get(binding.id.as_str()) {
            Some(next) if same_gpu_binding(binding, next) => {}
            Some(next) => {
                tracing::warn!(
                    model_id = %binding.id,
                    old_version = %binding.version,
                    new_version = %next.version,
                    "GPU model binding changed; old snapshots will report a stale-model error"
                );
            }
            None => departures.push(GpuModelDeparture {
                id: binding.id.clone(),
                version: binding.version.clone(),
                precision: binding.precision.clone(),
                generation: 0,
            }),
        }
    }
    departures
}

fn same_gpu_binding(previous: &ModelBinding, next: &ModelBinding) -> bool {
    previous.backend == next.backend
        && previous.version == next.version
        && previous.precision == next.precision
        && previous.checksum == next.checksum
}

async fn unload_gpu_departure(
    supervisor: &sap_gpu_worker::GpuSupervisor,
    departure: &GpuModelDeparture,
) -> Result<(), ModelError> {
    let current = supervisor
        .health_snapshot()
        .models
        .get(&departure.id)
        .cloned();
    let Some(current) = current else {
        return Ok(());
    };
    if current.version != departure.version
        || departure.precision.as_deref() != Some(current.precision.as_str())
    {
        return Ok(());
    }
    supervisor
        .unload_model(&departure.id)
        .await
        .map_err(|error| {
            ModelError::InvalidPipeline(format!(
                "GPU model '{}' could not be unloaded during refresh: {error}",
                departure.id
            ))
        })
}

fn pipeline_model_keys(pipeline: &ValidatedPipeline) -> BTreeSet<ModelKey> {
    pipeline
        .model_bindings()
        .into_iter()
        .map(|binding| ModelKey::new(binding.id.clone(), binding.version.clone()))
        .collect()
}

fn binding_for_key<'a>(
    pipeline: &'a ValidatedPipeline,
    key: &ModelKey,
) -> Option<&'a ModelBinding> {
    pipeline
        .model_bindings()
        .into_iter()
        .find(|binding| binding.id == key.id && binding.version == key.version)
}

#[cfg(test)]
async fn build_snapshot_with_pipeline(
    config: &ModelPipelineConfig,
    pipeline: &ValidatedPipeline,
    cache: &ModelCache,
    backends: &BackendRegistry,
    internal_token: Option<&str>,
) -> Result<BuiltPipeline, ModelError> {
    let runtime = PipelineRuntimeSettings::from_config(config);
    build_snapshot_with_runtime(config, pipeline, cache, backends, internal_token, &runtime).await
}

async fn build_snapshot_with_runtime(
    config: &ModelPipelineConfig,
    pipeline: &ValidatedPipeline,
    cache: &ModelCache,
    backends: &BackendRegistry,
    internal_token: Option<&str>,
    runtime: &PipelineRuntimeSettings,
) -> Result<BuiltPipeline, ModelError> {
    let weights = prepare_pipeline_weights(pipeline, cache).await?;
    pipeline
        .build_with_weights_and_settings_and_filter_and_batch(
            backends,
            internal_token,
            runtime.window_ms,
            &weights,
            &runtime.confidence,
            &runtime.speech_second_check,
            runtime.filter_invented_text,
            &config.asr_batch,
        )
        .await
}

fn manifest_stamp(paths: &[std::path::PathBuf]) -> Result<String, ModelError> {
    let mut combined = String::new();
    for path in paths {
        let bytes = std::fs::read(path).map_err(|source| ModelError::ManifestIo {
            path: path.display().to_string(),
            source,
        })?;
        combined.push_str(&path.display().to_string());
        combined.push(':');
        combined.push_str(&sha256_hex(&bytes));
        combined.push('\n');
    }
    Ok(sha256_hex(combined.as_bytes()))
}

/// Returns the GPU memory available for the worker, honoring the config override.
#[must_use]
pub fn available_gpu_memory_mb(config: &GpuWorkerConfig) -> u64 {
    config
        .gpu_memory_mb
        .unwrap_or_else(|| sap_cluster::Hardware::detect().max_gpu_memory_mb())
}

/// Fails startup when configured `transcribe_cpp` models exceed available GPU memory.
///
/// # Errors
///
/// Returns [`ModelError::InvalidPipeline`] with model ids and required/available MiB.
pub fn validate_gpu_memory(
    pipeline: &ValidatedPipeline,
    available_mb: u64,
) -> Result<(), ModelError> {
    let gpu_models: Vec<&ModelBinding> = pipeline
        .model_bindings()
        .into_iter()
        .filter(|binding| binding.backend == sap_processing::BackendKind::TranscribeCpp)
        .collect();
    if gpu_models.is_empty() {
        return Ok(());
    }
    let mut required_mb = 0_u64;
    let mut details = Vec::with_capacity(gpu_models.len());
    for binding in gpu_models {
        let Some(mb) = binding.gpu_memory_mb.filter(|mb| *mb > 0) else {
            return Err(ModelError::InvalidPipeline(format!(
                "GPU model '{}' version '{}' must declare gpu_memory_mb greater than zero",
                binding.id, binding.version
            )));
        };
        required_mb = required_mb.saturating_add(mb);
        details.push(format!("{} {} ({} MiB)", binding.id, binding.version, mb));
    }
    if available_mb == 0 {
        return Err(ModelError::InvalidPipeline(format!(
            "GPU models [{}] need {} MiB but no GPU memory was detected; install the GPU driver or set gpu_worker.gpu_memory_mb / SAP_GPU_MEMORY_MB",
            details.join(", "),
            required_mb
        )));
    }
    if required_mb > available_mb {
        return Err(ModelError::InvalidPipeline(format!(
            "GPU models do not fit in GPU memory: [{}] need {} MiB but only {} MiB is available",
            details.join(", "),
            required_mb,
            available_mb
        )));
    }
    Ok(())
}

/// Loads the configured pipeline, swallowing failures only in API-only processes.
///
/// Worker and combined API+worker processes fail fast so they cannot start with an
/// unusable worker transcriber. Public error strings keep the `model pipeline:` prefix.
pub async fn load_optional_runtime(
    config: Option<ModelPipelineConfig>,
    api: bool,
    worker: bool,
    internal_token: Option<String>,
    compliance: DeploymentCompliance,
) -> Result<Option<Arc<ModelPipelineRuntime>>, String> {
    let Some(config) = config else {
        return Ok(None);
    };
    match ModelPipelineRuntime::load(config, internal_token, compliance).await {
        Ok(runtime) => Ok(Some(Arc::new(runtime))),
        Err(error) if api && !worker => {
            tracing::error!(
                %error,
                "model pipeline failed to load; API-only role will stay up without it"
            );
            Ok(None)
        }
        Err(error) => Err(format!("model pipeline: {error}")),
    }
}

/// Loads a cluster-managed runtime without fetching weights until placement assigns them.
pub async fn load_optional_managed_runtime(
    config: Option<ModelPipelineConfig>,
    api: bool,
    worker: bool,
    internal_token: Option<String>,
    compliance: DeploymentCompliance,
) -> Result<Option<Arc<ModelPipelineRuntime>>, String> {
    let Some(config) = config else {
        return Ok(None);
    };
    match ModelPipelineRuntime::load_managed(config, internal_token, compliance).await {
        Ok(runtime) => Ok(Some(Arc::new(runtime))),
        Err(error) if api && !worker => {
            tracing::error!(
                %error,
                "model pipeline failed to load; API-only role will stay up without it"
            );
            Ok(None)
        }
        Err(error) => Err(format!("model pipeline: {error}")),
    }
}

/// Worker adapter that resolves the current full pipeline snapshot per job.
pub struct DynamicTranscriber {
    runtime: Arc<ModelPipelineRuntime>,
}

impl DynamicTranscriber {
    /// Creates a transcriber that picks up new pipeline snapshots between jobs.
    #[must_use]
    pub fn new(runtime: Arc<ModelPipelineRuntime>) -> Self {
        Self { runtime }
    }

    async fn pipeline(
        &self,
        policy: &TranscribePolicy,
    ) -> Result<Arc<BuiltPipeline>, TranscribeError> {
        let requirements = policy
            .compliance
            .unwrap_or_else(|| self.runtime.default_requirements());
        self.runtime
            .pipeline_for(&requirements)
            .await
            .map_err(|error| TranscribeError::new(format!("compliance policy: {error}")))
    }
}

fn ensure_pipeline_provenance(transcript: &mut sap_domain::Transcript, pipeline: &BuiltPipeline) {
    ensure_model_provenance(
        transcript,
        &pipeline.transcriber.models(),
        ModelPurpose::Asr,
    );
}

#[async_trait]
impl Transcriber for DynamicTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.pipeline(policy).await?;
        let mut transcript = pipeline.transcriber.transcribe(audio, policy).await?;
        ensure_pipeline_provenance(&mut transcript, &pipeline);
        Ok(transcript)
    }

    async fn transcribe_batch(
        &self,
        clips: &[AudioInput<'_>],
        policy: &TranscribePolicy,
    ) -> Vec<Result<sap_domain::Transcript, TranscribeError>> {
        match self.pipeline(policy).await {
            Ok(pipeline) => pipeline.transcriber.transcribe_batch(clips, policy).await,
            Err(error) => {
                let message = error.to_string();
                clips
                    .iter()
                    .map(|_| Err(TranscribeError::new(message.clone())))
                    .collect()
            }
        }
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.pipeline(policy).await?;
        let mut transcript = pipeline
            .transcriber
            .transcribe_tracked(audio, policy, stages)
            .await?;
        ensure_pipeline_provenance(&mut transcript, &pipeline);
        Ok(transcript)
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.pipeline(policy).await?;
        let mut transcript = pipeline
            .transcriber
            .transcribe_with_boundaries(audio, policy, stages, speaker_boundaries_ms)
            .await?;
        ensure_pipeline_provenance(&mut transcript, &pipeline);
        Ok(transcript)
    }

    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        let pipeline = self.pipeline(policy).await?;
        let mut output = pipeline
            .transcriber
            .transcribe_output(audio, policy, stages)
            .await?;
        ensure_pipeline_provenance(&mut output.transcript, &pipeline);
        Ok(output)
    }

    fn model_identity(&self) -> serde_json::Value {
        self.runtime
            .try_current_snapshot()
            .map(|pipeline| pipeline.transcriber.model_identity())
            .unwrap_or_else(|| serde_json::json!({"kind": "dynamic_transcriber"}))
    }

    fn supports_reader(&self) -> bool {
        self.runtime.config.spec.diarization.is_none()
    }

    async fn transcribe_reader(
        &self,
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        media_type: &str,
        policy: &TranscribePolicy,
        stages: Option<&dyn sap_processing::StageStore>,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.pipeline(policy).await?;
        let mut transcript = pipeline
            .transcriber
            .transcribe_reader(reader, media_type, policy, stages)
            .await?;
        ensure_pipeline_provenance(&mut transcript, &pipeline);
        Ok(transcript)
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.runtime
            .try_current_snapshot()
            .map(|pipeline| pipeline.transcriber.models())
            .unwrap_or_else(|| vec![ModelInfo::unknown()])
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.runtime
            .try_current_snapshot()
            .and_then(|pipeline| pipeline.transcriber.supported_languages())
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.pipeline(policy).await?;
        let mut transcript = pipeline.transcriber.transcribe_source(url, policy).await?;
        ensure_pipeline_provenance(&mut transcript, &pipeline);
        Ok(transcript)
    }

    fn supports_streaming(&self) -> bool {
        self.runtime
            .try_current_snapshot()
            .is_some_and(|pipeline| pipeline.transcriber.supports_streaming())
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn sap_processing::StreamingSession>, TranscribeError> {
        let requirements = self.runtime.default_requirements();
        let pipeline = self
            .runtime
            .pipeline_for(&requirements)
            .await
            .map_err(|error| TranscribeError::new(format!("compliance policy: {error}")))?;
        pipeline.transcriber.open_stream(language).await
    }
}

/// Attribution context for detached shadow-evaluation usage writes.
#[derive(Clone)]
pub struct ShadowEvaluationUsage {
    /// Durable store receiving overhead records.
    pub store: sap_store::Store,
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// Session that triggered the shadow evaluation.
    pub session_id: Option<SessionId>,
    /// App-local user reference, when known.
    pub user_ref: Option<String>,
    /// Stable key prefix unique to this evaluation trigger.
    pub key_prefix: String,
}

/// Spawns selected shadow model transcriptions without touching primary output.
///
/// The task is detached, errors are only logged, and the primary transcript is
/// already committed before this is called. Returns the number of selected
/// shadow models.
#[allow(clippy::too_many_arguments)]
pub fn spawn_shadow_evaluation(
    store: Store,
    pipeline: Arc<BuiltPipeline>,
    session_key: String,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
    audio: Vec<u8>,
    media_type: String,
    policy: TranscribePolicy,
    usage: Option<ShadowEvaluationUsage>,
) -> usize {
    let selected: Vec<(String, String, String, Arc<dyn Transcriber>)> = pipeline
        .shadow_for_session(&session_key)
        .into_iter()
        .map(|slot| {
            (
                slot.model.id.clone(),
                slot.model.version.clone(),
                slot.model.checksum.clone(),
                slot.transcriber.clone(),
            )
        })
        .collect();
    let count = selected.len();
    if count == 0 {
        return 0;
    }
    tokio::spawn(async move {
        let futures = selected
            .into_iter()
            .map(|(id, version, checksum, transcriber)| {
                let audio = &audio;
                let media_type = &media_type;
                let policy = &policy;
                let session_key = &session_key;
                let store = &store;
                let usage = usage.clone();
                async move {
                    let started = std::time::Instant::now();
                    let outcome = transcriber
                        .transcribe(
                            AudioInput {
                                bytes: audio,
                                media_type,
                            },
                            policy,
                        )
                        .await;
                    if let Some(usage) = &usage {
                        let seconds =
                            crate::usage::estimate_audio_seconds(audio.len() as u64, media_type);
                        let mut record = sap_store::NewUsageRecord::new(
                            usage.owner,
                            "shadow_evaluate",
                            sap_domain::usage_dimensions::AUDIO_SECONDS,
                            seconds,
                            sap_domain::UsageQuality::Estimated,
                        )
                        .key(format!(
                            "shadow_evaluate:{}:{id}:audio_seconds",
                            usage.key_prefix
                        ))
                        .user_ref(usage.user_ref.as_deref())
                        .model(Some(id.clone()), Some(version.clone()))
                        .overhead(sap_domain::OverheadCause::ShadowModel);
                        if let Some(session_id) = usage.session_id {
                            record = record.session(session_id.0);
                        }
                        if let Err(error) = usage.store.append_usage_record(&record).await {
                            tracing::warn!(%error, "failed to append shadow evaluation usage");
                        }
                    }
                    let latency_ms =
                        i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
                    let result = match &outcome {
                        Ok(transcript) => {
                            tracing::info!(
                                model_id = %id,
                                model_version = %version,
                                model_checksum = %checksum,
                                session = %session_key,
                                utterances = transcript.utterances.len(),
                                latency_ms,
                                "shadow evaluation completed"
                            );
                            NewAdminShadowResult {
                                model_id: id.clone(),
                                model_version: version.clone(),
                                checksum: checksum.clone(),
                                session_id,
                                job_id,
                                outcome: "succeeded".to_owned(),
                                error_code: None,
                                latency_ms,
                                utterances: i32::try_from(transcript.utterances.len()).ok(),
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                model_id = %id,
                                model_version = %version,
                                session = %session_key,
                                %error,
                                "shadow evaluation failed"
                            );
                            NewAdminShadowResult {
                                model_id: id.clone(),
                                model_version: version.clone(),
                                checksum: checksum.clone(),
                                session_id,
                                job_id,
                                outcome: "failed".to_owned(),
                                error_code: Some("shadow_failed".to_owned()),
                                latency_ms,
                                utterances: None,
                            }
                        }
                    };
                    if let Err(error) = store.record_admin_model_shadow(&result).await {
                        tracing::warn!(
                            model_id = %id,
                            model_version = %version,
                            %error,
                            "failed to record shadow evaluation result"
                        );
                    }
                }
            });
        futures_util::future::join_all(futures).await;
    });
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::{
        ComplianceLevel, CompliancePolicy, ComplianceRequirements, ModelError, ModelManifest,
        PipelineSpec, S3WeightConfig, TranscribePolicy, WeightSource, pcm16k_to_wav,
    };
    use std::collections::BTreeMap;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct StaticSource {
        objects: BTreeMap<String, Vec<u8>>,
        opens: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl WeightSource for StaticSource {
        async fn open(
            &self,
            uri: &str,
        ) -> Result<Box<dyn tokio::io::AsyncRead + Unpin + Send>, ModelError> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            let bytes = self
                .objects
                .get(uri)
                .cloned()
                .ok_or_else(|| ModelError::WeightSource(format!("missing fixture {uri}")))?;
            Ok(Box::new(std::io::Cursor::new(bytes)))
        }
    }

    #[derive(Default)]
    struct MemoryStageStore {
        entries: std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>,
    }

    impl MemoryStageStore {
        fn len(&self) -> usize {
            self.entries.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl StageStore for MemoryStageStore {
        async fn load_stage(
            &self,
            stage: &str,
            stage_index: i64,
            models: &serde_json::Value,
        ) -> Result<Option<serde_json::Value>, TranscribeError> {
            let key = format!(
                "{stage}:{stage_index}:{}",
                serde_json::to_string(models).unwrap()
            );
            Ok(self.entries.lock().unwrap().get(&key).cloned())
        }

        async fn save_stage(
            &self,
            stage: &str,
            stage_index: i64,
            models: &serde_json::Value,
            result: &serde_json::Value,
        ) -> Result<(), TranscribeError> {
            let key = format!(
                "{stage}:{stage_index}:{}",
                serde_json::to_string(models).unwrap()
            );
            self.entries.lock().unwrap().insert(key, result.clone());
            Ok(())
        }
    }

    fn manifest_toml(version: &str, uri: &str, checksum: &str) -> String {
        format!(
            r#"
schema = 1
id = "asr"
version = "{version}"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "{uri}"
sha256 = "{checksum}"
"#
        )
    }

    fn sha256(data: &[u8]) -> String {
        sha256_hex(data)
    }

    fn manifest_toml_for(
        id: &str,
        level: &str,
        zero_retention: bool,
        foreign_residency: bool,
        uri: &str,
        checksum: &str,
    ) -> String {
        format!(
            r#"
schema = 1
id = "{id}"
version = "1.0.0"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[compliance]
level = "{level}"
zero_retention = {zero_retention}
foreign_residency = {foreign_residency}

[weights]
uri = "{uri}"
sha256 = "{checksum}"
"#
        )
    }

    #[tokio::test]
    async fn manifest_reload_affects_only_later_snapshots() {
        let directory =
            std::env::temp_dir().join(format!("sap-runtime-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let manifest_path = directory.join("asr.toml");
        let first_bytes = b"model version one".to_vec();
        let second_bytes = b"model version two".to_vec();
        let third_bytes = b"changed in place".to_vec();
        let first_uri = "s3://models/asr/v1.bin";
        let second_uri = "s3://models/asr/v2.bin";
        let third_uri = "s3://models/asr/v3.bin";
        std::fs::write(
            &manifest_path,
            manifest_toml("1.0.0", first_uri, &sha256(&first_bytes)),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (first_uri.to_owned(), first_bytes.clone()),
                (second_uri.to_owned(), second_bytes.clone()),
                (third_uri.to_owned(), third_bytes.clone()),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://127.0.0.1:9\" }]").unwrap();
        let registry = ModelRegistry::load_paths(
            std::slice::from_ref(&manifest_path),
            CompliancePolicy::default(),
        )
        .unwrap();
        let backends = Arc::new(BackendRegistry::with_sidecar());
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let config = ModelPipelineConfig {
            filter_invented_text: true,
            manifests: vec![manifest_path.clone()],
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline: pipeline.clone(),
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source.clone()));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let loaded = pipeline_model_keys(&pipeline);
        let runtime = ModelPipelineRuntime {
            runtime: std::sync::RwLock::new(PipelineRuntimeSettings::from_config(&config)),
            config,
            cache,
            backends,
            gpu_factory: crate::backends::gpu_factory(&crate::config::GpuWorkerConfig::default()),
            gpu_activity: Arc::new(StdMutex::new(GpuActivity::default())),
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown: tokio::sync::watch::channel(false).0,
            internal_token: None,
            current: RwLock::new(Some(Arc::new(built))),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            pipeline: RwLock::new(pipeline),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
            supports_source: AtomicBool::new(false),
            loaded: RwLock::new(loaded),
            weights: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            managed: false,
        };

        let before = runtime.current().await;
        assert_eq!(before.bindings.asr[0].model.version, "1.0.0");
        assert_eq!(before.bindings.asr[0].model.checksum, sha256(&first_bytes));

        std::fs::write(
            &manifest_path,
            manifest_toml("1.1.0", second_uri, &sha256(&second_bytes)),
        )
        .unwrap();
        let after = runtime.current().await;
        assert_eq!(after.bindings.asr[0].model.version, "1.1.0");
        assert_eq!(after.bindings.asr[0].model.checksum, sha256(&second_bytes));
        assert_eq!(before.bindings.asr[0].model.version, "1.0.0");
        assert_eq!(before.bindings.asr[0].model.checksum, sha256(&first_bytes));
        assert!(!runtime.refresh_if_changed().await.unwrap());

        // Editing an already-published version is rejected, and the last good
        // snapshot stays active for new sessions.
        std::fs::write(
            &manifest_path,
            manifest_toml("1.1.0", third_uri, &sha256(&third_bytes)),
        )
        .unwrap();
        let error = runtime.refresh_if_changed().await.unwrap_err();
        assert!(matches!(error, ModelError::ImmutableVersion { .. }));
        let still = runtime.current().await;
        assert_eq!(still.bindings.asr[0].model.version, "1.1.0");
        assert_eq!(still.bindings.asr[0].model.checksum, sha256(&second_bytes));
        assert!(!runtime.refresh_if_changed().await.unwrap());

        // A failed weight fetch also records the attempted stamp so repeated
        // session/job snapshot lookups do not repeat the failing download.
        let missing_uri = "s3://models/asr/missing.bin";
        std::fs::write(
            &manifest_path,
            manifest_toml("1.2.0", missing_uri, &sha256(&third_bytes)),
        )
        .unwrap();
        let opens_before = source.opens.load(Ordering::SeqCst);
        assert_eq!(opens_before, 2);
        let error = runtime.refresh_if_changed().await.unwrap_err();
        assert!(error.to_string().contains("missing fixture"), "{error}");
        let opens = source.opens.load(Ordering::SeqCst);
        assert_eq!(opens, opens_before + 1);
        for _ in 0..3 {
            let snapshot = runtime.current().await;
            assert_eq!(snapshot.bindings.asr[0].model.version, "1.1.0");
        }
        assert!(!runtime.refresh_if_changed().await.unwrap());
        assert_eq!(source.opens.load(Ordering::SeqCst), opens);
        let _ = std::fs::remove_dir_all(directory);
    }
    #[tokio::test]
    async fn private_session_never_reaches_third_party_backend() {
        let private_mock = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "private ok",
                "tokens": []
            })))
            .mount(&private_mock)
            .await;
        let third_party = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "third party should not be called",
                "tokens": []
            })))
            .mount(&third_party)
            .await;

        let directory =
            std::env::temp_dir().join(format!("sap-compliance-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let private_path = directory.join("private.toml");
        let third_path = directory.join("third-party.toml");
        let private_bytes = b"private weights".to_vec();
        let third_bytes = b"third party weights".to_vec();
        let private_uri = "s3://models/private-asr/v1.bin";
        let third_uri = "s3://models/third-party-asr/v1.bin";
        std::fs::write(
            &private_path,
            manifest_toml_for(
                "private-asr",
                "private",
                true,
                false,
                private_uri,
                &sha256(&private_bytes),
            ),
        )
        .unwrap();
        std::fs::write(
            &third_path,
            manifest_toml_for(
                "third-party-asr",
                "open",
                false,
                true,
                third_uri,
                &sha256(&third_bytes),
            ),
        )
        .unwrap();
        let manifests = vec![private_path.clone(), third_path.clone()];
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (private_uri.to_owned(), private_bytes.clone()),
                (third_uri.to_owned(), third_bytes.clone()),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec = toml::from_str(&format!(
            "asr = [\
                {{ model = \"private-asr\", url = \"{}\" }},\
                {{ model = \"third-party-asr\", url = \"{}\" }}\
            ]",
            private_mock.uri(),
            third_party.uri(),
        ))
        .unwrap();
        let registry = ModelRegistry::load_paths(&manifests, CompliancePolicy::default()).unwrap();
        let backends = Arc::new(BackendRegistry::with_sidecar());
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let config = ModelPipelineConfig {
            filter_invented_text: true,
            manifests,
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline: pipeline.clone(),
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = Arc::new(ModelPipelineRuntime {
            runtime: std::sync::RwLock::new(PipelineRuntimeSettings::from_config(&config)),
            config,
            cache,
            backends,
            gpu_factory: crate::backends::gpu_factory(&crate::config::GpuWorkerConfig::default()),
            gpu_activity: Arc::new(StdMutex::new(GpuActivity::default())),
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown: tokio::sync::watch::channel(false).0,
            internal_token: None,
            current: RwLock::new(Some(Arc::new(built))),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            loaded: RwLock::new(pipeline_model_keys(&pipeline)),
            pipeline: RwLock::new(pipeline),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
            supports_source: AtomicBool::new(false),
            weights: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            managed: false,
        });
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let selected = runtime.pipeline_for(&requirements).await.unwrap();
        assert_eq!(selected.bindings.asr.len(), 1);
        assert_eq!(selected.bindings.asr[0].model.id, "private-asr");
        let expected_identity = runtime.current().await.transcriber.model_identity();
        let expected_models = runtime.current().await.transcriber.models();

        let transcriber = super::DynamicTranscriber::new(runtime);
        assert_eq!(transcriber.model_identity(), expected_identity);
        assert_eq!(transcriber.models(), expected_models);
        let samples: Vec<i16> = (0..16_000)
            .map(|index| {
                let t = index as f32 / 16_000.0;
                let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
                let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let tone = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                    + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
                ((tone * envelope * 0.6).clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
            })
            .collect();
        let wav = pcm16k_to_wav(&samples).unwrap();
        let policy = TranscribePolicy {
            compliance: Some(requirements),
            ..TranscribePolicy::default()
        };
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let transcript = transcriber.transcribe(audio, &policy).await.unwrap();
        assert_eq!(transcript.utterances[0].text, "private ok");
        assert_eq!(private_mock.received_requests().await.unwrap().len(), 1);
        assert!(
            third_party.received_requests().await.unwrap().is_empty(),
            "a private session must never reach a third-party backend"
        );

        let stages = MemoryStageStore::default();
        let output = transcriber
            .transcribe_output(audio, &policy, Some(&stages))
            .await
            .unwrap();
        assert_eq!(output.transcript.utterances[0].text, "private ok");
        assert!(
            stages.len() > 0,
            "DynamicTranscriber must forward stage saves"
        );
        let requests_after_first_segment = private_mock.received_requests().await.unwrap().len();
        let retry = transcriber
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap();
        assert_eq!(retry.utterances[0].text, "private ok");
        assert_eq!(
            private_mock.received_requests().await.unwrap().len(),
            requests_after_first_segment,
            "saved asr_segment stages must resume through DynamicTranscriber"
        );
        let _ = std::fs::remove_dir_all(directory);
    }
    #[tokio::test]
    async fn concurrent_different_compliance_requests_keep_provenance_scoped() {
        let private_mock = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({
                        "language": "en",
                        "choices": [{"message": {"content": "private ok"}, "logprobs": []}]
                    }))
                    .set_delay(std::time::Duration::from_millis(120)),
            )
            .mount(&private_mock)
            .await;
        let third_party = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({
                        "text": "third party ok",
                        "language": "en",
                        "tokens": [{
                            "text": " third party ok",
                            "confidence": 1.0,
                            "start": 0.0,
                            "end": 1.0
                        }]
                    }))
                    .set_delay(std::time::Duration::from_millis(20)),
            )
            .mount(&third_party)
            .await;

        let directory =
            std::env::temp_dir().join(format!("sap-compliance-race-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let private_path = directory.join("private.toml");
        let third_path = directory.join("third-party.toml");
        let private_bytes = b"private weights".to_vec();
        let third_bytes = b"third party weights".to_vec();
        let private_uri = "s3://models/private-asr/v1.bin";
        let third_uri = "s3://models/third-party-asr/v1.bin";
        std::fs::write(
            &private_path,
            manifest_toml_for(
                "private-asr",
                "private",
                true,
                false,
                private_uri,
                &sha256(&private_bytes),
            )
            .replace("protocol = \"onnx_asr\"", "protocol = \"qwen_chat\""),
        )
        .unwrap();
        std::fs::write(
            &third_path,
            manifest_toml_for(
                "third-party-asr",
                "open",
                false,
                true,
                third_uri,
                &sha256(&third_bytes),
            ),
        )
        .unwrap();
        let manifests = vec![private_path.clone(), third_path.clone()];
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (private_uri.to_owned(), private_bytes.clone()),
                (third_uri.to_owned(), third_bytes.clone()),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec = toml::from_str(&format!(
            "asr = [                {{ model = \"private-asr\", url = \"{}\" }},                {{ model = \"third-party-asr\", url = \"{}\" }}            ]",
            private_mock.uri(),
            third_party.uri(),
        ))
        .unwrap();
        let registry = ModelRegistry::load_paths(&manifests, CompliancePolicy::default()).unwrap();
        let backends = Arc::new(BackendRegistry::with_sidecar());
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let config = ModelPipelineConfig {
            filter_invented_text: true,
            manifests,
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline: pipeline.clone(),
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = Arc::new(ModelPipelineRuntime {
            runtime: std::sync::RwLock::new(PipelineRuntimeSettings::from_config(&config)),
            config,
            cache,
            backends,
            gpu_factory: crate::backends::gpu_factory(&crate::config::GpuWorkerConfig::default()),
            gpu_activity: Arc::new(StdMutex::new(GpuActivity::default())),
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown: tokio::sync::watch::channel(false).0,
            internal_token: None,
            current: RwLock::new(Some(Arc::new(built))),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            loaded: RwLock::new(pipeline_model_keys(&pipeline)),
            pipeline: RwLock::new(pipeline),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
            supports_source: AtomicBool::new(false),
            weights: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            managed: false,
        });
        let full_model_count = runtime.current().await.transcriber.models().len();
        let dynamic = Arc::new(super::DynamicTranscriber::new(runtime));
        let samples: Vec<i16> = (0..16_000)
            .map(|index| {
                let t = index as f32 / 16_000.0;
                let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
                let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let tone = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                    + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
                ((tone * envelope * 0.6).clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
            })
            .collect();
        let wav = pcm16k_to_wav(&samples).unwrap();
        let open_policy = TranscribePolicy {
            compliance: Some(ComplianceRequirements::for_level(ComplianceLevel::Open)),
            ..TranscribePolicy::default()
        };
        let private_policy = TranscribePolicy {
            compliance: Some(ComplianceRequirements::for_level(ComplianceLevel::Private)),
            ..TranscribePolicy::default()
        };

        // Open resolves first and waits on the slow model; private resolves next.
        let open_dynamic = dynamic.clone();
        let open_wav = wav.clone();
        let open_policy_task = open_policy.clone();
        let open = tokio::spawn(async move {
            open_dynamic
                .transcribe_output(
                    AudioInput {
                        bytes: &open_wav,
                        media_type: "audio/wav",
                    },
                    &open_policy_task,
                    None,
                )
                .await
                .unwrap()
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let private_dynamic = dynamic.clone();
        let private_wav = wav.clone();
        let private_policy_task = private_policy.clone();
        let private = tokio::spawn(async move {
            private_dynamic
                .transcribe_output(
                    AudioInput {
                        bytes: &private_wav,
                        media_type: "audio/wav",
                    },
                    &private_policy_task,
                    None,
                )
                .await
                .unwrap()
        });
        let open_output = open.await.unwrap();
        let private_output = private.await.unwrap();

        let open_models: Vec<&str> = open_output
            .transcript
            .model_provenance
            .iter()
            .filter(|entry| entry.purpose == ModelPurpose::Asr)
            .map(|entry| entry.model.as_str())
            .collect();
        let private_models: Vec<&str> = private_output
            .transcript
            .model_provenance
            .iter()
            .filter(|entry| entry.purpose == ModelPurpose::Asr)
            .map(|entry| entry.model.as_str())
            .collect();
        assert!(
            open_models.contains(&"private-asr"),
            "open models: {open_models:?}"
        );
        assert!(
            open_models.contains(&"third-party-asr"),
            "open models: {open_models:?}"
        );
        assert!(
            private_models.contains(&"private-asr"),
            "private models: {private_models:?}"
        );
        assert!(
            !private_models.contains(&"third-party-asr"),
            "private job provenance must not receive a model that did not run: {private_models:?}"
        );
        for output in [&open_output, &private_output] {
            for entry in &output.transcript.model_provenance {
                if entry.purpose == ModelPurpose::Asr {
                    assert_eq!(entry.version, "1.0.0");
                }
            }
        }
        assert_eq!(
            dynamic.models().len(),
            full_model_count,
            "models() must not be overwritten by whichever compliance policy resolved last"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    struct GatedSource {
        objects: BTreeMap<String, Vec<u8>>,
        block_uri: String,
        blocked: AtomicBool,
        hit: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait]
    impl WeightSource for GatedSource {
        async fn open(
            &self,
            uri: &str,
        ) -> Result<Box<dyn tokio::io::AsyncRead + Unpin + Send>, ModelError> {
            if uri == self.block_uri && !self.blocked.swap(true, Ordering::SeqCst) {
                self.hit.notify_one();
                self.release.notified().await;
            }
            let bytes = self
                .objects
                .get(uri)
                .cloned()
                .ok_or_else(|| ModelError::WeightSource(format!("missing fixture {uri}")))?;
            Ok(Box::new(std::io::Cursor::new(bytes)))
        }
    }

    #[tokio::test]
    async fn concurrent_reload_does_not_cache_stale_filtered_pipeline() {
        let directory =
            std::env::temp_dir().join(format!("sap-runtime-race-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let private_path = directory.join("private.toml");
        let open_path = directory.join("open.toml");
        let old_bytes = b"private one".to_vec();
        let new_bytes = b"private two".to_vec();
        let open_bytes = b"open one".to_vec();
        let old_uri = "s3://models/private/v1.bin";
        let new_uri = "s3://models/private/v2.bin";
        let open_uri = "s3://models/open/v1.bin";
        let write_private = |version: &str, uri: &str, bytes: &[u8]| {
            std::fs::write(
                &private_path,
                manifest_toml_for("private-asr", "private", true, false, uri, &sha256(bytes))
                    .replace("version = \"1.0.0\"", &format!("version = \"{version}\"")),
            )
            .unwrap();
        };
        write_private("1.0.0", old_uri, &old_bytes);
        std::fs::write(
            &open_path,
            manifest_toml_for(
                "open-asr",
                "open",
                false,
                true,
                open_uri,
                &sha256(&open_bytes),
            ),
        )
        .unwrap();
        let manifests = vec![private_path.clone(), open_path];
        let source = Arc::new(GatedSource {
            objects: BTreeMap::from([
                (old_uri.to_owned(), old_bytes.clone()),
                (new_uri.to_owned(), new_bytes),
                (open_uri.to_owned(), open_bytes),
            ]),
            block_uri: old_uri.to_owned(),
            blocked: AtomicBool::new(true),
            hit: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let spec: PipelineSpec = toml::from_str(
            "asr = [\
                { model = \"private-asr\", url = \"http://127.0.0.1:9\" },\
                { model = \"open-asr\", url = \"http://127.0.0.1:10\" }\
            ]",
        )
        .unwrap();
        let registry = ModelRegistry::load_paths(&manifests, CompliancePolicy::default()).unwrap();
        let backends = Arc::new(BackendRegistry::with_sidecar());
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let config = ModelPipelineConfig {
            filter_invented_text: true,
            manifests,
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline: pipeline.clone(),
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source.clone()));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = Arc::new(ModelPipelineRuntime {
            runtime: std::sync::RwLock::new(PipelineRuntimeSettings::from_config(&config)),
            config,
            cache,
            backends,
            gpu_factory: crate::backends::gpu_factory(&crate::config::GpuWorkerConfig::default()),
            gpu_activity: Arc::new(StdMutex::new(GpuActivity::default())),
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown: tokio::sync::watch::channel(false).0,
            internal_token: None,
            current: RwLock::new(Some(Arc::new(built))),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            loaded: RwLock::new(pipeline_model_keys(&pipeline)),
            pipeline: RwLock::new(pipeline),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
            supports_source: AtomicBool::new(false),
            weights: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            managed: false,
        });
        // Pre-populate the new version's cache so the reload does not need the
        // cache lock held by the in-flight old filtered build, then drop only
        // the old version's cache entries so that build blocks in the source.
        write_private("1.1.0", new_uri, b"private two");
        let new_registry =
            ModelRegistry::load_paths(&runtime.config.manifests, CompliancePolicy::default())
                .unwrap();
        let new_pipeline =
            ValidatedPipeline::from_spec(&runtime.config.spec, &new_registry, &runtime.backends)
                .unwrap();
        prepare_pipeline_weights(&new_pipeline, &runtime.cache)
            .await
            .unwrap();
        write_private("1.0.0", old_uri, &old_bytes);
        std::fs::remove_dir_all(runtime.cache.root().join("private-asr").join("1.0.0")).unwrap();
        source.blocked.store(false, Ordering::SeqCst);
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let slow_runtime = runtime.clone();
        let slow =
            tokio::spawn(async move { slow_runtime.pipeline_for(&requirements).await.unwrap() });
        source.hit.notified().await;

        write_private("1.1.0", new_uri, b"private two");
        assert!(runtime.refresh_if_changed().await.unwrap());
        source.release.notify_one();
        let stale = slow.await.unwrap();
        assert_eq!(stale.bindings.asr[0].model.version, "1.0.0");

        let fresh = runtime.pipeline_for(&requirements).await.unwrap();
        assert_eq!(fresh.bindings.asr[0].model.version, "1.1.0");
        assert_eq!(fresh.bindings.asr[0].model.id, "private-asr");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn pipeline_load_errors_fail_fast_except_in_api_only_role() {
        let directory =
            std::env::temp_dir().join(format!("sap-runtime-role-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let manifest_path = directory.join("asr.toml");
        std::fs::write(
            &manifest_path,
            manifest_toml("1.0.0", "s3://models/asr/v1.bin", &"a".repeat(64)),
        )
        .unwrap();
        let spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://127.0.0.1:9\" }]").unwrap();
        let registry = ModelRegistry::load_paths(
            std::slice::from_ref(&manifest_path),
            CompliancePolicy::default(),
        )
        .unwrap();
        let pipeline =
            ValidatedPipeline::from_spec(&spec, &registry, &BackendRegistry::with_sidecar())
                .unwrap();
        let config = ModelPipelineConfig {
            filter_invented_text: true,
            manifests: vec![manifest_path.clone()],
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline,
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        std::fs::remove_file(&manifest_path).unwrap();

        assert!(
            load_optional_runtime(
                Some(config.clone()),
                true,
                false,
                None,
                DeploymentCompliance::default(),
            )
            .await
            .unwrap()
            .is_none()
        );
        for (api, worker) in [(false, true), (true, true)] {
            let error = load_optional_runtime(
                Some(config.clone()),
                api,
                worker,
                None,
                DeploymentCompliance::default(),
            )
            .await
            .err()
            .unwrap();
            assert!(error.starts_with("model pipeline:"), "{error}");
        }
        assert!(
            load_optional_runtime(None, true, true, None, DeploymentCompliance::default())
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn managed_runtime_loads_and_unloads_models_on_demand() {
        let directory =
            std::env::temp_dir().join(format!("sap-runtime-managed-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let manifest_path = directory.join("asr.toml");
        let bytes = b"model version one".to_vec();
        let uri = "s3://models/asr/v1.bin";
        std::fs::write(&manifest_path, manifest_toml("1.0.0", uri, &sha256(&bytes))).unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri.to_owned(), bytes)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://127.0.0.1:9\" }]").unwrap();
        let registry = ModelRegistry::load_paths(
            std::slice::from_ref(&manifest_path),
            CompliancePolicy::default(),
        )
        .unwrap();
        let backends = Arc::new(BackendRegistry::with_sidecar());
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let config = ModelPipelineConfig {
            filter_invented_text: true,
            manifests: vec![manifest_path.clone()],
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline: pipeline.clone(),
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = ModelPipelineRuntime {
            runtime: std::sync::RwLock::new(PipelineRuntimeSettings::from_config(&config)),
            config,
            cache: Arc::new(ModelCache::new(directory.join("cache"), source)),
            backends,
            gpu_factory: crate::backends::gpu_factory(&GpuWorkerConfig::default()),
            gpu_activity: Arc::new(StdMutex::new(GpuActivity::default())),
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown: tokio::sync::watch::channel(false).0,
            internal_token: None,
            current: RwLock::new(None),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            pipeline: RwLock::new(pipeline),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
            supports_source: AtomicBool::new(false),
            loaded: RwLock::new(BTreeSet::new()),
            weights: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            managed: true,
        };
        let key = ModelKey::new("asr", "1.0.0");
        assert!(!runtime.is_ready().await);
        assert!(runtime.current_snapshot().await.is_err());
        runtime.load_model(&key).await.unwrap();
        assert_eq!(runtime.loaded_models().await, BTreeSet::from([key.clone()]));
        assert!(runtime.is_ready().await);
        assert!(runtime.current_snapshot().await.is_ok());
        runtime.unload_model(&key).await.unwrap();
        assert!(runtime.loaded_models().await.is_empty());
        assert!(!runtime.is_ready().await);
        assert!(runtime.current_snapshot().await.is_err());
        let _ = std::fs::remove_dir_all(directory);
    }
    #[test]
    fn gpu_memory_preflight_checks_all_transcribe_cpp_models() {
        let manifest = |id: &str, mb: u64| {
            format!(
                r#"
schema = 1
id = "{id}"
version = "1.0.0"
precision = "q4_k_m"
gpu_memory_mb = {mb}
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/{id}.gguf"
sha256 = "{}"
"#,
                "a".repeat(64)
            )
        };
        let registry = ModelRegistry::from_manifests(
            vec![
                ModelManifest::parse(&manifest("qwen3-asr", 8192)).unwrap(),
                ModelManifest::parse(&manifest("cohere-asr", 12288)).unwrap(),
            ],
            CompliancePolicy::default(),
        )
        .unwrap();
        let spec: PipelineSpec = toml::from_str(
            r#"
asr = [
  { model = "qwen3-asr", weight = 1.0 },
  { model = "cohere-asr", weight = 1.0 },
]
"#,
        )
        .unwrap();
        let backends = crate::backends::registry();
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        validate_gpu_memory(&pipeline, 24_576).unwrap();
        let error = validate_gpu_memory(&pipeline, 16_384)
            .unwrap_err()
            .to_string();
        assert!(error.contains("qwen3-asr"), "{error}");
        assert!(error.contains("cohere-asr"), "{error}");
        assert!(error.contains("20480"), "{error}");
        assert!(error.contains("16384"), "{error}");
        let error = validate_gpu_memory(&pipeline, 0).unwrap_err().to_string();
        assert!(error.contains("no GPU memory was detected"), "{error}");
        assert!(error.contains("SAP_GPU_MEMORY_MB"), "{error}");
        assert!(validate_gpu_memory(&pipeline, 20_480).is_ok());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn managed_runtime_unloads_transcribe_cpp_models_on_unload_and_refresh() {
        use std::os::unix::fs::PermissionsExt;

        use sap_gpu_worker::{ChildCommand, GpuFactoryConfig, SupervisorConfig};

        let directory =
            std::env::temp_dir().join(format!("sap-runtime-gpu-unload-{}", uuid::Uuid::now_v7()));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu model one".to_vec();
        let bytes2 = b"gpu model two v1".to_vec();
        let bytes2_v2 = b"gpu model two v2".to_vec();
        let manifest = |id: &str, version: &str, uri: &str, checksum: &str| {
            format!(
                r#"
schema = 1
id = "{id}"
version = "{version}"
precision = "q4_k_m"
gpu_memory_mb = 8192
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]
languages = ["en"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "{uri}"
sha256 = "{checksum}"
"#
            )
        };
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        let uri1 = "s3://models/gpu1/v1.gguf";
        let uri2 = "s3://models/gpu2/v1.gguf";
        let uri2_v2 = "s3://models/gpu2/v2.gguf";
        std::fs::write(
            &gpu1_path,
            manifest("gpu1", "1.0.0", uri1, &sha256(&bytes1)),
        )
        .unwrap();
        std::fs::write(
            &gpu2_path,
            manifest("gpu2", "1.0.0", uri2, &sha256(&bytes2)),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (uri1.to_owned(), bytes1),
                (uri2.to_owned(), bytes2),
                (uri2_v2.to_owned(), bytes2_v2.clone()),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec = toml::from_str(
            r#"
asr = [
  { model = "gpu1", weight = 1.0 },
  { model = "gpu2", weight = 1.0 },
]
"#,
        )
        .unwrap();
        let registry = ModelRegistry::load_paths(
            &[gpu1_path.clone(), gpu2_path.clone()],
            CompliancePolicy::default(),
        )
        .unwrap();
        let pipeline =
            ValidatedPipeline::from_spec(&spec, &registry, &crate::backends::registry()).unwrap();
        let config = ModelPipelineConfig {
            manifests: vec![gpu1_path, gpu2_path.clone()],
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline,
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            filter_invented_text: true,
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig {
                gpu_memory_mb: Some(24_576),
                ..GpuWorkerConfig::default()
            },
            worker_role: true,
        };

        let log = directory.join("child.log");
        let script = directory.join("fake-gpu-child.sh");
        let script_text = format!(
            r#"#!/bin/sh
printf '{{"type":"ready","protocol":1}}\n'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"request_id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"type":"load"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"models":\[{{"id":"\([^"]*\)".*/\1/p')
      version=$(printf '%s' "$line" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')
      precision=$(printf '%s' "$line" | sed -n 's/.*"precision":"\([^"]*\)".*/\1/p')
      printf 'load %s %s\n' "$model" "$version" >> "{}"
      printf '{{"type":"loaded","request_id":%s,"models":[{{"id":"%s","version":"%s","precision":"%s","backend":"fake"}}]}}\n' "$id" "$model" "$version" "$precision"
      ;;
    *'"type":"unload"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
      printf 'unload %s\n' "$model" >> "{}"
      printf '{{"type":"unloaded","request_id":%s,"model":"%s"}}\n' "$id" "$model"
      ;;
    *'"type":"shutdown"'*) exit 0 ;;
  esac
done
"#,
            log.display(),
            log.display()
        );
        std::fs::write(&script, script_text).unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        let mut supervisor = SupervisorConfig::new(ChildCommand::new(
            "/bin/sh",
            vec![script.display().to_string()],
        ));
        supervisor.load_timeout = std::time::Duration::from_secs(5);
        supervisor.transcribe_timeout = std::time::Duration::from_secs(5);
        supervisor.restart_backoff = std::time::Duration::ZERO;
        let factory = Arc::new(sap_gpu_worker::GpuBackendFactory::new(GpuFactoryConfig {
            supervisor,
            backend: "fake".into(),
            device: None,
        }));
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let runtime = ModelPipelineRuntime::load_managed_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();

        let key1 = ModelKey::new("gpu1", "1.0.0");
        let key2 = ModelKey::new("gpu2", "1.0.0");
        runtime.load_model(&key1).await.unwrap();
        runtime.load_model(&key2).await.unwrap();
        assert!(runtime.current_snapshot().await.is_ok());
        assert!(factory.supervisor().health_snapshot().models["gpu1"].loaded);
        assert!(factory.supervisor().health_snapshot().models["gpu2"].loaded);

        runtime.unload_model(&key1).await.unwrap();
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(log_text.contains("unload gpu1"), "{log_text}");
        let health = factory.supervisor().health_snapshot();
        assert!(!health.models["gpu1"].loaded);
        assert!(health.models["gpu2"].loaded);
        assert_eq!(
            runtime.loaded_models().await,
            BTreeSet::from([key2.clone()])
        );

        runtime.load_model(&key1).await.unwrap();
        assert!(runtime.current_snapshot().await.is_ok());
        std::fs::write(
            &gpu2_path,
            manifest("gpu2", "1.1.0", uri2_v2, &sha256(&bytes2_v2)),
        )
        .unwrap();
        assert!(runtime.refresh_if_changed().await.unwrap());
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(log_text.contains("unload gpu2"), "{log_text}");
        assert!(!factory.supervisor().health_snapshot().models["gpu2"].loaded);
        assert_eq!(runtime.loaded_models().await, BTreeSet::from([key1]));
        let key2_v2 = ModelKey::new("gpu2", "1.1.0");
        runtime.load_model(&key2_v2).await.unwrap();
        assert!(runtime.current_snapshot().await.is_ok());
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(log_text.contains("load gpu2 1.1.0"), "{log_text}");
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_refresh_defers_gpu_unload_until_old_snapshot_drops() {
        use std::os::unix::fs::PermissionsExt;

        use sap_gpu_worker::{ChildCommand, GpuFactoryConfig, SupervisorConfig};

        let directory =
            std::env::temp_dir().join(format!("sap-runtime-gpu-defer-{}", uuid::Uuid::now_v7()));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu keep".to_vec();
        let bytes2 = b"gpu remove".to_vec();
        let manifest = |id: &str, uri: &str, checksum: &str| {
            format!(
                r#"
schema = 1
id = "{id}"
version = "1.0.0"
precision = "q4_k_m"
gpu_memory_mb = 4096
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]
languages = ["en"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "{uri}"
sha256 = "{checksum}"
"#
            )
        };
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        let uri1 = "s3://models/gpu1/v1.gguf";
        let uri2 = "s3://models/gpu2/v1.gguf";
        std::fs::write(&gpu1_path, manifest("gpu1", uri1, &sha256(&bytes1))).unwrap();
        std::fs::write(&gpu2_path, manifest("gpu2", uri2, &sha256(&bytes2))).unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri1.to_owned(), bytes1), (uri2.to_owned(), bytes2)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let old_spec: PipelineSpec = toml::from_str(
            r#"
asr = [
  { model = "gpu2", weight = 1.0 },
  { model = "gpu1", weight = 1.0 },
]
"#,
        )
        .unwrap();
        let new_spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap();
        let registry = ModelRegistry::load_paths(
            &[gpu1_path.clone(), gpu2_path.clone()],
            CompliancePolicy::default(),
        )
        .unwrap();
        let pipeline =
            ValidatedPipeline::from_spec(&old_spec, &registry, &crate::backends::registry())
                .unwrap();
        let config = ModelPipelineConfig {
            manifests: vec![gpu1_path.clone(), gpu2_path],
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec: old_spec,
            pipeline,
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            filter_invented_text: true,
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig {
                gpu_memory_mb: Some(16_384),
                ..GpuWorkerConfig::default()
            },
            worker_role: true,
        };
        let log = directory.join("child.log");
        let script = directory.join("fake-gpu-child.sh");
        let script_text = format!(
            r#"#!/bin/sh
printf '{{"type":"ready","protocol":1}}\n'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"request_id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"type":"load"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"models":\[{{"id":"\([^"]*\)".*/\1/p')
      version=$(printf '%s' "$line" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')
      precision=$(printf '%s' "$line" | sed -n 's/.*"precision":"\([^"]*\)".*/\1/p')
      printf 'load %s %s\n' "$model" "$version" >> "{}"
      printf '{{"type":"loaded","request_id":%s,"models":[{{"id":"%s","version":"%s","precision":"%s","backend":"fake"}}]}}\n' "$id" "$model" "$version" "$precision"
      ;;
    *'"type":"unload"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
      printf 'unload %s\n' "$model" >> "{}"
      printf '{{"type":"unloaded","request_id":%s,"model":"%s"}}\n' "$id" "$model"
      ;;
    *'"type":"transcribe"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
      printf 'transcribe %s\n' "$model" >> "{}"
      printf '{{"type":"result","request_id":%s,"clips":[{{"status":"ok","transcript":{{"status":"final","language":"en","utterances":[],"model_provenance":[],"skipped_speaker_ids":[],"warnings":[]}}}}]}}\n' "$id"
      ;;
    *'"type":"shutdown"'*) exit 0 ;;
  esac
done
"#,
            log.display(),
            log.display(),
            log.display()
        );
        std::fs::write(&script, script_text).unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        let mut supervisor = SupervisorConfig::new(ChildCommand::new(
            "/bin/sh",
            vec![script.display().to_string()],
        ));
        supervisor.load_timeout = std::time::Duration::from_secs(5);
        supervisor.transcribe_timeout = std::time::Duration::from_secs(5);
        supervisor.restart_backoff = std::time::Duration::ZERO;
        let factory = Arc::new(sap_gpu_worker::GpuBackendFactory::new(GpuFactoryConfig {
            supervisor,
            backend: "fake".into(),
            device: None,
        }));
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = ModelPipelineRuntime::load_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        let old_snapshot = runtime.current().await;
        assert_eq!(old_snapshot.asr.models()[0].model, "gpu2");
        assert_eq!(old_snapshot.asr.supported_languages(), Some(&["en"][..]));
        assert!(factory.supervisor().health_snapshot().models["gpu2"].loaded);

        runtime.set_test_spec(new_spec);
        runtime.config.manifests = vec![gpu1_path.clone()];
        let updated = format!("{}\n", std::fs::read_to_string(&gpu1_path).unwrap());
        std::fs::write(&gpu1_path, updated).unwrap();
        assert!(runtime.refresh_if_changed().await.unwrap());
        assert!(
            factory.supervisor().health_snapshot().models["gpu2"].loaded,
            "removed model must stay loaded while old snapshot is live"
        );
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(!log_text.contains("unload gpu2"), "{log_text}");

        let wav = sap_processing::pcm16k_to_wav(&[0_i16; 1600]).unwrap();
        old_snapshot
            .asr
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("transcribe gpu2")
        );
        let new_snapshot = runtime.current_snapshot().await.unwrap();
        assert_eq!(new_snapshot.asr.models()[0].model, "gpu1");
        new_snapshot
            .asr
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();

        drop(old_snapshot);
        let mut unloaded = false;
        for _ in 0..200 {
            let log_text = std::fs::read_to_string(&log).unwrap();
            if log_text.contains("unload gpu2")
                && !factory.supervisor().health_snapshot().models["gpu2"].loaded
            {
                unloaded = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(unloaded, "gpu2 should unload after old snapshot drops");
        assert!(factory.supervisor().health_snapshot().models["gpu1"].loaded);
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }
    #[test]
    fn gpu_model_departures_compare_backend_version_and_removed_ids() {
        let manifest = |id: &str, version: &str, backend: &str, extra: &str| {
            format!(
                r#"
schema = 1
id = "{id}"
version = "{version}"
precision = "q4_k_m"
gpu_memory_mb = 4096
backend = "{backend}"
{extra}

[capabilities]
stages = ["asr"]
languages = ["en"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/{id}-{version}.gguf"
sha256 = "{}"
"#,
                "a".repeat(64)
            )
        };
        let build = |manifests: Vec<String>, spec: &str| {
            let manifests = manifests
                .into_iter()
                .map(|source| ModelManifest::parse(&source).unwrap())
                .collect();
            let registry =
                ModelRegistry::from_manifests(manifests, CompliancePolicy::default()).unwrap();
            let spec: PipelineSpec = toml::from_str(spec).unwrap();
            ValidatedPipeline::from_spec(&spec, &registry, &crate::backends::registry()).unwrap()
        };
        let previous = build(
            vec![manifest("gpu1", "1.0.0", "transcribe_cpp", "")],
            "asr = [{ model = \"gpu1\", weight = 1.0 }]",
        );
        let same = build(
            vec![manifest("gpu1", "1.0.0", "transcribe_cpp", "")],
            "asr = [{ model = \"gpu1\", weight = 1.0 }]",
        );
        assert!(gpu_model_departures(&previous, &same).is_empty());

        let changed_version = build(
            vec![manifest("gpu1", "2.0.0", "transcribe_cpp", "")],
            "asr = [{ model = \"gpu1\", weight = 1.0 }]",
        );
        assert!(
            gpu_model_departures(&previous, &changed_version).is_empty(),
            "changed GPU version replaces under the same id; old snapshot guard handles staleness"
        );

        let changed_backend = build(
            vec![manifest(
                "gpu1",
                "1.0.0",
                "sidecar",
                "protocol = \"onnx_asr\"",
            )],
            "asr = [{ model = \"gpu1\", weight = 1.0, url = \"http://127.0.0.1:9\" }]",
        );
        let departures = gpu_model_departures(&previous, &changed_backend);
        assert_eq!(departures.len(), 1);
        assert_eq!(departures[0].id, "gpu1");

        let removed = build(
            vec![manifest("other", "1.0.0", "transcribe_cpp", "")],
            "asr = [{ model = \"other\", weight = 1.0 }]",
        );
        let departures = gpu_model_departures(&previous, &removed);
        assert_eq!(departures.len(), 1);
        assert_eq!(departures[0].id, "gpu1");
        assert_eq!(departures[0].version, "1.0.0");
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn load_model_failure_after_gpu_load_rolls_back_supervisor_model() {
        use std::os::unix::fs::PermissionsExt;

        use sap_gpu_worker::{ChildCommand, GpuFactoryConfig, SupervisorConfig};

        let directory =
            std::env::temp_dir().join(format!("sap-runtime-gpu-rollback-{}", uuid::Uuid::now_v7()));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let gpu_bytes = b"gpu model".to_vec();
        let whisper_bytes = b"this is not a tar archive".to_vec();
        let gpu_path = manifests.join("gpu1.toml");
        let whisper_path = manifests.join("whisper.toml");
        let gpu_uri = "s3://models/gpu1/v1.gguf";
        let whisper_uri = "s3://models/whisper/v1.tar";
        std::fs::write(
            &gpu_path,
            format!(
                r#"
schema = 1
id = "gpu1"
version = "1.0.0"
precision = "q4_k_m"
gpu_memory_mb = 4096
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "{gpu_uri}"
sha256 = "{}"
"#,
                sha256(&gpu_bytes)
            ),
        )
        .unwrap();
        std::fs::write(
            &whisper_path,
            format!(
                r#"
schema = 1
id = "whisper"
version = "1.0.0"
architecture = "whisper"
backend = "native"

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "{whisper_uri}"
sha256 = "{}"
"#,
                sha256(&whisper_bytes)
            ),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (gpu_uri.to_owned(), gpu_bytes),
                (whisper_uri.to_owned(), whisper_bytes),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec = toml::from_str(
            r#"
asr = [
  { model = "gpu1", weight = 1.0 },
  { model = "whisper", weight = 1.0 },
]
"#,
        )
        .unwrap();
        let registry = ModelRegistry::load_paths(
            &[gpu_path.clone(), whisper_path.clone()],
            CompliancePolicy::default(),
        )
        .unwrap();
        let pipeline =
            ValidatedPipeline::from_spec(&spec, &registry, &crate::backends::registry()).unwrap();
        let config = ModelPipelineConfig {
            manifests: vec![gpu_path, whisper_path],
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline,
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            filter_invented_text: true,
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let log = directory.join("child.log");
        let script = directory.join("fake-gpu-child.sh");
        let script_text = format!(
            r#"#!/bin/sh
printf '{{"type":"ready","protocol":1}}\n'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"request_id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"type":"load"'*)
      printf 'load gpu1\n' >> "{}"
      printf '{{"type":"loaded","request_id":%s,"models":[{{"id":"gpu1","version":"1.0.0","precision":"q4_k_m","backend":"fake"}}]}}\n' "$id"
      ;;
    *'"type":"unload"'*)
      printf 'unload gpu1\n' >> "{}"
      printf '{{"type":"unloaded","request_id":%s,"model":"gpu1"}}\n' "$id"
      ;;
    *'"type":"shutdown"'*) exit 0 ;;
  esac
done
"#,
            log.display(),
            log.display()
        );
        std::fs::write(&script, script_text).unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        let mut supervisor = SupervisorConfig::new(ChildCommand::new(
            "/bin/sh",
            vec![script.display().to_string()],
        ));
        supervisor.load_timeout = std::time::Duration::from_secs(5);
        supervisor.restart_backoff = std::time::Duration::ZERO;
        let factory = Arc::new(sap_gpu_worker::GpuBackendFactory::new(GpuFactoryConfig {
            supervisor,
            backend: "fake".into(),
            device: None,
        }));
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let runtime = ModelPipelineRuntime::load_managed_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        runtime
            .load_model(&ModelKey::new("gpu1", "1.0.0"))
            .await
            .unwrap();
        let error = runtime
            .load_model(&ModelKey::new("whisper", "1.0.0"))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("model asset") || error.to_string().contains("archive"),
            "{error}"
        );
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(log_text.contains("load gpu1"), "{log_text}");
        assert!(log_text.contains("unload gpu1"), "{log_text}");
        assert!(
            !factory
                .supervisor()
                .health_snapshot()
                .models
                .get("gpu1")
                .is_some_and(|model| model.loaded),
            "failed rebuild must unload GPU model loaded during build"
        );
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }
    fn write_fake_gpu_script(log: &std::path::Path, script: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        let text = format!(
            r#"#!/bin/sh
printf '{{"type":"ready","protocol":1}}\n'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"request_id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"type":"load"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"models":\[{{"id":"\([^"]*\)".*/\1/p')
      version=$(printf '%s' "$line" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')
      precision=$(printf '%s' "$line" | sed -n 's/.*"precision":"\([^"]*\)".*/\1/p')
      printf 'load %s %s\n' "$model" "$version" >> "{}"
      printf '{{"type":"loaded","request_id":%s,"models":[{{"id":"%s","version":"%s","precision":"%s","backend":"fake"}}]}}\n' "$id" "$model" "$version" "$precision"
      ;;
    *'"type":"unload"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
      printf 'unload %s\n' "$model" >> "{}"
      printf '{{"type":"unloaded","request_id":%s,"model":"%s"}}\n' "$id" "$model"
      ;;
    *'"type":"transcribe"'*)
      model=$(printf '%s' "$line" | sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
      printf 'transcribe %s\n' "$model" >> "{}"
      printf '{{"type":"result","request_id":%s,"clips":[{{"status":"ok","transcript":{{"status":"final","language":"en","utterances":[],"model_provenance":[],"skipped_speaker_ids":[],"warnings":[]}}}}]}}\n' "$id"
      ;;
    *'"type":"shutdown"'*) exit 0 ;;
  esac
done
"#,
            log.display(),
            log.display(),
            log.display()
        );
        std::fs::write(script, text).unwrap();
        let mut permissions = std::fs::metadata(script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(script, permissions).unwrap();
    }

    fn gpu_test_manifest(
        id: &str,
        version: &str,
        uri: &str,
        checksum: &str,
        level: Option<&str>,
    ) -> String {
        let compliance = level.map_or_else(String::new, |level| {
            format!(
                "\n[compliance]\nlevel = \"{level}\"\nzero_retention = true\nforeign_residency = false\n"
            )
        });
        format!(
            r#"
schema = 1
id = "{id}"
version = "{version}"
precision = "q4_k_m"
gpu_memory_mb = 4096
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]
languages = ["en"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"
{compliance}
[weights]
uri = "{uri}"
sha256 = "{checksum}"
"#
        )
    }

    fn gpu_test_config(
        directory: &std::path::Path,
        manifests: Vec<std::path::PathBuf>,
        spec: PipelineSpec,
    ) -> ModelPipelineConfig {
        let registry = ModelRegistry::load_paths(&manifests, CompliancePolicy::default()).unwrap();
        let pipeline =
            ValidatedPipeline::from_spec(&spec, &registry, &crate::backends::registry()).unwrap();
        ModelPipelineConfig {
            manifests,
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline,
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            filter_invented_text: true,
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig {
                gpu_memory_mb: Some(16_384),
                ..GpuWorkerConfig::default()
            },
            worker_role: true,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deferred_unload_cancels_when_departed_model_is_readded_while_old_snapshot_lives() {
        use sap_gpu_worker::{ChildCommand, GpuFactoryConfig, SupervisorConfig};

        let directory =
            std::env::temp_dir().join(format!("sap-runtime-gpu-readd-{}", uuid::Uuid::now_v7()));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu one".to_vec();
        let bytes2 = b"gpu two".to_vec();
        let uri1 = "s3://models/gpu1.gguf";
        let uri2 = "s3://models/gpu2.gguf";
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        std::fs::write(
            &gpu1_path,
            gpu_test_manifest("gpu1", "1.0.0", uri1, &sha256(&bytes1), None),
        )
        .unwrap();
        std::fs::write(
            &gpu2_path,
            gpu_test_manifest("gpu2", "1.0.0", uri2, &sha256(&bytes2), None),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri1.to_owned(), bytes1), (uri2.to_owned(), bytes2)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let old_spec: PipelineSpec = toml::from_str(
            "asr = [{ model = \"gpu2\", weight = 1.0 }, { model = \"gpu1\", weight = 1.0 }]",
        )
        .unwrap();
        let reduced_spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap();
        let config = gpu_test_config(
            &directory,
            vec![gpu1_path.clone(), gpu2_path.clone()],
            old_spec.clone(),
        );
        let log = directory.join("child.log");
        let script = directory.join("fake-gpu-child.sh");
        write_fake_gpu_script(&log, &script);
        let mut supervisor = SupervisorConfig::new(ChildCommand::new(
            "/bin/sh",
            vec![script.display().to_string()],
        ));
        supervisor.load_timeout = std::time::Duration::from_secs(5);
        supervisor.transcribe_timeout = std::time::Duration::from_secs(5);
        supervisor.restart_backoff = std::time::Duration::ZERO;
        let factory = Arc::new(sap_gpu_worker::GpuBackendFactory::new(GpuFactoryConfig {
            supervisor,
            backend: "fake".into(),
            device: None,
        }));
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = ModelPipelineRuntime::load_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        let old_snapshot = runtime.current().await;
        runtime.set_test_spec(reduced_spec);
        runtime.config.manifests = vec![gpu1_path.clone()];
        let updated = format!("{}\n", std::fs::read_to_string(&gpu1_path).unwrap());
        std::fs::write(&gpu1_path, updated).unwrap();
        assert!(runtime.refresh_if_changed().await.unwrap());
        assert!(factory.supervisor().health_snapshot().models["gpu2"].loaded);
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap()
                .contains("unload gpu2")
        );

        // Re-add the departed id/version while the old snapshot still keeps it alive.
        runtime.set_test_spec(old_spec);
        runtime.config.manifests = vec![gpu1_path.clone(), gpu2_path];
        let updated = format!("{}\n", std::fs::read_to_string(&gpu1_path).unwrap());
        std::fs::write(&gpu1_path, updated).unwrap();
        assert!(runtime.refresh_if_changed().await.unwrap());
        let new_snapshot = runtime.current_snapshot().await.unwrap();
        assert_eq!(new_snapshot.asr.models()[0].model, "gpu2");

        drop(old_snapshot);
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let health = factory.supervisor().health_snapshot();
        assert!(
            health.models["gpu2"].loaded,
            "re-added model must not be unloaded by the cancelled deferred task"
        );
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(!log_text.contains("unload gpu2"), "{log_text}");
        let wav = pcm16k_to_wav(&[0_i16; 1600]).unwrap();
        new_snapshot
            .asr
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn filtered_snapshot_and_shadow_transcriber_keep_departed_gpu_model_alive() {
        use sap_gpu_worker::{ChildCommand, GpuFactoryConfig, SupervisorConfig};

        let directory =
            std::env::temp_dir().join(format!("sap-runtime-gpu-filtered-{}", uuid::Uuid::now_v7()));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu one".to_vec();
        let bytes2 = b"gpu two".to_vec();
        let uri1 = "s3://models/gpu1.gguf";
        let uri2 = "s3://models/gpu2.gguf";
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        std::fs::write(
            &gpu1_path,
            gpu_test_manifest("gpu1", "1.0.0", uri1, &sha256(&bytes1), Some("open")),
        )
        .unwrap();
        std::fs::write(
            &gpu2_path,
            gpu_test_manifest("gpu2", "1.0.0", uri2, &sha256(&bytes2), Some("local")),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri1.to_owned(), bytes1), (uri2.to_owned(), bytes2)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let old_spec: PipelineSpec = toml::from_str(
            "asr = [{ model = \"gpu2\", weight = 1.0 }, { model = \"gpu1\", weight = 1.0 }]",
        )
        .unwrap();
        let new_spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap();
        let config = gpu_test_config(&directory, vec![gpu1_path.clone(), gpu2_path], old_spec);
        let log = directory.join("child.log");
        let script = directory.join("fake-gpu-child.sh");
        write_fake_gpu_script(&log, &script);
        let mut supervisor = SupervisorConfig::new(ChildCommand::new(
            "/bin/sh",
            vec![script.display().to_string()],
        ));
        supervisor.load_timeout = std::time::Duration::from_secs(5);
        supervisor.transcribe_timeout = std::time::Duration::from_secs(5);
        supervisor.restart_backoff = std::time::Duration::ZERO;
        let factory = Arc::new(sap_gpu_worker::GpuBackendFactory::new(GpuFactoryConfig {
            supervisor,
            backend: "fake".into(),
            device: None,
        }));
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = ModelPipelineRuntime::load_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        let private = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let filtered = runtime.pipeline_for(&private).await.unwrap();
        assert_eq!(filtered.asr.models()[0].model, "gpu2");
        runtime.set_test_spec(new_spec);
        runtime.config.manifests = vec![gpu1_path.clone()];
        let updated = format!("{}\n", std::fs::read_to_string(&gpu1_path).unwrap());
        std::fs::write(&gpu1_path, updated).unwrap();
        assert!(runtime.refresh_if_changed().await.unwrap());
        assert!(
            factory.supervisor().health_snapshot().models["gpu2"].loaded,
            "old filtered snapshot must keep departed GPU model alive"
        );
        let wav = pcm16k_to_wav(&[0_i16; 1600]).unwrap();
        filtered
            .asr
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        let shadow = filtered.asr.clone();
        drop(filtered);
        for _ in 0..4 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            factory.supervisor().health_snapshot().models["gpu2"].loaded,
            "cloned shadow transcriber must keep the GPU model alive"
        );
        shadow
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        drop(shadow);
        let mut unloaded = false;
        for _ in 0..200 {
            let log_text = std::fs::read_to_string(&log).unwrap();
            if log_text.contains("unload gpu2")
                && !factory.supervisor().health_snapshot().models["gpu2"].loaded
            {
                unloaded = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            unloaded,
            "gpu2 should unload after filtered/shadow refs drop"
        );
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }
    fn write_gpu_test_factory(
        directory: &std::path::Path,
    ) -> (Arc<sap_gpu_worker::GpuBackendFactory>, std::path::PathBuf) {
        let log = directory.join("child.log");
        let script = directory.join("fake-gpu-child.sh");
        write_fake_gpu_script(&log, &script);
        let mut supervisor = sap_gpu_worker::SupervisorConfig::new(
            sap_gpu_worker::ChildCommand::new("/bin/sh", vec![script.display().to_string()]),
        );
        supervisor.load_timeout = std::time::Duration::from_secs(5);
        supervisor.transcribe_timeout = std::time::Duration::from_secs(5);
        supervisor.restart_backoff = std::time::Duration::ZERO;
        let factory = Arc::new(sap_gpu_worker::GpuBackendFactory::new(
            sap_gpu_worker::GpuFactoryConfig {
                supervisor,
                backend: "fake".into(),
                device: None,
            },
        ));
        (factory, log)
    }

    fn bad_whisper_manifest(uri: &str, bytes: &[u8]) -> String {
        format!(
            r#"
schema = 1
id = "whisper"
version = "1.0.0"
architecture = "whisper"
backend = "native"

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "{uri}"
sha256 = "{}"
"#,
            sha256(bytes)
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_refresh_rolls_back_failed_same_id_gpu_upgrade() {
        let directory = std::env::temp_dir().join(format!(
            "sap-runtime-gpu-upgrade-rollback-{}",
            uuid::Uuid::now_v7()
        ));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu one v1".to_vec();
        let bytes2 = b"gpu one v2".to_vec();
        let whisper_bytes = b"not a tar archive".to_vec();
        let uri1 = "s3://models/gpu1/v1.gguf";
        let uri2 = "s3://models/gpu1/v2.gguf";
        let whisper_uri = "s3://models/whisper/v1.tar";
        let gpu_path = manifests.join("gpu1.toml");
        let whisper_path = manifests.join("whisper.toml");
        std::fs::write(
            &gpu_path,
            gpu_test_manifest("gpu1", "1.0.0", uri1, &sha256(&bytes1), None),
        )
        .unwrap();
        let bytes2_checksum = sha256(&bytes2);
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (uri1.to_owned(), bytes1),
                (uri2.to_owned(), bytes2),
                (whisper_uri.to_owned(), whisper_bytes.clone()),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let old_spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap();
        let config = gpu_test_config(&directory, vec![gpu_path.clone()], old_spec);
        let (factory, log) = write_gpu_test_factory(&directory);
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = ModelPipelineRuntime::load_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        let old_snapshot = runtime.current().await;
        assert_eq!(old_snapshot.asr.models()[0].model, "gpu1");

        std::fs::write(
            &gpu_path,
            gpu_test_manifest("gpu1", "2.0.0", uri2, &bytes2_checksum, None),
        )
        .unwrap();
        std::fs::write(
            &whisper_path,
            bad_whisper_manifest(whisper_uri, &whisper_bytes),
        )
        .unwrap();
        runtime.config.manifests = vec![gpu_path.clone(), whisper_path];
        runtime.set_test_spec(
            toml::from_str(
                r#"
asr = [
  { model = "gpu1", weight = 1.0 },
  { model = "whisper", weight = 1.0 },
]
"#,
            )
            .unwrap(),
        );
        let error = runtime.refresh_if_changed().await.unwrap_err();
        assert!(
            error.to_string().contains("model asset") || error.to_string().contains("archive"),
            "{error}"
        );
        let health = factory.supervisor().health_snapshot();
        assert_eq!(health.models["gpu1"].version, "1.0.0");
        assert_eq!(health.models["gpu1"].precision, "q4_k_m");
        assert!(health.models["gpu1"].loaded);
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(log_text.contains("load gpu1 1.0.0"), "{log_text}");
        assert!(log_text.contains("load gpu1 2.0.0"), "{log_text}");
        let wav = pcm16k_to_wav(&[0_i16; 1600]).unwrap();
        old_snapshot
            .asr
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("transcribe gpu1")
        );
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_refresh_unloads_new_gpu_model_when_later_stage_fails() {
        let directory = std::env::temp_dir().join(format!(
            "sap-runtime-gpu-new-rollback-{}",
            uuid::Uuid::now_v7()
        ));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let gpu1_bytes = b"gpu one".to_vec();
        let gpu2_bytes = b"gpu two".to_vec();
        let whisper_bytes = b"not a tar archive".to_vec();
        let gpu1_uri = "s3://models/gpu1/v1.gguf";
        let gpu2_uri = "s3://models/gpu2/v1.gguf";
        let whisper_uri = "s3://models/whisper/v1.tar";
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        let whisper_path = manifests.join("whisper.toml");
        std::fs::write(
            &gpu1_path,
            gpu_test_manifest("gpu1", "1.0.0", gpu1_uri, &sha256(&gpu1_bytes), None),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (gpu1_uri.to_owned(), gpu1_bytes),
                (gpu2_uri.to_owned(), gpu2_bytes.clone()),
                (whisper_uri.to_owned(), whisper_bytes.clone()),
            ]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let old_spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap();
        let config = gpu_test_config(&directory, vec![gpu1_path.clone()], old_spec);
        let (factory, log) = write_gpu_test_factory(&directory);
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = ModelPipelineRuntime::load_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        let old_snapshot = runtime.current().await;

        std::fs::write(
            &gpu2_path,
            gpu_test_manifest("gpu2", "1.0.0", gpu2_uri, &sha256(&gpu2_bytes), None),
        )
        .unwrap();
        std::fs::write(
            &whisper_path,
            bad_whisper_manifest(whisper_uri, &whisper_bytes),
        )
        .unwrap();
        runtime.config.manifests = vec![gpu1_path.clone(), gpu2_path, whisper_path];
        runtime.set_test_spec(
            toml::from_str(
                r#"
asr = [
  { model = "gpu2", weight = 1.0 },
  { model = "whisper", weight = 1.0 },
]
"#,
            )
            .unwrap(),
        );
        let error = runtime.refresh_if_changed().await.unwrap_err();
        assert!(
            error.to_string().contains("model asset") || error.to_string().contains("archive"),
            "{error}"
        );
        let health = factory.supervisor().health_snapshot();
        assert!(
            !health.models.get("gpu2").is_some_and(|model| model.loaded),
            "new GPU model must be unloaded after failed build"
        );
        assert!(health.models["gpu1"].loaded);
        let log_text = std::fs::read_to_string(&log).unwrap();
        assert!(log_text.contains("load gpu2 1.0.0"), "{log_text}");
        assert!(log_text.contains("unload gpu2"), "{log_text}");
        let wav = pcm16k_to_wav(&[0_i16; 1600]).unwrap();
        old_snapshot
            .asr
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_unload_waits_for_active_gpu_snapshot_lease() {
        let directory = std::env::temp_dir().join(format!(
            "sap-runtime-gpu-managed-lease-{}",
            uuid::Uuid::now_v7()
        ));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes = b"gpu one".to_vec();
        let uri = "s3://models/gpu1/v1.gguf";
        let gpu_path = manifests.join("gpu1.toml");
        std::fs::write(
            &gpu_path,
            gpu_test_manifest("gpu1", "1.0.0", uri, &sha256(&bytes), None),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri.to_owned(), bytes)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap();
        let config = gpu_test_config(&directory, vec![gpu_path], spec);
        let (factory, log) = write_gpu_test_factory(&directory);
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let runtime = Arc::new(
            ModelPipelineRuntime::load_managed_for_test(
                config,
                DeploymentCompliance::default(),
                factory.clone(),
                cache,
            )
            .await
            .unwrap(),
        );
        let key = ModelKey::new("gpu1", "1.0.0");
        runtime.load_model(&key).await.unwrap();
        let snapshot = runtime.current().await;
        assert_eq!(factory.supervisor().active_ref_count("gpu1"), 1);
        let unload_runtime = runtime.clone();
        let unload_key = key.clone();
        let handle = tokio::spawn(async move { unload_runtime.unload_model(&unload_key).await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!handle.is_finished(), "unload must wait for active lease");
        assert!(factory.supervisor().health_snapshot().models["gpu1"].loaded);
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap()
                .contains("unload gpu1")
        );
        drop(snapshot);
        handle.await.unwrap().unwrap();
        assert!(!factory.supervisor().health_snapshot().models["gpu1"].loaded);
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("unload gpu1")
        );
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_refresh_waits_for_active_gpu_snapshot_lease() {
        let directory = std::env::temp_dir().join(format!(
            "sap-runtime-gpu-managed-refresh-lease-{}",
            uuid::Uuid::now_v7()
        ));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu one".to_vec();
        let bytes2 = b"gpu two".to_vec();
        let uri1 = "s3://models/gpu1/v1.gguf";
        let uri2 = "s3://models/gpu2/v1.gguf";
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        std::fs::write(
            &gpu1_path,
            gpu_test_manifest("gpu1", "1.0.0", uri1, &sha256(&bytes1), None),
        )
        .unwrap();
        std::fs::write(
            &gpu2_path,
            gpu_test_manifest("gpu2", "1.0.0", uri2, &sha256(&bytes2), None),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri1.to_owned(), bytes1), (uri2.to_owned(), bytes2)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let spec: PipelineSpec = toml::from_str(
            r#"
asr = [
  { model = "gpu1", weight = 1.0 },
  { model = "gpu2", weight = 1.0 },
]
"#,
        )
        .unwrap();
        let config = gpu_test_config(&directory, vec![gpu1_path, gpu2_path.clone()], spec);
        let (factory, log) = write_gpu_test_factory(&directory);
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = Arc::new(
            ModelPipelineRuntime::load_managed_for_test(
                config,
                DeploymentCompliance::default(),
                factory.clone(),
                cache,
            )
            .await
            .unwrap(),
        );
        runtime
            .load_model(&ModelKey::new("gpu1", "1.0.0"))
            .await
            .unwrap();
        runtime
            .load_model(&ModelKey::new("gpu2", "1.0.0"))
            .await
            .unwrap();
        let old_snapshot = runtime.current().await;
        assert_eq!(factory.supervisor().active_ref_count("gpu1"), 1);
        Arc::get_mut(&mut runtime)
            .unwrap()
            .set_test_spec(toml::from_str("asr = [{ model = \"gpu2\", weight = 1.0 }]").unwrap());
        let updated = format!("{}\n", std::fs::read_to_string(&gpu2_path).unwrap());
        std::fs::write(&gpu2_path, updated).unwrap();
        let refresh_runtime = runtime.clone();
        let handle = tokio::spawn(async move { refresh_runtime.refresh_if_changed().await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!handle.is_finished(), "refresh must wait for active lease");
        assert!(factory.supervisor().health_snapshot().models["gpu1"].loaded);
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap()
                .contains("unload gpu1")
        );
        drop(old_snapshot);
        handle.await.unwrap().unwrap();
        assert!(!factory.supervisor().health_snapshot().models["gpu1"].loaded);
        assert!(factory.supervisor().health_snapshot().models["gpu2"].loaded);
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("unload gpu1")
        );
        runtime.shutdown_gpu().await;
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_cancels_pending_deferred_gpu_unload() {
        let directory = std::env::temp_dir().join(format!(
            "sap-runtime-gpu-shutdown-cancel-{}",
            uuid::Uuid::now_v7()
        ));
        let manifests = directory.join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        let bytes1 = b"gpu one".to_vec();
        let bytes2 = b"gpu two".to_vec();
        let uri1 = "s3://models/gpu1/v1.gguf";
        let uri2 = "s3://models/gpu2/v1.gguf";
        let gpu1_path = manifests.join("gpu1.toml");
        let gpu2_path = manifests.join("gpu2.toml");
        std::fs::write(
            &gpu1_path,
            gpu_test_manifest("gpu1", "1.0.0", uri1, &sha256(&bytes1), None),
        )
        .unwrap();
        std::fs::write(
            &gpu2_path,
            gpu_test_manifest("gpu2", "1.0.0", uri2, &sha256(&bytes2), None),
        )
        .unwrap();
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([(uri1.to_owned(), bytes1), (uri2.to_owned(), bytes2)]),
            opens: std::sync::atomic::AtomicUsize::new(0),
        });
        let old_spec: PipelineSpec = toml::from_str(
            r#"
asr = [
  { model = "gpu1", weight = 1.0 },
  { model = "gpu2", weight = 1.0 },
]
"#,
        )
        .unwrap();
        let config = gpu_test_config(&directory, vec![gpu1_path.clone(), gpu2_path], old_spec);
        let (factory, log) = write_gpu_test_factory(&directory);
        let cache = Arc::new(ModelCache::new(directory.join("cache"), source));
        let mut runtime = ModelPipelineRuntime::load_for_test(
            config,
            DeploymentCompliance::default(),
            factory.clone(),
            cache,
        )
        .await
        .unwrap();
        let old_snapshot = runtime.current().await;
        runtime
            .set_test_spec(toml::from_str("asr = [{ model = \"gpu1\", weight = 1.0 }]").unwrap());
        let updated = format!("{}\n", std::fs::read_to_string(&gpu1_path).unwrap());
        std::fs::write(&gpu1_path, updated).unwrap();
        assert!(runtime.refresh_if_changed().await.unwrap());
        let log_before = std::fs::read_to_string(&log).unwrap();
        assert!(!log_before.contains("unload gpu2"), "{log_before}");
        runtime.shutdown_gpu().await;
        drop(old_snapshot);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let log_after = std::fs::read_to_string(&log).unwrap();
        assert!(
            !log_after.contains("unload gpu2"),
            "shutdown must cancel pending deferred unload: {log_after}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }
    struct DynamicProbe {
        tracked_calls: std::sync::atomic::AtomicUsize,
        output_calls: std::sync::atomic::AtomicUsize,
        batch_calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl Transcriber for DynamicProbe {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            Err(TranscribeError::new("single path should not be used"))
        }

        async fn transcribe_batch(
            &self,
            clips: &[AudioInput<'_>],
            _policy: &TranscribePolicy,
        ) -> Vec<Result<sap_domain::Transcript, TranscribeError>> {
            self.batch_calls.fetch_add(1, Ordering::SeqCst);
            clips
                .iter()
                .map(|_| {
                    Ok(sap_domain::Transcript {
                        language_evidence: None,
                        status: sap_domain::TranscriptStatus::Final,
                        language: Some("en".into()),
                        languages: Vec::new(),
                        utterances: Vec::new(),
                        model_provenance: Vec::new(),
                        skipped_speaker_ids: Vec::new(),
                        warnings: Vec::new(),
                        skipped_audio_ms: 0,
                        speech_disagreements: Vec::new(),
                        second_check_model_ms: None,
                        invented_text_removed: Default::default(),
                    })
                })
                .collect()
        }

        async fn transcribe_tracked(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
            stages: Option<&dyn sap_processing::StageStore>,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            assert!(stages.is_some());
            self.tracked_calls.fetch_add(1, Ordering::SeqCst);
            Ok(sap_domain::Transcript {
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                languages: Vec::new(),
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                invented_text_removed: Default::default(),
            })
        }

        async fn transcribe_output(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
            stages: Option<&dyn sap_processing::StageStore>,
        ) -> Result<sap_processing::TranscriptionOutput, TranscribeError> {
            assert!(stages.is_some());
            self.output_calls.fetch_add(1, Ordering::SeqCst);
            Ok(sap_processing::TranscriptionOutput {
                transcript: sap_domain::Transcript {
                    language_evidence: None,
                    status: sap_domain::TranscriptStatus::Final,
                    language: Some("en".into()),
                    languages: Vec::new(),
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    invented_text_removed: Default::default(),
                },
                speaker_embeddings: Vec::new(),
                embedding_model_id: Some("dynamic-embedding".into()),
            })
        }

        fn models(&self) -> Vec<sap_processing::ModelInfo> {
            vec![sap_processing::ModelInfo::new("dynamic-asr", "1")]
        }
    }

    struct DynamicStages;

    #[async_trait]
    impl sap_processing::StageStore for DynamicStages {
        async fn load_stage(
            &self,
            _stage: &str,
            _stage_index: i64,
            _models: &serde_json::Value,
        ) -> Result<Option<serde_json::Value>, TranscribeError> {
            Ok(None)
        }

        async fn save_stage(
            &self,
            _stage: &str,
            _stage_index: i64,
            _models: &serde_json::Value,
            _result: &serde_json::Value,
        ) -> Result<(), TranscribeError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn dynamic_transcriber_forwards_tracked_output_batch_and_metadata() {
        let directory =
            std::env::temp_dir().join(format!("sap-dynamic-wrapper-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let manifest = ModelManifest::parse(&manifest_toml(
            "1.0.0",
            "s3://models/asr.tar",
            &"a".repeat(64),
        ))
        .unwrap();
        let registry =
            ModelRegistry::from_manifests(vec![manifest], CompliancePolicy::default()).unwrap();
        let backends = BackendRegistry::with_sidecar();
        let spec: PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://127.0.0.1:9\" }]").unwrap();
        let validated = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let probe = Arc::new(DynamicProbe {
            tracked_calls: std::sync::atomic::AtomicUsize::new(0),
            output_calls: std::sync::atomic::AtomicUsize::new(0),
            batch_calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let inner: Arc<dyn Transcriber> = probe.clone();
        let built = BuiltPipeline {
            bindings: validated.clone(),
            asr: inner.clone(),
            transcriber: inner,
            shadow: Vec::new(),
        };
        let config = ModelPipelineConfig {
            manifests: Vec::new(),
            cache_dir: directory.join("cache"),
            compliance: CompliancePolicy::default(),
            spec,
            pipeline: validated.clone(),
            s3: S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            },
            window_ms: 30_000,
            confidence: Default::default(),
            speech_second_check: Default::default(),
            filter_invented_text: true,
            asr_batch: sap_processing::BatchConfig::default(),
            gpu_worker: GpuWorkerConfig::default(),
            worker_role: false,
        };
        let cache = Arc::new(ModelCache::new(
            &config.cache_dir,
            Arc::new(StaticSource {
                objects: BTreeMap::new(),
                opens: std::sync::atomic::AtomicUsize::new(0),
            }),
        ));
        let runtime = Arc::new(ModelPipelineRuntime {
            runtime: std::sync::RwLock::new(PipelineRuntimeSettings::from_config(&config)),
            config,
            cache,
            backends: Arc::new(backends),
            gpu_factory: crate::backends::gpu_factory(&crate::config::GpuWorkerConfig::default()),
            gpu_activity: Arc::new(StdMutex::new(GpuActivity::default())),
            gpu_lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            shutdown: tokio::sync::watch::channel(false).0,
            internal_token: None,
            current: RwLock::new(Some(Arc::new(built))),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            pipeline: RwLock::new(validated),
            stamp: RwLock::new(manifest_stamp(&[]).unwrap()),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
            supports_source: AtomicBool::new(false),
            loaded: RwLock::new(BTreeSet::new()),
            weights: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            managed: false,
        });
        let dynamic = DynamicTranscriber::new(runtime);
        let audio = AudioInput {
            bytes: b"audio",
            media_type: "audio/wav",
        };
        let stages = DynamicStages;
        dynamic
            .transcribe_tracked(audio, &TranscribePolicy::default(), Some(&stages))
            .await
            .unwrap();
        let output = dynamic
            .transcribe_output(audio, &TranscribePolicy::default(), Some(&stages))
            .await
            .unwrap();
        assert_eq!(
            output.embedding_model_id.as_deref(),
            Some("dynamic-embedding")
        );
        let batch = dynamic
            .transcribe_batch(&[audio], &TranscribePolicy::default())
            .await;
        assert!(batch[0].is_ok());
        assert_eq!(dynamic.models()[0].model, "dynamic-asr");
        assert_eq!(
            probe.tracked_calls.load(Ordering::SeqCst),
            1,
            "tracked stage path must be forwarded"
        );
        assert_eq!(probe.output_calls.load(Ordering::SeqCst), 1);
        assert_eq!(probe.batch_calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(directory);
    }
}
