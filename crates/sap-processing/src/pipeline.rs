//! Declarative pipeline configuration validated against a model registry.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::compliance::{ComplianceData, ComplianceRequirements};
use crate::registry::{ModelBinding, ModelError, ModelRegistry, StageKind};
use crate::stages::{BackendOptions, BackendRegistry, DiarizationPipeline};
use crate::weights::ModelCache;
use crate::{
    AlignedTranscriber, Aligner, AlignerRouter, AudioInput, BatchConfig, ChunkedTranscriber,
    ConfidenceConfig, Diarizer, LoudnessConfig, MultiModelTranscriber, ProcessingPipeline,
    TranscribeError, TranscribePolicy, Transcriber,
};

/// Raw pipeline configuration parsed from TOML.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PipelineSpec {
    /// ASR models and ROVER weights; the first model is also used for live previews.
    #[serde(default)]
    pub asr: Vec<AsrSlotSpec>,
    /// Optional diarization configuration.
    #[serde(default)]
    pub diarization: Option<DiarizationSpec>,
    /// Optional shadow evaluation ASR models recorded and filtered for compliance.
    #[serde(default, alias = "shadow_models")]
    pub shadow: Vec<AsrSlotSpec>,
    /// Optional forced word alignment stages ordered by language routing priority.
    #[serde(default)]
    pub alignment: Vec<SubstageSpec>,
}

/// One ASR model entry in pipeline configuration.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AsrSlotSpec {
    /// Manifest model id.
    pub model: String,
    /// ROVER voting weight.
    #[serde(default = "default_weight")]
    pub weight: f32,
    /// Sidecar service URL, required for sidecar backends.
    #[serde(default)]
    pub url: Option<String>,
    /// Share of sessions shadow models run on, in `0.0..=1.0`; defaults to all.
    #[serde(default)]
    pub share: Option<f64>,
}

const fn default_weight() -> f32 {
    1.0
}

/// One model sub-stage entry in pipeline configuration.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubstageSpec {
    /// Manifest model id.
    pub model: String,
    /// Sidecar service URL, required for sidecar backends.
    #[serde(default)]
    pub url: Option<String>,
}

/// Diarization configuration: either one combined model or all sub-stages.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct DiarizationSpec {
    /// Combined diarization model id.
    #[serde(default)]
    pub model: Option<String>,
    /// Combined diarization sidecar URL.
    #[serde(default)]
    pub url: Option<String>,
    /// Segmentation sub-stage model.
    #[serde(default)]
    pub segmentation: Option<SubstageSpec>,
    /// Speaker embedding sub-stage model.
    #[serde(default)]
    pub embedding: Option<SubstageSpec>,
    /// Clustering sub-stage model.
    #[serde(default)]
    pub clustering: Option<SubstageSpec>,
}

/// A validated ASR model binding.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedAsrSlot {
    /// Immutable model binding.
    pub model: ModelBinding,
    /// ROVER voting weight.
    pub weight: f32,
    /// Sidecar service URL, when configured.
    pub url: Option<String>,
    /// Share of sessions selected for shadow evaluation, in `0.0..=1.0`.
    pub share: f64,
}

/// A validated diarization or sub-stage model binding.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedSubstage {
    /// Immutable model binding.
    pub model: ModelBinding,
    /// Sidecar service URL, when configured.
    pub url: Option<String>,
}

/// A validated diarization stage configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedDiarization {
    /// Combined diarization model, when configured.
    pub model: Option<ValidatedSubstage>,
    /// Segmentation model, when configured.
    pub segmentation: Option<ValidatedSubstage>,
    /// Speaker embedding model, when configured.
    pub speaker_embedding: Option<ValidatedSubstage>,
    /// Clustering model, when configured.
    pub clustering: Option<ValidatedSubstage>,
}

/// A pipeline that passed registry, capability, backend, and weight validation.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedPipeline {
    /// Validated ASR slots.
    pub asr: Vec<ValidatedAsrSlot>,
    /// Validated diarization configuration.
    pub diarization: Option<ValidatedDiarization>,
    /// Validated shadow evaluation models.
    pub shadow: Vec<ValidatedAsrSlot>,
    /// Validated forced word alignment stages ordered by language routing priority.
    pub alignment: Vec<ValidatedSubstage>,
}

impl PipelineSpec {
    /// Parses a TOML pipeline table.
    pub fn parse_toml(source: &str) -> Result<Self, ModelError> {
        toml::from_str(source)
            .map_err(|error| ModelError::InvalidPipeline(format!("parse TOML: {error}")))
    }
}

impl ValidatedPipeline {
    /// Parses and validates a TOML pipeline against a registry and backends.
    pub fn from_toml(
        source: &str,
        registry: &ModelRegistry,
        backends: &BackendRegistry,
    ) -> Result<Self, ModelError> {
        let spec = PipelineSpec::parse_toml(source)?;
        Self::from_spec(&spec, registry, backends)
    }

    /// Validates a pipeline specification against a registry and backends.
    pub fn from_spec(
        spec: &PipelineSpec,
        registry: &ModelRegistry,
        backends: &BackendRegistry,
    ) -> Result<Self, ModelError> {
        if spec.asr.is_empty() {
            return Err(ModelError::InvalidPipeline(
                "configure at least one ASR model in pipeline.asr".into(),
            ));
        }
        let mut seen_asr = BTreeSet::new();
        let mut asr = Vec::with_capacity(spec.asr.len());
        for slot in &spec.asr {
            if !seen_asr.insert(slot.model.as_str()) {
                return Err(ModelError::InvalidPipeline(format!(
                    "ASR model '{}' is listed more than once",
                    slot.model
                )));
            }
            if !slot.weight.is_finite() || slot.weight <= 0.0 {
                return Err(ModelError::InvalidPipeline(format!(
                    "ASR model '{}' must have a finite weight greater than zero",
                    slot.model
                )));
            }
            if slot.share.is_some() {
                return Err(ModelError::InvalidPipeline(format!(
                    "ASR model '{}' is a primary slot and cannot set shadow share",
                    slot.model
                )));
            }
            let binding = resolve(registry, &slot.model, StageKind::Asr)?;
            backends.validate_stage(&binding, StageKind::Asr, slot.url.as_deref())?;
            asr.push(ValidatedAsrSlot {
                model: binding,
                weight: slot.weight,
                url: slot.url.clone(),
                share: 1.0,
            });
        }
        let diarization = spec
            .diarization
            .as_ref()
            .map(|spec| validate_diarization(spec, registry, backends))
            .transpose()?;
        let mut shadow = Vec::with_capacity(spec.shadow.len());
        for slot in &spec.shadow {
            if !slot.weight.is_finite() || slot.weight <= 0.0 {
                return Err(ModelError::InvalidPipeline(format!(
                    "shadow model '{}' must have a finite weight greater than zero",
                    slot.model
                )));
            }
            let share = slot.share.unwrap_or(1.0);
            if !share.is_finite() || !(0.0..=1.0).contains(&share) {
                return Err(ModelError::InvalidPipeline(format!(
                    "shadow model '{}' share must be between 0.0 and 1.0",
                    slot.model
                )));
            }
            let binding = resolve(registry, &slot.model, StageKind::Asr)?;
            backends.validate_stage(&binding, StageKind::Asr, slot.url.as_deref())?;
            shadow.push(ValidatedAsrSlot {
                model: binding,
                weight: slot.weight,
                url: slot.url.clone(),
                share,
            });
        }
        let mut alignment = Vec::with_capacity(spec.alignment.len());
        for slot in &spec.alignment {
            let binding = resolve(registry, &slot.model, StageKind::Alignment)?;
            backends.validate_stage(&binding, StageKind::Alignment, slot.url.as_deref())?;
            alignment.push(ValidatedSubstage {
                model: binding,
                url: slot.url.clone(),
            });
        }
        Ok(Self {
            asr,
            diarization,
            shadow,
            alignment,
        })
    }

    /// Returns a pipeline containing only backends permitted by `requirements`.
    ///
    /// A configured stage that loses every permitted backend is an error rather
    /// than a silently dropped stage. Multiple ASR slots may be filtered down to
    /// the permitted subset, but at least one must remain.
    pub fn permit(&self, requirements: &ComplianceRequirements) -> Result<Self, ModelError> {
        let mut denied_asr = Vec::new();
        let asr: Vec<ValidatedAsrSlot> = self
            .asr
            .iter()
            .filter_map(|slot| match requirements.permits(&slot.model.compliance) {
                Ok(()) => Some(slot.clone()),
                Err(reason) => {
                    denied_asr.push(format!("{}: {reason}", slot.model.id));
                    None
                }
            })
            .collect();
        if asr.is_empty() {
            return Err(ModelError::NoPermittedBackend {
                level: requirements.level,
                stage: "asr".into(),
                details: denied_asr.join("; "),
            });
        }
        let diarization = self
            .diarization
            .as_ref()
            .map(|diarization| permit_diarization(diarization, requirements))
            .transpose()?;
        let shadow = self
            .shadow
            .iter()
            .filter(|slot| requirements.permits(&slot.model.compliance).is_ok())
            .cloned()
            .collect();
        let alignment = self
            .alignment
            .iter()
            .filter(|alignment| requirements.permits(&alignment.model.compliance).is_ok())
            .cloned()
            .collect();
        Ok(Self {
            asr,
            diarization,
            shadow,
            alignment,
        })
    }

    /// Returns the data categories touched by each configured stage for audit and policy errors.
    #[must_use]
    pub fn compliance_data(&self) -> Vec<ComplianceData> {
        let mut data = vec![
            ComplianceData::Audio,
            ComplianceData::Hints,
            ComplianceData::Transcripts,
        ];
        if self.diarization.is_some() {
            data.push(ComplianceData::Embeddings);
        }
        if !self.shadow.is_empty() {
            data.push(ComplianceData::ShadowModels);
        }
        data
    }

    /// Returns all immutable model bindings referenced by this pipeline.
    #[must_use]
    pub fn model_bindings(&self) -> Vec<&ModelBinding> {
        let mut bindings: Vec<&ModelBinding> = self.asr.iter().map(|slot| &slot.model).collect();
        if let Some(diarization) = &self.diarization {
            if let Some(model) = &diarization.model {
                bindings.push(&model.model);
            }
            for substage in [
                &diarization.segmentation,
                &diarization.speaker_embedding,
                &diarization.clustering,
            ]
            .into_iter()
            .flatten()
            {
                bindings.push(&substage.model);
            }
        }
        bindings.extend(self.shadow.iter().map(|slot| &slot.model));
        bindings.extend(self.alignment.iter().map(|alignment| &alignment.model));
        bindings
    }

    /// Builds runtime stage implementations for this validated pipeline.
    pub async fn build(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
    ) -> Result<BuiltPipeline, ModelError> {
        self.build_with_weights(backends, internal_token, window_ms, &BTreeMap::new())
            .await
    }

    /// Builds runtime stages, supplying verified local weight paths for in-process backends.
    pub async fn build_with_weights(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
        weights: &BTreeMap<String, PathBuf>,
    ) -> Result<BuiltPipeline, ModelError> {
        self.build_with_weights_and_confidence(
            backends,
            internal_token,
            window_ms,
            weights,
            &ConfidenceConfig::default(),
        )
        .await
    }

    /// Builds runtime stages with explicit segment batching settings.
    pub async fn build_with_weights_and_batch(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
        weights: &BTreeMap<String, PathBuf>,
        batch: BatchConfig,
    ) -> Result<BuiltPipeline, ModelError> {
        self.build_with_weights_and_settings_and_filter_and_batch(
            backends,
            internal_token,
            window_ms,
            weights,
            &ConfidenceConfig::default(),
            &LoudnessConfig::default(),
            true,
            &batch,
        )
        .await
    }

    /// Builds runtime stages with per-model review calibration and weight paths.
    pub async fn build_with_weights_and_confidence(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
        weights: &BTreeMap<String, PathBuf>,
        confidence: &ConfidenceConfig,
    ) -> Result<BuiltPipeline, ModelError> {
        self.build_with_weights_and_settings(
            backends,
            internal_token,
            window_ms,
            weights,
            confidence,
            &LoudnessConfig::default(),
        )
        .await
    }

    /// Builds runtime stages with review calibration, second-check thresholds, and weight paths.
    pub async fn build_with_weights_and_settings(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
        weights: &BTreeMap<String, PathBuf>,
        confidence: &ConfidenceConfig,
        second_check: &LoudnessConfig,
    ) -> Result<BuiltPipeline, ModelError> {
        self.build_with_weights_and_settings_and_filter(
            backends,
            internal_token,
            window_ms,
            weights,
            confidence,
            second_check,
            true,
        )
        .await
    }

    /// Builds runtime stages with filter config, review calibration, second-check thresholds, and weights.
    #[allow(clippy::too_many_arguments)]
    pub async fn build_with_weights_and_settings_and_filter(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
        weights: &BTreeMap<String, PathBuf>,
        confidence: &ConfidenceConfig,
        second_check: &LoudnessConfig,
        filter_invented_text: bool,
    ) -> Result<BuiltPipeline, ModelError> {
        self.build_with_weights_and_settings_and_filter_and_batch(
            backends,
            internal_token,
            window_ms,
            weights,
            confidence,
            second_check,
            filter_invented_text,
            &BatchConfig::default(),
        )
        .await
    }

    /// Builds runtime stages with explicit segment batching alongside calibration and filter settings.
    #[allow(clippy::too_many_arguments)]
    pub async fn build_with_weights_and_settings_and_filter_and_batch(
        &self,
        backends: &BackendRegistry,
        internal_token: Option<&str>,
        window_ms: u64,
        weights: &BTreeMap<String, PathBuf>,
        confidence: &ConfidenceConfig,
        second_check: &LoudnessConfig,
        filter_invented_text: bool,
        batch: &BatchConfig,
    ) -> Result<BuiltPipeline, ModelError> {
        confidence.validate().map_err(ModelError::InvalidPipeline)?;
        second_check
            .validate()
            .map_err(ModelError::InvalidPipeline)?;
        let mut aligners: Vec<Arc<dyn Aligner>> = Vec::with_capacity(self.alignment.len());
        for slot in &self.alignment {
            let factory = bindings_factory(backends, &slot.model, StageKind::Alignment)?;
            let options = BackendOptions {
                internal_token: internal_token.map(str::to_owned),
                base_url: slot.url.clone(),
                weights_path: weights.get(&weight_key(&slot.model)).cloned(),
            };
            let stage = factory.build_aligner(slot.model.clone(), &options).await?;
            let stage: Box<dyn Aligner> = stage;
            aligners.push(Arc::from(stage));
        }
        let aligner_router: Option<Arc<AlignerRouter>> = if aligners.is_empty() {
            None
        } else {
            Some(Arc::new(AlignerRouter::new(aligners)))
        };
        let mut asr_models = Vec::with_capacity(self.asr.len());
        for slot in &self.asr {
            let factory = bindings_factory(backends, &slot.model, StageKind::Asr)?;
            let options = BackendOptions {
                internal_token: internal_token.map(str::to_owned),
                base_url: slot.url.clone(),
                weights_path: weights.get(&weight_key(&slot.model)).cloned(),
            };
            let stage = factory.build_asr(slot.model.clone(), &options).await?;
            let stage: Box<dyn Transcriber> = stage;
            let stage: Box<dyn Transcriber> =
                Box::new(crate::FilteredTranscriber::new(stage, filter_invented_text));
            let stage: Box<dyn Transcriber> = match &aligner_router {
                Some(router) => Box::new(AlignedTranscriber::with_router(stage, router.clone())),
                None => stage,
            };
            let transcriber: Arc<dyn Transcriber> = Arc::from(stage);
            asr_models.push((transcriber, slot.weight));
        }
        let preview = asr_models
            .first()
            .expect("validated pipeline has at least one ASR model")
            .0
            .clone();
        let voting_models: Vec<(Box<dyn Transcriber>, f32)> = asr_models
            .into_iter()
            .map(|(transcriber, weight)| {
                (
                    Box::new(SharedTranscriber(transcriber)) as Box<dyn Transcriber>,
                    weight,
                )
            })
            .collect();
        let base: Box<dyn Transcriber> = if voting_models.len() == 1 {
            voting_models
                .into_iter()
                .next()
                .expect("validated pipeline has at least one ASR model")
                .0
        } else {
            Box::new(
                MultiModelTranscriber::new(voting_models)
                    .with_confidence_config(confidence.clone()),
            )
        };
        let chunked: Box<dyn Transcriber> = Box::new(
            ChunkedTranscriber::with_batching(base, window_ms, batch.clone())
                .with_second_check(*second_check)
                .with_invented_text_filter(filter_invented_text),
        );
        let diarizer = if let Some(diarization) = &self.diarization {
            Some(build_diarizer(diarization, backends, internal_token, weights).await?)
        } else {
            None
        };
        let transcriber: Arc<dyn Transcriber> = match diarizer {
            Some(diarizer) => Arc::new(ProcessingPipeline::new(chunked, Some(diarizer))),
            None => Arc::from(chunked),
        };
        let mut shadow = Vec::with_capacity(self.shadow.len());
        for slot in &self.shadow {
            let factory = bindings_factory(backends, &slot.model, StageKind::Asr)?;
            let options = BackendOptions {
                internal_token: internal_token.map(str::to_owned),
                base_url: slot.url.clone(),
                weights_path: weights.get(&weight_key(&slot.model)).cloned(),
            };
            let stage = factory.build_asr(slot.model.clone(), &options).await?;
            let inner: Box<dyn Transcriber> =
                Box::new(crate::FilteredTranscriber::new(stage, filter_invented_text));
            let transcriber: Box<dyn Transcriber> = Box::new(
                ChunkedTranscriber::with_batching(inner, window_ms, batch.clone())
                    .with_second_check(*second_check)
                    .with_invented_text_filter(filter_invented_text),
            );
            shadow.push(BuiltShadowSlot {
                model: slot.model.clone(),
                share: slot.share,
                transcriber: Arc::from(transcriber),
            });
        }
        Ok(BuiltPipeline {
            bindings: self.clone(),
            asr: preview,
            transcriber,
            shadow,
        })
    }
}

struct SharedTranscriber(Arc<dyn Transcriber>);

#[async_trait]
impl Transcriber for SharedTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        self.0.transcribe(audio, policy).await
    }

    fn supports_source(&self) -> bool {
        self.0.supports_source()
    }

    fn supports_reader(&self) -> bool {
        self.0.supports_reader()
    }

    async fn transcribe_reader(
        &self,
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        media_type: &str,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        self.0
            .transcribe_reader(reader, media_type, policy, stages)
            .await
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        self.0.transcribe_source(url, policy).await
    }

    fn model_identity(&self) -> serde_json::Value {
        self.0.model_identity()
    }

    fn models(&self) -> Vec<crate::ModelInfo> {
        self.0.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.0.supported_languages()
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        self.0.transcribe_tracked(audio, policy, stages).await
    }
}

fn weight_key(binding: &ModelBinding) -> String {
    format!("{}@{}", binding.id, binding.version)
}

/// Runtime stages built from a validated pipeline.
pub struct BuiltPipeline {
    /// Immutable bindings used to build this pipeline snapshot.
    pub bindings: ValidatedPipeline,
    /// ASR-only transcriber used for live previews.
    pub asr: Arc<dyn Transcriber>,
    /// Full transcription pipeline, including chunking and optional diarization.
    pub transcriber: Arc<dyn Transcriber>,
    /// Shadow evaluation stages; never part of the primary output.
    pub shadow: Vec<BuiltShadowSlot>,
}

/// One built shadow evaluation model.
pub struct BuiltShadowSlot {
    /// Immutable model binding.
    pub model: ModelBinding,
    /// Share of sessions selected for this shadow model, in `0.0..=1.0`.
    pub share: f64,
    /// ASR transcriber used only for shadow evaluation.
    pub transcriber: Arc<dyn Transcriber>,
}

impl BuiltPipeline {
    /// Returns the shadow slots selected for a session.
    ///
    /// Selection is deterministic per session and model so retries and
    /// reconnects stay in the same arm without affecting primary output.
    #[must_use]
    pub fn shadow_for_session(&self, session_key: &str) -> Vec<&BuiltShadowSlot> {
        self.shadow
            .iter()
            .filter(|slot| selected_for_share(slot.share, session_key, &slot.model.id))
            .collect()
    }
}

/// Deterministically selects whether a session falls in a shadow model's share.
#[must_use]
pub fn selected_for_share(share: f64, session_key: &str, model_id: &str) -> bool {
    if share <= 0.0 {
        return false;
    }
    if share >= 1.0 {
        return true;
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("sap-shadow:{model_id}:{session_key}").as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let bucket = u64::from_be_bytes(bytes) as f64 / u64::MAX as f64;
    bucket < share
}

/// Fetches and verifies cached weights for every unique model in a pipeline.
pub async fn prepare_pipeline_weights(
    pipeline: &ValidatedPipeline,
    cache: &ModelCache,
) -> Result<BTreeMap<String, PathBuf>, ModelError> {
    let mut unique = BTreeMap::new();
    for binding in pipeline.model_bindings() {
        let key = weight_key(binding);
        unique.entry(key).or_insert_with(|| binding.clone());
    }
    let mut paths = BTreeMap::new();
    for (key, binding) in unique {
        paths.insert(key, cache.ensure_cached(&binding).await?);
    }
    Ok(paths)
}

fn permit_diarization(
    diarization: &ValidatedDiarization,
    requirements: &ComplianceRequirements,
) -> Result<ValidatedDiarization, ModelError> {
    let check = |stage: &str, substage: &ValidatedSubstage| match requirements
        .permits(&substage.model.compliance)
    {
        Ok(()) => Ok(()),
        Err(reason) => Err(ModelError::NoPermittedBackend {
            level: requirements.level,
            stage: stage.to_owned(),
            details: format!("{}: {reason}", substage.model.id),
        }),
    };
    if let Some(model) = &diarization.model {
        check("diarization", model)?;
        return Ok(diarization.clone());
    }
    let segmentation = diarization.segmentation.as_ref().ok_or_else(|| {
        ModelError::InvalidPipeline("diarization segmentation is required".into())
    })?;
    let speaker_embedding = diarization.speaker_embedding.as_ref().ok_or_else(|| {
        ModelError::InvalidPipeline("diarization speaker embedding is required".into())
    })?;
    let clustering = diarization
        .clustering
        .as_ref()
        .ok_or_else(|| ModelError::InvalidPipeline("diarization clustering is required".into()))?;
    check("diarization segmentation", segmentation)?;
    check("diarization speaker_embedding", speaker_embedding)?;
    check("diarization clustering", clustering)?;
    Ok(diarization.clone())
}

fn resolve(
    registry: &ModelRegistry,
    id: &str,
    stage: StageKind,
) -> Result<ModelBinding, ModelError> {
    let manifest = registry.get(id).ok_or_else(|| {
        let available = registry
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        ModelError::InvalidPipeline(format!(
            "unknown model '{id}'; registered models: [{}]",
            if available.is_empty() {
                "none".to_owned()
            } else {
                available
            }
        ))
    })?;
    registry.ensure_commercial_use(manifest)?;
    if !manifest.capabilities.stages.contains(&stage) {
        let declared = manifest
            .capabilities
            .stages
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ModelError::InvalidPipeline(format!(
            "model '{id}' version '{}' cannot fill the '{stage}' stage; its manifest declares stages [{}]",
            manifest.version, declared
        )));
    }
    Ok(manifest.binding())
}

fn validate_diarization(
    spec: &DiarizationSpec,
    registry: &ModelRegistry,
    backends: &BackendRegistry,
) -> Result<ValidatedDiarization, ModelError> {
    let has_substages =
        spec.segmentation.is_some() || spec.embedding.is_some() || spec.clustering.is_some();
    if spec.model.is_some() && has_substages {
        return Err(ModelError::InvalidPipeline(
            "pipeline.diarization cannot set both a combined model and sub-stage models".into(),
        ));
    }
    if let Some(id) = &spec.model {
        let binding = resolve(registry, id, StageKind::Diarization)?;
        backends.validate_stage(&binding, StageKind::Diarization, spec.url.as_deref())?;
        return Ok(ValidatedDiarization {
            model: Some(ValidatedSubstage {
                model: binding,
                url: spec.url.clone(),
            }),
            segmentation: None,
            speaker_embedding: None,
            clustering: None,
        });
    }
    if !has_substages
        || spec.segmentation.is_none()
        || spec.embedding.is_none()
        || spec.clustering.is_none()
    {
        return Err(ModelError::InvalidPipeline(
            "pipeline.diarization requires either a combined model or all of segmentation, embedding, and clustering models".into(),
        ));
    }
    let segmentation = validate_substage(
        spec.segmentation.as_ref(),
        "segmentation",
        StageKind::Segmentation,
        registry,
        backends,
    )?;
    let speaker_embedding = validate_substage(
        spec.embedding.as_ref(),
        "embedding",
        StageKind::SpeakerEmbedding,
        registry,
        backends,
    )?;
    let clustering = validate_substage(
        spec.clustering.as_ref(),
        "clustering",
        StageKind::Clustering,
        registry,
        backends,
    )?;
    Ok(ValidatedDiarization {
        model: None,
        segmentation: Some(segmentation),
        speaker_embedding: Some(speaker_embedding),
        clustering: Some(clustering),
    })
}

fn validate_substage(
    spec: Option<&SubstageSpec>,
    field: &str,
    stage: StageKind,
    registry: &ModelRegistry,
    backends: &BackendRegistry,
) -> Result<ValidatedSubstage, ModelError> {
    let spec = spec.ok_or_else(|| {
        ModelError::InvalidPipeline(format!(
            "pipeline.diarization.{field} is required when diarization uses sub-stage models"
        ))
    })?;
    let binding = resolve(registry, &spec.model, stage)?;
    backends.validate_stage(&binding, stage, spec.url.as_deref())?;
    Ok(ValidatedSubstage {
        model: binding,
        url: spec.url.clone(),
    })
}

fn bindings_factory<'a>(
    backends: &'a BackendRegistry,
    binding: &ModelBinding,
    stage: StageKind,
) -> Result<&'a Arc<dyn crate::stages::BackendFactory>, ModelError> {
    backends
        .factory(binding.backend)
        .ok_or_else(|| ModelError::BackendUnavailable {
            backend: binding.backend,
            stage,
            id: binding.id.clone(),
            message: format!(
                "the {} backend is not available in this server build",
                binding.backend
            ),
        })
}

async fn build_diarizer(
    diarization: &ValidatedDiarization,
    backends: &BackendRegistry,
    internal_token: Option<&str>,
    weights: &BTreeMap<String, PathBuf>,
) -> Result<Box<dyn Diarizer>, ModelError> {
    if let Some(whole) = &diarization.model {
        let factory = bindings_factory(backends, &whole.model, StageKind::Diarization)?;
        let options = BackendOptions {
            internal_token: internal_token.map(str::to_owned),
            base_url: whole.url.clone(),
            weights_path: weights.get(&weight_key(&whole.model)).cloned(),
        };
        let stage = factory
            .build_diarization(whole.model.clone(), &options)
            .await?;
        let diarizer: Box<dyn Diarizer> = stage;
        return Ok(diarizer);
    }
    let segmentation_spec = diarization.segmentation.as_ref().ok_or_else(|| {
        ModelError::InvalidPipeline("diarization segmentation is required".into())
    })?;
    let segmentation_factory =
        bindings_factory(backends, &segmentation_spec.model, StageKind::Segmentation)?;
    let segmentation = segmentation_factory
        .build_segmentation(
            segmentation_spec.model.clone(),
            &BackendOptions {
                internal_token: internal_token.map(str::to_owned),
                base_url: segmentation_spec.url.clone(),
                weights_path: weights.get(&weight_key(&segmentation_spec.model)).cloned(),
            },
        )
        .await?;
    let embedding_spec = diarization.speaker_embedding.as_ref().ok_or_else(|| {
        ModelError::InvalidPipeline("diarization speaker embedding is required".into())
    })?;
    let embedding_factory =
        bindings_factory(backends, &embedding_spec.model, StageKind::SpeakerEmbedding)?;
    let embedding = embedding_factory
        .build_speaker_embedding(
            embedding_spec.model.clone(),
            &BackendOptions {
                internal_token: internal_token.map(str::to_owned),
                base_url: embedding_spec.url.clone(),
                weights_path: weights.get(&weight_key(&embedding_spec.model)).cloned(),
            },
        )
        .await?;
    let clustering_spec = diarization
        .clustering
        .as_ref()
        .ok_or_else(|| ModelError::InvalidPipeline("diarization clustering is required".into()))?;
    let clustering_factory =
        bindings_factory(backends, &clustering_spec.model, StageKind::Clustering)?;
    let clustering = clustering_factory
        .build_clustering(
            clustering_spec.model.clone(),
            &BackendOptions {
                internal_token: internal_token.map(str::to_owned),
                base_url: clustering_spec.url.clone(),
                weights_path: weights.get(&weight_key(&clustering_spec.model)).cloned(),
            },
        )
        .await?;
    Ok(Box::new(DiarizationPipeline::new(
        segmentation,
        embedding,
        clustering,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compliance::ComplianceLevel;
    use crate::registry::{BackendKind, CompliancePolicy, ModelError, ModelManifest};
    use crate::stages::{
        AsrStage, BackendFactory, BackendOptions, BackendRegistry, ClusteringStage,
        DiarizationStage, SegmentationStage, SpeakerEmbeddingStage, SpeechSegment, StageIdentity,
    };
    use crate::{AudioInput, DiarizationTurn, Diarizer, TranscribePolicy, Transcriber};
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn manifest_toml(id: &str, backend: &str, protocol: Option<&str>, stages: &[&str]) -> String {
        let protocol = protocol
            .map(|protocol| format!("protocol = \"{protocol}\"\n"))
            .unwrap_or_default();
        let stages = stages
            .iter()
            .map(|stage| format!("\"{stage}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            r#"
schema = 1
id = "{id}"
version = "1.0.0"
backend = "{backend}"
{protocol}
[capabilities]
stages = [{stages}]
word_confidence = true

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/{id}/model.bin"
sha256 = "{checksum}"

"#,
            checksum = "a".repeat(64)
        )
    }

    fn registry(manifests: &[(&str, &str, Option<&str>, &[&str])]) -> ModelRegistry {
        let manifests = manifests
            .iter()
            .map(|(id, backend, protocol, stages)| {
                ModelManifest::parse(&manifest_toml(id, backend, *protocol, stages)).unwrap()
            })
            .collect();
        ModelRegistry::from_manifests(manifests, CompliancePolicy::default()).unwrap()
    }

    #[test]
    fn rejects_invalid_pipelines_when_loading_configuration() {
        let registry = registry(&[
            ("asr", "sidecar", Some("onnx_asr"), &["asr"]),
            (
                "diar",
                "sidecar",
                Some("onnx_diarization"),
                &["diarization"],
            ),
            ("native-asr", "native", None, &["asr"]),
            ("seg", "native", None, &["segmentation"]),
            ("aligner", "sidecar", Some("onnx_asr"), &["alignment"]),
        ]);
        let backends = BackendRegistry::with_sidecar();

        let cases = [
            ("asr = []", "at least one ASR"),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\", share = 0.5 }]",
                "cannot set shadow share",
            ),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\" }]\nshadow = [{ model = \"asr\", url = \"http://sidecar\", share = 1.5 }]",
                "share must be between",
            ),
            ("asr = [{ model = \"missing\" }]", "unknown model 'missing'"),
            (
                "asr = [{ model = \"diar\" }]",
                "cannot fill the 'asr' stage",
            ),
            (
                "asr = [{ model = \"asr\", weight = 0.0, url = \"http://sidecar\" }]",
                "weight greater than zero",
            ),
            (
                "asr = [{ model = \"asr\", weight = 1.0, url = \"http://sidecar\" }, { model = \"asr\", url = \"http://sidecar\" }]",
                "listed more than once",
            ),
            ("asr = [{ model = \"asr\" }]", "require a service url"),
            (
                "asr = [{ model = \"asr\", url = \"ftp://sidecar\" }]",
                "must use http or https",
            ),
            (
                "asr = [{ model = \"native-asr\" }]",
                "backend is not available",
            ),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\" }]\n[diarization]\nmodel = \"diar\"",
                "require a service url",
            ),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\" }]\n[diarization]\nsegmentation = { model = \"seg\" }",
                "requires either a combined model",
            ),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\" }]\n[diarization]\nmodel = \"diar\"\nurl = \"http://diar\"\nsegmentation = { model = \"seg\" }",
                "cannot set both",
            ),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\" }]\n[[alignment]]\nmodel = \"aligner\"",
                "require a service url",
            ),
            (
                "asr = [{ model = \"asr\", url = \"http://sidecar\" }]\n[[alignment]]\nmodel = \"aligner\"\nurl = \"http://aligner\"",
                "supports only",
            ),
        ];
        for (source, expected) in cases {
            let error =
                ValidatedPipeline::from_toml(source, &registry, &backends).expect_err(source);
            assert!(
                error.to_string().contains(expected),
                "{source}: expected {expected:?}, got {error}"
            );
        }
    }

    fn manifest_with_compliance(
        id: &str,
        level: &str,
        zero_retention: bool,
        foreign_residency: bool,
    ) -> String {
        manifest_toml(id, "sidecar", Some("onnx_asr"), &["asr"]).replace(
            "[weights]",
            &format!(
                "[compliance]\nlevel = \"{level}\"\nzero_retention = {zero_retention}\nforeign_residency = {foreign_residency}\n\n[weights]"
            ),
        )
    }

    #[test]
    fn compliance_filtering_drops_unpermitted_optional_alignment() {
        let manifests = vec![
            ModelManifest::parse(&manifest_with_compliance("clean", "private", true, false))
                .unwrap(),
            ModelManifest::parse(
                &manifest_with_compliance("open-aligner", "open", false, true)
                    .replace("stages = [\"asr\"]", "stages = [\"alignment\"]")
                    .replace("backend = \"sidecar\"", "backend = \"native\""),
            )
            .unwrap(),
        ];
        let registry =
            ModelRegistry::from_manifests(manifests, CompliancePolicy::default()).unwrap();
        let mut backends = BackendRegistry::with_sidecar();
        backends.register(Arc::new(AlignmentFactory {
            bindings: Arc::new(std::sync::Mutex::new(Vec::new())),
        }));
        let pipeline = ValidatedPipeline::from_toml(
            "asr = [{ model = \"clean\", url = \"http://clean\" }]\n[[alignment]]\nmodel = \"open-aligner\"",
            &registry,
            &backends,
        )
        .unwrap();
        assert_eq!(pipeline.alignment.len(), 1);
        assert!(
            pipeline
                .model_bindings()
                .iter()
                .any(|binding| binding.id == "open-aligner")
        );
        let private = pipeline
            .permit(&ComplianceRequirements::for_level(ComplianceLevel::Private))
            .unwrap();
        assert!(private.alignment.is_empty());
        assert_eq!(private.asr.len(), 1);
        let open = pipeline
            .permit(&ComplianceRequirements::for_level(ComplianceLevel::Open))
            .unwrap();
        assert_eq!(open.alignment.len(), 1);
    }

    #[test]
    fn compliance_filters_backends_and_rejects_missing_stages() {
        let manifests = vec![
            ModelManifest::parse(&manifest_with_compliance("clean", "private", true, false))
                .unwrap(),
            ModelManifest::parse(&manifest_with_compliance(
                "third-party",
                "open",
                false,
                true,
            ))
            .unwrap(),
        ];
        let registry =
            ModelRegistry::from_manifests(manifests, CompliancePolicy::default()).unwrap();
        let backends = BackendRegistry::with_sidecar();
        let pipeline = ValidatedPipeline::from_toml(
            "asr = [\n  { model = \"clean\", url = \"http://clean\" },\n  { model = \"third-party\", url = \"http://third\" }\n]",
            &registry,
            &backends,
        )
        .unwrap();

        let private = pipeline
            .permit(&ComplianceRequirements::for_level(ComplianceLevel::Private))
            .unwrap();
        assert_eq!(private.asr.len(), 1);
        assert_eq!(private.asr[0].model.id, "clean");
        let open = pipeline
            .permit(&ComplianceRequirements::for_level(ComplianceLevel::Open))
            .unwrap();
        assert_eq!(open.asr.len(), 2);

        let only_third_party = ValidatedPipeline::from_toml(
            "asr = [{ model = \"third-party\", url = \"http://third\" }]",
            &registry,
            &backends,
        )
        .unwrap();
        let error = only_third_party
            .permit(&ComplianceRequirements::for_level(ComplianceLevel::Private))
            .unwrap_err();
        assert!(matches!(error, ModelError::NoPermittedBackend { .. }));
        assert!(error.to_string().contains("no permitted backend"));

        let qualifier_registry = ModelRegistry::from_manifests(
            vec![
                ModelManifest::parse(&manifest_with_compliance(
                    "retaining",
                    "private",
                    false,
                    false,
                ))
                .unwrap(),
            ],
            CompliancePolicy::default(),
        )
        .unwrap();
        let retaining = ValidatedPipeline::from_toml(
            "asr = [{ model = \"retaining\", url = \"http://retaining\" }]",
            &qualifier_registry,
            &backends,
        )
        .unwrap();
        let denied = retaining
            .permit(&ComplianceRequirements::for_level(ComplianceLevel::Private))
            .unwrap_err();
        assert!(denied.to_string().contains("zero retention"));
    }

    struct FakeAsr(ModelBinding);
    struct FakeDiarizer(ModelBinding);
    struct FakeSeg(ModelBinding);
    struct FakeEmbed(ModelBinding);
    struct FakeCluster(ModelBinding);

    impl StageIdentity for FakeAsr {
        fn model_binding(&self) -> &ModelBinding {
            &self.0
        }
    }

    #[async_trait]
    impl Transcriber for FakeAsr {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            Ok(sap_domain::Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    impl StageIdentity for FakeDiarizer {
        fn model_binding(&self) -> &ModelBinding {
            &self.0
        }
    }

    #[async_trait]
    impl Diarizer for FakeDiarizer {
        async fn diarize(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
            Ok(Vec::new())
        }
    }

    impl StageIdentity for FakeSeg {
        fn model_binding(&self) -> &ModelBinding {
            &self.0
        }
    }

    #[async_trait]
    impl SegmentationStage for FakeSeg {
        async fn segment(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<SpeechSegment>, TranscribeError> {
            Ok(vec![SpeechSegment {
                start_ms: 0,
                end_ms: 100,
            }])
        }
    }

    impl StageIdentity for FakeEmbed {
        fn model_binding(&self) -> &ModelBinding {
            &self.0
        }
    }

    #[async_trait]
    impl SpeakerEmbeddingStage for FakeEmbed {
        async fn embed_segments(
            &self,
            _audio: AudioInput<'_>,
            segments: &[SpeechSegment],
        ) -> Result<Vec<Vec<f32>>, TranscribeError> {
            Ok(vec![vec![0.0]; segments.len()])
        }
    }

    impl StageIdentity for FakeCluster {
        fn model_binding(&self) -> &ModelBinding {
            &self.0
        }
    }

    #[async_trait]
    impl ClusteringStage for FakeCluster {
        async fn cluster(
            &self,
            embeddings: &[Vec<f32>],
            _policy: &TranscribePolicy,
        ) -> Result<Vec<String>, TranscribeError> {
            Ok(vec!["speaker-0".into(); embeddings.len()])
        }
    }

    struct FakeFactory {
        kind: BackendKind,
        builds: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl BackendFactory for FakeFactory {
        fn kind(&self) -> BackendKind {
            self.kind
        }

        fn validate_stage(
            &self,
            _binding: &ModelBinding,
            _stage: StageKind,
            _url: Option<&str>,
        ) -> Result<(), ModelError> {
            Ok(())
        }

        async fn build_asr(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn AsrStage>, ModelError> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeAsr(binding)))
        }

        async fn build_diarization(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn DiarizationStage>, ModelError> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeDiarizer(binding)))
        }

        async fn build_segmentation(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn SegmentationStage>, ModelError> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeSeg(binding)))
        }

        async fn build_speaker_embedding(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn SpeakerEmbeddingStage>, ModelError> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeEmbed(binding)))
        }

        async fn build_clustering(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn ClusteringStage>, ModelError> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeCluster(binding)))
        }
    }

    #[tokio::test]
    async fn all_backend_kinds_build_behind_the_same_stage_traits() {
        let registry = registry(&[
            ("native-asr", "native", None, &["asr"]),
            ("onnx-asr", "onnx", None, &["asr"]),
            ("vendor-asr", "vendor", None, &["asr"]),
            ("sidecar-asr", "sidecar", Some("onnx_asr"), &["asr"]),
            ("native-diar", "native", None, &["diarization"]),
            ("onnx-seg", "onnx", None, &["segmentation"]),
            ("vendor-embed", "vendor", None, &["speaker_embedding"]),
            ("native-cluster", "native", None, &["clustering"]),
        ]);
        let builds = Arc::new(AtomicUsize::new(0));
        let mut backends = BackendRegistry::with_sidecar();
        for kind in [BackendKind::Native, BackendKind::Onnx, BackendKind::Vendor] {
            backends.register(Arc::new(FakeFactory {
                kind,
                builds: builds.clone(),
            }));
        }
        let source = r#"
asr = [
  { model = "native-asr", weight = 1.0 },
  { model = "onnx-asr", weight = 0.8 },
  { model = "vendor-asr", weight = 0.5 },
  { model = "sidecar-asr", weight = 0.4, url = "http://127.0.0.1:1" },
]

[diarization]
segmentation = { model = "onnx-seg" }
embedding = { model = "vendor-embed" }
clustering = { model = "native-cluster" }
"#;
        let validated = ValidatedPipeline::from_toml(source, &registry, &backends).unwrap();
        let built = validated.build(&backends, None, 30_000).await.unwrap();
        assert_eq!(built.bindings.asr.len(), 4);
        assert_eq!(builds.load(Ordering::SeqCst), 6);
        let diarizer = built.bindings.diarization.as_ref().unwrap();
        assert!(diarizer.model.is_none());
        assert_eq!(
            diarizer.segmentation.as_ref().unwrap().model.backend,
            BackendKind::Onnx
        );
        // The composite sub-stage diarizer is still a Diarizer behind the same pipeline.
        let built_diarization = validated.diarization.as_ref().unwrap();
        let boxed = build_diarizer(built_diarization, &backends, None, &BTreeMap::new())
            .await
            .unwrap();
        let turns = boxed
            .diarize(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].speaker, "speaker-0");
        assert_eq!(builds.load(Ordering::SeqCst), 9);
    }

    struct CapturingFactory {
        seen: Arc<std::sync::Mutex<Option<PathBuf>>>,
    }

    #[async_trait]
    impl BackendFactory for CapturingFactory {
        fn kind(&self) -> BackendKind {
            BackendKind::Native
        }

        fn validate_stage(
            &self,
            _binding: &ModelBinding,
            _stage: StageKind,
            _url: Option<&str>,
        ) -> Result<(), ModelError> {
            Ok(())
        }

        async fn build_asr(
            &self,
            binding: ModelBinding,
            options: &BackendOptions,
        ) -> Result<Box<dyn AsrStage>, ModelError> {
            *self.seen.lock().unwrap() = options.weights_path.clone();
            Ok(Box::new(FakeAsr(binding)))
        }
    }

    struct PreviewAsr {
        binding: ModelBinding,
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl StageIdentity for PreviewAsr {
        fn model_binding(&self) -> &ModelBinding {
            &self.binding
        }
    }

    #[async_trait]
    impl Transcriber for PreviewAsr {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            self.calls.lock().unwrap().push(self.binding.id.clone());
            Ok(sap_domain::Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    struct PreviewFactory {
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl BackendFactory for PreviewFactory {
        fn kind(&self) -> BackendKind {
            BackendKind::Native
        }

        fn validate_stage(
            &self,
            _binding: &ModelBinding,
            _stage: StageKind,
            _url: Option<&str>,
        ) -> Result<(), ModelError> {
            Ok(())
        }

        async fn build_asr(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn AsrStage>, ModelError> {
            Ok(Box::new(PreviewAsr {
                binding,
                calls: self.calls.clone(),
            }))
        }
    }

    #[tokio::test]
    async fn build_with_weights_passes_cached_path_to_native_backend() {
        let registry = registry(&[("native-asr", "native", None, &["asr"])]);
        let seen = Arc::new(std::sync::Mutex::new(None));
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(CapturingFactory { seen: seen.clone() }));
        let validated = ValidatedPipeline::from_toml(
            "asr = [{ model = \"native-asr\" }]",
            &registry,
            &backends,
        )
        .unwrap();
        let path = PathBuf::from("/tmp/cached-model.tar");
        let weights = BTreeMap::from([("native-asr@1.0.0".to_owned(), path.clone())]);
        validated
            .build_with_weights(&backends, None, 30_000, &weights)
            .await
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), Some(path));
    }

    struct ConfidenceAsr {
        emit: bool,
    }

    #[async_trait]
    impl Transcriber for ConfidenceAsr {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            if !self.emit {
                return Ok(sap_domain::Transcript {
                    language_evidence: None,
                    invented_text_removed: Default::default(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    status: sap_domain::TranscriptStatus::Final,
                    language: Some("en".into()),
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    languages: Vec::new(),
                });
            }
            Ok(sap_domain::Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "hello".into(),
                    speaker: None,
                    words: vec![sap_domain::Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 1_000,
                        text: "hello".into(),
                        confidence: Some(0.65),
                        estimated: false,
                    }],
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    language: Some("en".into()),
                    language_confidence: Some(1.0),
                    language_source: Some(sap_domain::LanguageSource::Detected),
                    echo: None,
                }],
                model_provenance: vec![sap_domain::ModelProvenance {
                    model: "whisper-large-v3".into(),
                    version: "placeholder".into(),
                    purpose: sap_domain::ModelPurpose::Asr,
                    status: sap_domain::ModelStatus::Succeeded,
                    error: None,
                    manifest_id: None,
                }],
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: vec!["en".into()],
            })
        }
    }

    struct ConfidenceFactory;

    #[async_trait]
    impl BackendFactory for ConfidenceFactory {
        fn kind(&self) -> BackendKind {
            BackendKind::Native
        }

        fn validate_stage(
            &self,
            _binding: &ModelBinding,
            _stage: StageKind,
            _url: Option<&str>,
        ) -> Result<(), ModelError> {
            Ok(())
        }

        async fn build_asr(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn AsrStage>, ModelError> {
            let emit = binding.id == "first";
            Ok(Box::new(crate::BoundAsr::new(
                binding,
                Box::new(ConfidenceAsr { emit }),
            )))
        }
    }

    #[tokio::test]
    async fn pipeline_applies_configured_per_model_confidence_thresholds() {
        let registry = registry(&[
            ("first", "native", None, &["asr"]),
            ("second", "native", None, &["asr"]),
        ]);
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(ConfidenceFactory));
        let source = r#"
asr = [
  { model = "first", weight = 1.0 },
  { model = "second", weight = 1.0 },
]
"#;
        let validated = ValidatedPipeline::from_toml(source, &registry, &backends).unwrap();
        let samples: Vec<i16> = sap_audio::io::generate_speech_like(16_000, 1.0)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect();
        let wav = crate::pcm16k_to_wav(&samples).unwrap();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };

        let mut default_config = ConfidenceConfig::default();
        default_config.default.max_repetition_ratio = 1.0;
        let built = validated
            .build_with_weights_and_confidence(
                &backends,
                None,
                30_000,
                &BTreeMap::new(),
                &default_config,
            )
            .await
            .unwrap();
        let transcript = built
            .transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert!(transcript.utterances[0].flagged_for_review);
        assert!((transcript.utterances[0].confidence_score.unwrap() - 0.65).abs() < 1e-6);
        assert!(
            transcript
                .model_provenance
                .iter()
                .any(|entry| entry.model == "first" && entry.version == "1.0.0")
        );
        assert!(built.transcriber.models().iter().any(|model| {
            model.model == "first" && model.version == "1.0.0" && model.word_confidence
        }));

        let mut custom = default_config.clone();
        custom.models.insert(
            "first".into(),
            crate::ConfidenceCalibrationOverride {
                threshold: Some(0.5),
                ..Default::default()
            },
        );
        let built = validated
            .build_with_weights_and_confidence(&backends, None, 30_000, &BTreeMap::new(), &custom)
            .await
            .unwrap();
        let transcript = built
            .transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert!(!transcript.utterances[0].flagged_for_review);
        assert!(transcript.utterances[0].flag_reasons.is_empty());
    }

    #[tokio::test]
    async fn live_preview_uses_only_the_first_asr_model() {
        let registry = registry(&[
            ("first", "native", None, &["asr"]),
            ("second", "native", None, &["asr"]),
        ]);
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(PreviewFactory {
            calls: calls.clone(),
        }));
        let source = r#"
asr = [
  { model = "first", weight = 1.0 },
  { model = "second", weight = 1.0 },
]
"#;
        let validated = ValidatedPipeline::from_toml(source, &registry, &backends).unwrap();
        let built = validated.build(&backends, None, 30_000).await.unwrap();
        built
            .asr
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(*calls.lock().unwrap(), vec!["first".to_owned()]);

        calls.lock().unwrap().clear();
        let samples: Vec<i16> = sap_audio::io::generate_speech_like(16_000, 1.0)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect();
        let wav = crate::pcm16k_to_wav(&samples).unwrap();
        let _ = built
            .transcriber
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await;
        let mut called = calls.lock().unwrap().clone();
        called.sort();
        assert_eq!(called, vec!["first".to_owned(), "second".to_owned()]);
    }

    struct AlignmentAsr;

    #[async_trait]
    impl Transcriber for AlignmentAsr {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            Ok(sap_domain::Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "hello".into(),
                    speaker: None,
                    words: vec![sap_domain::Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 1_000,
                        text: "hello".into(),
                        confidence: Some(0.9),
                        estimated: true,
                    }],
                    agreement_score: None,
                    confidence_score: None,
                    flagged_for_review: false,
                    flag_reasons: Vec::new(),
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: Some("en".into()),
                    language_confidence: Some(1.0),
                    language_source: Some(sap_domain::LanguageSource::Detected),
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: vec!["en".into()],
            })
        }
    }

    struct FakeAligner(ModelBinding);

    impl StageIdentity for FakeAligner {
        fn model_binding(&self) -> &ModelBinding {
            &self.0
        }
    }

    #[async_trait]
    impl crate::Aligner for FakeAligner {
        async fn align(
            &self,
            _audio: AudioInput<'_>,
            _language: &str,
            text: &str,
        ) -> Result<Vec<crate::AlignedTiming>, TranscribeError> {
            Ok(vec![crate::AlignedTiming {
                text: text.to_owned(),
                start_ms: 120,
                end_ms: 460,
            }])
        }

        fn model(&self) -> crate::ModelInfo {
            crate::ModelInfo::new(self.0.id.clone(), self.0.version.clone())
        }

        fn supported_languages(&self) -> &'static [&'static str] {
            if self.0.id.ends_with("-es") {
                &["es"]
            } else {
                &["en"]
            }
        }
    }

    struct AlignmentFactory {
        bindings: Arc<std::sync::Mutex<Vec<ModelBinding>>>,
    }

    #[async_trait]
    impl BackendFactory for AlignmentFactory {
        fn kind(&self) -> BackendKind {
            BackendKind::Native
        }

        fn validate_stage(
            &self,
            _binding: &ModelBinding,
            _stage: StageKind,
            _url: Option<&str>,
        ) -> Result<(), ModelError> {
            Ok(())
        }

        async fn build_asr(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn AsrStage>, ModelError> {
            self.bindings.lock().unwrap().push(binding.clone());
            Ok(Box::new(crate::BoundAsr::new(
                binding,
                Box::new(AlignmentAsr),
            )))
        }

        async fn build_aligner(
            &self,
            binding: ModelBinding,
            _options: &BackendOptions,
        ) -> Result<Box<dyn crate::AlignerStage>, ModelError> {
            self.bindings.lock().unwrap().push(binding.clone());
            Ok(Box::new(FakeAligner(binding)))
        }
    }

    #[tokio::test]
    async fn alignment_stage_builds_and_times_estimated_asr_words() {
        let registry = registry(&[
            ("native-asr", "native", None, &["asr"]),
            ("native-aligner-en", "native", None, &["alignment"]),
            ("native-aligner-es", "native", None, &["alignment"]),
        ]);
        let bindings = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(AlignmentFactory {
            bindings: bindings.clone(),
        }));
        let source = r#"
asr = [{ model = "native-asr" }]

[[alignment]]
model = "native-aligner-en"

[[alignment]]
model = "native-aligner-es"
"#;
        let validated = ValidatedPipeline::from_toml(source, &registry, &backends).unwrap();
        assert_eq!(validated.alignment.len(), 2);
        assert!(
            validated
                .model_bindings()
                .iter()
                .any(|binding| binding.id == "native-aligner-en")
        );
        assert!(
            validated
                .model_bindings()
                .iter()
                .any(|binding| binding.id == "native-aligner-es")
        );
        let built = validated.build(&backends, None, 30_000).await.unwrap();
        let aligner_builds = bindings
            .lock()
            .unwrap()
            .iter()
            .filter(|binding| binding.id.starts_with("native-aligner"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(aligner_builds.len(), 2);
        let samples: Vec<i16> = sap_audio::io::generate_speech_like(16_000, 1.0)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect();
        let wav = crate::pcm16k_to_wav(&samples).unwrap();
        let transcript = built
            .transcriber
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        let word = &transcript.utterances[0].words[0];
        assert_eq!((word.start_ms, word.end_ms), (120, 460));
        assert!(!word.estimated);
        assert!(
            transcript
                .model_provenance
                .iter()
                .any(|entry| entry.purpose == sap_domain::ModelPurpose::Alignment
                    && entry.model == "native-aligner-en")
        );
    }

    #[test]
    fn changing_a_manifest_only_changes_later_pipeline_snapshots() {
        let directory =
            std::env::temp_dir().join(format!("sap-pipeline-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("asr.toml");
        std::fs::write(
            &path,
            manifest_toml("asr", "sidecar", Some("onnx_asr"), &["asr"]),
        )
        .unwrap();
        let paths = vec![path.clone()];
        let first_registry =
            ModelRegistry::load_paths(&paths, CompliancePolicy::default()).unwrap();
        let backends = BackendRegistry::with_sidecar();
        let source = "asr = [{ model = \"asr\", url = \"http://127.0.0.1:9000\" }]";
        let first = ValidatedPipeline::from_toml(source, &first_registry, &backends).unwrap();

        let updated = manifest_toml("asr", "sidecar", Some("onnx_asr"), &["asr"])
            .replace("version = \"1.0.0\"", "version = \"1.1.0\"")
            .replace(&"a".repeat(64), &"b".repeat(64));
        std::fs::write(&path, updated).unwrap();
        let second_registry = first_registry.refresh(&paths).unwrap();
        let second = ValidatedPipeline::from_toml(source, &second_registry, &backends).unwrap();

        assert_eq!(first.asr[0].model.version, "1.0.0");
        assert_eq!(first.asr[0].model.checksum, "a".repeat(64));
        assert_eq!(second.asr[0].model.version, "1.1.0");
        assert_eq!(second.asr[0].model.checksum, "b".repeat(64));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn shadow_models_build_and_select_sessions_by_configured_share() {
        let registry = registry(&[
            ("asr", "sidecar", Some("onnx_asr"), &["asr"]),
            ("shadow", "native", None, &["asr"]),
        ]);
        let mut backends = BackendRegistry::with_sidecar();
        backends.register(Arc::new(FakeFactory {
            kind: BackendKind::Native,
            builds: Arc::new(AtomicUsize::new(0)),
        }));
        let source = r#"
asr = [{ model = "asr", url = "http://127.0.0.1:9" }]
shadow = [
  { model = "shadow", share = 0.5 },
  { model = "shadow", share = 0.0 },
]
"#;
        let validated = ValidatedPipeline::from_toml(source, &registry, &backends).unwrap();
        let built = validated.build(&backends, None, 30_000).await.unwrap();
        assert_eq!(built.shadow.len(), 2);
        let mut selected = 0_usize;
        let mut skipped = 0_usize;
        for index in 0..100 {
            let chosen = built.shadow_for_session(&format!("session-{index}"));
            assert!(chosen.iter().all(|slot| slot.share > 0.0));
            if chosen
                .iter()
                .any(|slot| (slot.share - 0.5).abs() < f64::EPSILON)
            {
                selected += 1;
            } else {
                skipped += 1;
            }
            let repeat = built.shadow_for_session(&format!("session-{index}"));
            assert_eq!(
                chosen.len(),
                repeat.len(),
                "selection must be deterministic per session"
            );
        }
        assert!(
            selected > 0 && skipped > 0,
            "0.5 share should select some and not others"
        );
        assert!(!selected_for_share(0.0, "any", "shadow"));
        assert!(selected_for_share(1.0, "any", "shadow"));
    }
}
