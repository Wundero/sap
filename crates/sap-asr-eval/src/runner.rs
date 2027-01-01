//! Runs corpus recordings through the production pipeline or one model alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};
use sap_processing::{
    AudioInput, ChunkedTranscriber, ConfidenceConfig, DiarizationTurn, Diarizer, HttpDiarizer,
    MultiModelTranscriber, PARAKEET_LANGUAGES, PrimaryHttpTranscriber, QWEN3_LANGUAGES,
    ReviewFlagTranscriber, SecondaryHttpTranscriber, TertiaryHttpTranscriber, TranscribeError,
    TranscribePolicy, Transcriber, WHISPER_LANGUAGES, WeightedHypothesis, audio_duration_ms,
    rover_vote_hypotheses,
};
use serde::{Deserialize, Serialize};

use crate::capture::{
    Capture, CapturedTranscript, DiarizationResult, RecordedTurn, RecordingTranscriber,
    SystemResult,
};
use crate::keyterms::{KeytermCondition, KeytermEvaluationPolicy, keyterm_entries};
use crate::manifest::{
    AllowedUse, AllowedUseError, Corpus, ExcludedItems, RecordedUses, allows_use, filter_items,
};
use crate::normalize::same_language;

/// Wire protocol used by a model service.
///
/// The names describe the service protocol, not one vendor model, so a new
/// model that speaks an existing protocol needs only configuration. Unknown
/// protocols deserialize as [`ModelKind::Custom`] and can be served by a
/// custom [`ModelProvider`] without pretending to be an existing kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelKind {
    /// OpenAI-compatible chat completions with base64 audio.
    Primary,
    /// `POST /asr` service without storage source support.
    Secondary,
    /// `POST /asr` and `POST /asr/source` service.
    Tertiary,
    /// `POST /diarize` diarization service.
    Diarization,
    /// An extension protocol supplied by a custom [`ModelProvider`].
    Custom(String),
}

impl ModelKind {
    /// Lower-case protocol name recorded in run files.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Primary => "qwen_chat",
            Self::Secondary => "onnx_asr",
            Self::Tertiary => "onnx_asr_source",
            Self::Diarization => "onnx_diarization",
            Self::Custom(name) => name,
        }
    }
}

impl std::fmt::Display for ModelKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for ModelKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ModelKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "primary" | "qwen_chat" | "openai_chat" => Self::Primary,
            "secondary" | "onnx_asr" => Self::Secondary,
            "tertiary" | "onnx_asr_source" => Self::Tertiary,
            "diarization" | "onnx_diarization" => Self::Diarization,
            other => Self::Custom(other.to_owned()),
        })
    }
}

/// Evaluation stage being run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelStage {
    /// Automatic speech recognition.
    #[default]
    Asr,
    /// Speaker diarization.
    Diarization,
}

/// Whether a run evaluates one model or the production consensus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationMode {
    /// Production multi-model ROVER consensus.
    #[default]
    Consensus,
    /// One model alone, without a consensus system.
    Single,
}

/// Whether models receive the expected language or must detect it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageMode {
    /// Pass the reference language of single-language items to the model.
    #[default]
    Given,
    /// Do not pass a language if the model can detect it.
    Auto,
}

/// One model in the evaluated pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    /// Label used in reports.
    pub name: String,
    /// Model service protocol.
    pub kind: ModelKind,
    /// Model identifier or version chosen by the operator.
    pub version: String,
    /// Base URL of the model service.
    pub url: String,
    /// Weight passed to the production consensus.
    pub weight: f32,
    /// Languages this model supports. Omit when unknown or unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
    /// Reserved hook for choosing the model through a model manifest (see #34).
    ///
    /// The built-in HTTP provider rejects this field with a clear message until a
    /// manifest-backed [`ModelProvider`] is registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
}

/// Runner configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunnerConfig {
    /// Window size used by the production chunking layer.
    #[serde(default = "default_window_ms")]
    pub window_ms: u64,
    /// Arbitrary decode or runtime settings recorded with the run.
    #[serde(default)]
    pub settings: serde_json::Value,
    /// ASR or diarization evaluation.
    #[serde(default)]
    pub stage: ModelStage,
    /// Consensus or single-model mode.
    #[serde(default)]
    pub mode: EvaluationMode,
    /// Given or auto-detected language policy.
    #[serde(default)]
    pub language_mode: LanguageMode,
    /// Key-term evaluation policy and long-list size.
    #[serde(default, skip_serializing_if = "KeytermEvaluationPolicy::is_default")]
    pub keyterms: KeytermEvaluationPolicy,
    /// Models and their voting weights.
    pub models: Vec<ModelConfig>,
}

fn default_window_ms() -> u64 {
    30_000
}

impl RunnerConfig {
    /// Loads and validates a runner configuration.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, RunConfigError> {
        let bytes = std::fs::read(path)?;
        let config: Self = serde_json::from_slice(&bytes)?;
        config.validate()?;
        Ok(config)
    }

    /// Checks names, endpoints, weights, and window size.
    pub fn validate(&self) -> Result<(), RunConfigError> {
        if self.window_ms < 1_000 {
            return Err(RunConfigError::Invalid(
                "window_ms must be at least 1000".into(),
            ));
        }
        if self.models.is_empty() {
            return Err(RunConfigError::Invalid(
                "at least one model is required".into(),
            ));
        }
        if self.mode == EvaluationMode::Single && self.models.len() != 1 {
            return Err(RunConfigError::Invalid(format!(
                "single mode requires exactly one model, got {}",
                self.models.len()
            )));
        }
        let mut names = BTreeSet::new();
        for model in &self.models {
            if model.name.trim().is_empty() || model.name == "consensus" {
                return Err(RunConfigError::Invalid(format!(
                    "invalid model name {:?}",
                    model.name
                )));
            }
            if !names.insert(&model.name) {
                return Err(RunConfigError::Invalid(format!(
                    "duplicate model name {:?}",
                    model.name
                )));
            }
            if model.version.trim().is_empty() {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a version",
                    model.name
                )));
            }
            if model.url.trim().is_empty() {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a URL",
                    model.name
                )));
            }
            if model.kind.as_str().trim().is_empty() {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a protocol or kind",
                    model.name
                )));
            }
            if let Some(manifest) = &model.manifest
                && manifest.trim().is_empty()
            {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} manifest path must not be empty",
                    model.name
                )));
            }
            if !model.weight.is_finite() || model.weight <= 0.0 {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a positive finite weight",
                    model.name
                )));
            }
            if let Some(languages) = &model.languages {
                if languages.is_empty() {
                    return Err(RunConfigError::Invalid(format!(
                        "model {:?} languages must not be empty; omit the field to allow all",
                        model.name
                    )));
                }
                let mut seen = BTreeSet::new();
                for language in languages {
                    if language.trim().is_empty() {
                        return Err(RunConfigError::Invalid(format!(
                            "model {:?} has an empty supported language",
                            model.name
                        )));
                    }
                    if !seen.insert(language.to_ascii_lowercase()) {
                        return Err(RunConfigError::Invalid(format!(
                            "model {:?} repeats supported language {language:?}",
                            model.name
                        )));
                    }
                }
            }
        }
        self.keyterms.validate().map_err(RunConfigError::Invalid)?;
        Ok(())
    }
}

/// Recorded settings for one model in a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Label used in reports.
    pub name: String,
    /// Model service protocol.
    pub kind: ModelKind,
    /// Model identifier or version.
    pub version: String,
    /// Service base URL.
    pub url: String,
    /// Consensus weight.
    pub weight: f32,
    /// Languages this model supports, when declared in the runner configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
    /// Model manifest hook, when declared in the runner configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
}

impl From<&ModelConfig> for ModelSpec {
    fn from(model: &ModelConfig) -> Self {
        Self {
            name: model.name.clone(),
            kind: model.kind.clone(),
            version: model.version.clone(),
            url: model.url.clone(),
            weight: model.weight,
            languages: model.languages.clone(),
            manifest: model.manifest.clone(),
        }
    }
}

/// Complete saved run, including item-level hypotheses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Corpus version evaluated.
    pub corpus_version: String,
    /// SHA-256 of the exact corpus manifest bytes evaluated, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corpus_commit: Option<String>,
    /// Corpus item identifiers selected by the run's filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_ids: Vec<String>,
    /// Production chunk size.
    pub window_ms: u64,
    /// Recorded decode or runtime settings.
    pub settings: serde_json::Value,
    /// Evaluation stage.
    #[serde(default)]
    pub stage: ModelStage,
    /// Consensus or single-model mode.
    #[serde(default)]
    pub mode: EvaluationMode,
    /// Given or auto-detected language policy.
    #[serde(default)]
    pub language_mode: LanguageMode,
    /// Key-term policy used for key-term conditions.
    #[serde(default)]
    pub keyterm_policy: KeytermEvaluationPolicy,
    /// Hardware description recorded by the operator, for baseline provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<String>,
    /// Peak GPU memory observed while the run executed, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_gpu_memory_mb: Option<u64>,
    /// Models used for this run.
    pub models: Vec<ModelSpec>,
    /// Effective allowed uses recorded for each item when the run was created.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allowed_uses: BTreeMap<String, RecordedUses>,
    /// Items left out by allowed-use checks when this run was created or rescored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_by_allowed_uses: Vec<ExcludedItems>,
    /// Item results by system name (`consensus` plus model labels in consensus mode).
    pub systems: BTreeMap<String, BTreeMap<String, SystemResult>>,
    /// Item ids whose end-to-end checks failed and must be rerun on resume.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub e2e_failed_items: BTreeSet<String>,
    /// Failed end-to-end conditions by item id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub e2e_failed_conditions: BTreeMap<String, BTreeSet<KeytermCondition>>,
    /// Diarization results by model label and item id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub diarization: BTreeMap<String, BTreeMap<String, DiarizationResult>>,
    /// Key-term own/long condition results by system, item, and condition.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyterm_results:
        BTreeMap<String, BTreeMap<String, BTreeMap<KeytermCondition, SystemResult>>>,
}

impl RunRecord {
    /// Returns whether an item recorded in this run permits a purpose.
    ///
    /// Items with no recorded uses are refused for every purpose, including
    /// tuning and training in older run files.
    #[must_use]
    pub fn item_allows(&self, item_id: &str, purpose: AllowedUse) -> bool {
        allows_use(
            self.allowed_uses
                .get(item_id)
                .map(|recorded| recorded.allowed_uses.as_slice()),
            purpose,
        )
    }

    /// Returns the saved result for a key-term condition.
    ///
    /// The no-term condition reuses the normal `systems` results.
    #[must_use]
    pub fn keyterm_result(
        &self,
        system: &str,
        item_id: &str,
        condition: KeytermCondition,
    ) -> Option<&SystemResult> {
        match condition {
            KeytermCondition::None => self
                .systems
                .get(system)
                .and_then(|items| items.get(item_id)),
            KeytermCondition::Own | KeytermCondition::Long => self
                .keyterm_results
                .get(system)
                .and_then(|items| items.get(item_id))
                .and_then(|conditions| conditions.get(&condition)),
        }
    }

    /// Returns a copy with only items permitted for a purpose.
    pub fn filter_allowed(
        &self,
        purpose: AllowedUse,
        strict: bool,
    ) -> Result<(Self, Option<ExcludedItems>), AllowedUseError> {
        let mut item_ids = BTreeSet::new();
        for items in self.systems.values() {
            item_ids.extend(items.keys().cloned());
        }
        for items in self.diarization.values() {
            item_ids.extend(items.keys().cloned());
        }
        let (kept, excluded) = filter_items(item_ids.into_iter(), purpose, strict, |item_id| {
            let recorded = self.allowed_uses.get(item_id);
            (
                self.item_allows(item_id, purpose),
                recorded.and_then(|recorded| recorded.source_id.clone()),
            )
        })?;
        let kept: BTreeSet<&str> = kept.iter().map(String::as_str).collect();
        let mut filtered = self.clone();
        for items in filtered.systems.values_mut() {
            items.retain(|item_id, _| kept.contains(item_id.as_str()));
        }
        for items in filtered.diarization.values_mut() {
            items.retain(|item_id, _| kept.contains(item_id.as_str()));
        }
        for items in filtered.keyterm_results.values_mut() {
            items.retain(|item_id, _| kept.contains(item_id.as_str()));
        }
        filtered
            .allowed_uses
            .retain(|item_id, _| kept.contains(item_id.as_str()));
        Ok((filtered, excluded))
    }

    /// Returns a corpus copy containing only items this run recorded as
    /// permitted for a purpose.
    pub fn filter_corpus_for_use(
        &self,
        corpus: &Corpus,
        purpose: AllowedUse,
        strict: bool,
    ) -> Result<(Corpus, Option<ExcludedItems>), AllowedUseError> {
        let (items, excluded) =
            filter_items(corpus.items.iter().cloned(), purpose, strict, |item| {
                let recorded = self.allowed_uses.get(&item.id);
                let source = recorded
                    .and_then(|recorded| recorded.source_id.clone())
                    .or_else(|| item.source_id.clone());
                (self.item_allows(&item.id, purpose), source)
            })?;
        Ok((
            Corpus {
                items,
                ..corpus.clone()
            },
            excluded,
        ))
    }
}

/// Factory for model service clients.
///
/// A registry-backed provider can later resolve model manifests (#34) and
/// map protocol strings to native, ONNX, sidecar, or vendor clients without
/// changing the runner or reports.
pub trait ModelProvider: Send + Sync {
    /// Builds an ASR transcriber for one model configuration.
    fn transcriber(&self, model: &ModelConfig) -> Result<Box<dyn Transcriber>, RunError>;
    /// Builds a diarizer for one model configuration.
    fn diarizer(&self, model: &ModelConfig) -> Result<Box<dyn Diarizer>, RunError>;
}

/// Built-in HTTP provider for the sidecar wire protocols.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpModelProvider;

impl ModelProvider for HttpModelProvider {
    fn transcriber(&self, model: &ModelConfig) -> Result<Box<dyn Transcriber>, RunError> {
        reject_manifest(model)?;
        match &model.kind {
            ModelKind::Primary => Ok(Box::new(
                PrimaryHttpTranscriber::new(model.url.clone())
                    .with_model(model.name.clone(), model.version.clone()),
            )),
            ModelKind::Secondary => Ok(Box::new(
                SecondaryHttpTranscriber::new(model.url.clone())
                    .with_model(model.name.clone(), model.version.clone()),
            )),
            ModelKind::Tertiary => Ok(Box::new(
                TertiaryHttpTranscriber::new(model.url.clone())
                    .with_model(model.name.clone(), model.version.clone()),
            )),
            ModelKind::Diarization => Err(RunError::WrongStage {
                model: model.name.clone(),
                kind: model.kind.as_str().to_owned(),
                stage: "asr",
            }),
            ModelKind::Custom(kind) => Err(RunError::UnsupportedModelKind {
                model: model.name.clone(),
                kind: kind.clone(),
            }),
        }
    }

    fn diarizer(&self, model: &ModelConfig) -> Result<Box<dyn Diarizer>, RunError> {
        reject_manifest(model)?;
        match &model.kind {
            ModelKind::Diarization => Ok(Box::new(
                HttpDiarizer::new(model.url.clone())
                    .with_model(model.name.clone(), model.version.clone()),
            )),
            other => Err(RunError::WrongStage {
                model: model.name.clone(),
                kind: other.as_str().to_owned(),
                stage: "diarization",
            }),
        }
    }
}

fn reject_manifest(model: &ModelConfig) -> Result<(), RunError> {
    if let Some(manifest) = &model.manifest {
        return Err(RunError::ManifestUnsupported {
            model: model.name.clone(),
            manifest: manifest.clone(),
        });
    }
    Ok(())
}

/// Callback invoked with the current partial run after each completed item.
pub type ProgressCallback<'a> = dyn FnMut(&RunRecord) -> Result<(), String> + 'a;

/// Hooks around a run: memory sampling and incremental progress persistence.
#[derive(Default)]
pub struct RunHooks<'a> {
    /// Returns current GPU memory use in MiB, when a GPU probe is available.
    pub memory_probe: Option<Arc<dyn Fn() -> Option<u64> + Send + Sync>>,
    /// Called after each item is recorded so interrupted runs can resume.
    pub on_progress: Option<&'a mut ProgressCallback<'a>>,
    /// SHA-256 of the exact corpus manifest bytes evaluated, recorded from the start.
    pub corpus_commit: Option<String>,
}

/// Options shared by ASR and diarization runs.
pub struct RunOptions<'a> {
    /// Consensus or single-model mode.
    pub mode: EvaluationMode,
    /// Given or auto-detected language policy.
    pub language_mode: LanguageMode,
    /// Previously saved partial run to resume.
    pub existing: Option<RunRecord>,
    /// Progress and measurement hooks.
    pub hooks: RunHooks<'a>,
    /// Key-term evaluation policy.
    pub keyterms: KeytermEvaluationPolicy,
}

impl Default for RunOptions<'_> {
    fn default() -> Self {
        Self {
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            existing: None,
            hooks: RunHooks::default(),
            keyterms: KeytermEvaluationPolicy::default(),
        }
    }
}

/// Returns a probe reading the maximum nvidia-smi GPU memory use in MiB.
#[must_use]
pub fn default_gpu_memory_probe() -> Arc<dyn Fn() -> Option<u64> + Send + Sync> {
    Arc::new(|| {
        let output = std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().parse::<u64>().ok())
            .max()
    })
}

struct MemoryMonitor {
    peak: Arc<AtomicU64>,
    seen: Arc<AtomicBool>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl MemoryMonitor {
    fn start(probe: Option<Arc<dyn Fn() -> Option<u64> + Send + Sync>>) -> Self {
        let peak = Arc::new(AtomicU64::new(0));
        let seen = Arc::new(AtomicBool::new(false));
        let Some(probe) = probe else {
            return Self {
                peak,
                seen,
                stop: None,
                handle: None,
            };
        };
        sample_memory(&probe, &peak, &seen);
        let (stop, mut receiver) = tokio::sync::oneshot::channel();
        let task_peak = Arc::clone(&peak);
        let task_seen = Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(200));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = &mut receiver => break,
                    _ = interval.tick() => {
                        let probe = Arc::clone(&probe);
                        let peak = Arc::clone(&task_peak);
                        let seen = Arc::clone(&task_seen);
                        let _ = tokio::task::spawn_blocking(move || {
                            sample_memory(&probe, &peak, &seen);
                        })
                        .await;
                    }
                }
            }
        });
        Self {
            peak,
            seen,
            stop: Some(stop),
            handle: Some(handle),
        }
    }

    fn current(&self) -> Option<u64> {
        self.seen
            .load(Ordering::Relaxed)
            .then(|| self.peak.load(Ordering::Relaxed))
    }

    async fn finish(mut self) -> Option<u64> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
        self.current()
    }
}

fn update_peak(record: &mut RunRecord, peak: Option<u64>) {
    if let Some(peak) = peak {
        record.peak_gpu_memory_mb = Some(
            record
                .peak_gpu_memory_mb
                .map_or(peak, |existing| existing.max(peak)),
        );
    }
}

fn sample_memory(
    probe: &Arc<dyn Fn() -> Option<u64> + Send + Sync>,
    peak: &AtomicU64,
    seen: &AtomicBool,
) {
    if let Some(value) = probe() {
        seen.store(true, Ordering::Relaxed);
        peak.fetch_max(value, Ordering::Relaxed);
    }
}

/// Runs an openly configured model set against every corpus item.
#[tracing::instrument(skip_all, level = "debug", fields(items = corpus.items.len(), models = config.models.len()))]
pub async fn run_corpus(
    corpus: &Corpus,
    data_dir: impl AsRef<Path>,
    config: &RunnerConfig,
) -> Result<RunRecord, RunError> {
    run_corpus_resumable(
        corpus,
        data_dir,
        config,
        &HttpModelProvider,
        None,
        RunHooks::default(),
    )
    .await
}

/// Runs a configured evaluation, optionally resuming a saved partial record.
#[tracing::instrument(skip_all, level = "debug", fields(items = corpus.items.len(), models = config.models.len()))]
pub async fn run_corpus_resumable(
    corpus: &Corpus,
    data_dir: impl AsRef<Path>,
    config: &RunnerConfig,
    provider: &dyn ModelProvider,
    existing: Option<RunRecord>,
    hooks: RunHooks<'_>,
) -> Result<RunRecord, RunError> {
    config.validate()?;
    let data_dir = data_dir.as_ref();
    let specs: Vec<ModelSpec> = config.models.iter().map(ModelSpec::from).collect();
    let options = RunOptions {
        mode: config.mode,
        language_mode: config.language_mode,
        existing,
        hooks,
        keyterms: config.keyterms.clone(),
    };
    match config.stage {
        ModelStage::Asr => {
            let mut models = Vec::with_capacity(config.models.len());
            for (model, spec) in config.models.iter().zip(specs) {
                models.push((spec, provider.transcriber(model)?));
            }
            run_with_transcribers_options(
                corpus,
                data_dir,
                config.window_ms,
                config.settings.clone(),
                models,
                options,
            )
            .await
        }
        ModelStage::Diarization => {
            let mut models = Vec::with_capacity(config.models.len());
            for (model, spec) in config.models.iter().zip(specs) {
                models.push((spec, provider.diarizer(model)?));
            }
            run_diarization_with_diarizers(
                corpus,
                data_dir,
                config.window_ms,
                config.settings.clone(),
                models,
                options,
            )
            .await
        }
    }
}

/// Runs supplied ASR transcribers, allowing tests to avoid network model services.
#[tracing::instrument(skip_all, level = "debug", fields(models = models.len(), window_ms))]
pub async fn run_with_transcribers(
    corpus: &Corpus,
    data_dir: &Path,
    window_ms: u64,
    settings: serde_json::Value,
    models: Vec<(ModelSpec, Box<dyn Transcriber>)>,
) -> Result<RunRecord, RunError> {
    run_with_transcribers_options(
        corpus,
        data_dir,
        window_ms,
        settings,
        models,
        RunOptions::default(),
    )
    .await
}

/// Runs supplied ASR transcribers with explicit mode, resume, and metric hooks.
#[tracing::instrument(skip_all, level = "debug", fields(models = models.len(), window_ms))]
pub async fn run_with_transcribers_options(
    corpus: &Corpus,
    data_dir: &Path,
    window_ms: u64,
    settings: serde_json::Value,
    models: Vec<(ModelSpec, Box<dyn Transcriber>)>,
    options: RunOptions<'_>,
) -> Result<RunRecord, RunError> {
    if window_ms < 1_000 {
        return Err(RunError::InvalidWindow(window_ms));
    }
    if models.is_empty() {
        return Err(RunError::NoModels);
    }
    if options.mode == EvaluationMode::Single && models.len() != 1 {
        return Err(RunError::InvalidSingleModels(models.len()));
    }
    let specs: Vec<ModelSpec> = models.iter().map(|(spec, _)| spec.clone()).collect();
    let (corpus, use_exclusions) = corpus.filter_allowed(AllowedUse::Evaluation, false)?;
    let corpus = corpus.resolve_references(data_dir)?;
    let item_ids: Vec<String> = corpus.items.iter().map(|item| item.id.clone()).collect();
    if let Some(existing) = &options.existing {
        validate_resume(
            existing,
            &corpus.version,
            &item_ids,
            ModelStage::Asr,
            options.mode,
            options.language_mode,
            window_ms,
            &settings,
            &specs,
            &options.keyterms,
        )?;
        validate_resume_commit(existing, options.hooks.corpus_commit.as_deref())?;
    }
    let monitor = MemoryMonitor::start(options.hooks.memory_probe.clone());
    let RunOptions {
        mode,
        language_mode,
        existing,
        hooks,
        keyterms,
    } = options;
    let mut on_progress = hooks.on_progress;
    let corpus_commit = hooks.corpus_commit;

    let mut captured = Vec::new();
    let mut shared_models = Vec::new();
    for (spec, inner) in models {
        let capture = Capture::default();
        captured.push((spec.name.clone(), capture));
        let inner: Arc<dyn Transcriber> = Arc::from(inner);
        shared_models.push((spec, inner));
    }
    let consensus_capture = Capture::default();

    let mut system_names: Vec<String> = specs.iter().map(|spec| spec.name.clone()).collect();
    if mode == EvaluationMode::Consensus {
        system_names.push("consensus".into());
    }
    let recorded_uses = corpus.recorded_uses();
    let mut record = match existing {
        Some(mut existing) => {
            let item_ids: BTreeSet<&str> =
                corpus.items.iter().map(|item| item.id.as_str()).collect();
            for items in existing.systems.values_mut() {
                items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
            }
            for items in existing.diarization.values_mut() {
                items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
            }
            for items in existing.keyterm_results.values_mut() {
                items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
            }
            existing
                .allowed_uses
                .retain(|item_id, _| item_ids.contains(item_id.as_str()));
            existing.allowed_uses.extend(recorded_uses);
            existing.excluded_by_allowed_uses.clear();
            if let Some(excluded) = use_exclusions {
                existing.excluded_by_allowed_uses.push(excluded);
            }
            existing.corpus_commit = corpus_commit;
            existing.keyterm_policy = keyterms.clone();
            existing
        }
        None => RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit,
            item_ids: item_ids.clone(),
            window_ms,
            settings,
            stage: ModelStage::Asr,
            mode,
            language_mode,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: specs.clone(),
            allowed_uses: recorded_uses,
            excluded_by_allowed_uses: use_exclusions.into_iter().collect(),
            systems: system_names
                .iter()
                .map(|name| (name.clone(), BTreeMap::new()))
                .collect(),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: keyterms.clone(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        },
    };
    for name in &system_names {
        record.systems.entry(name.clone()).or_default();
    }

    for item in &corpus.items {
        let conditions: Vec<KeytermCondition> = if item.keyterms.is_some() {
            vec![
                KeytermCondition::None,
                KeytermCondition::Own,
                KeytermCondition::Long,
            ]
        } else {
            vec![KeytermCondition::None]
        };
        let finished = system_names.iter().all(|name| {
            conditions
                .iter()
                .all(|condition| record.keyterm_result(name, &item.id, *condition).is_some())
        });
        if finished {
            continue;
        }
        let path = data_dir.join(&item.audio.path);
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|source| RunError::ReadAudio {
                id: item.id.clone(),
                path: path.clone(),
                source,
            })?;
        let media_type = media_type(&item.audio.path);
        let audio_ms = audio_duration_ms(&bytes, media_type).await.ok();
        let item_languages = item_languages(item);
        let language = match language_mode {
            LanguageMode::Given => unique_language(item),
            LanguageMode::Auto => None,
        };
        for condition in conditions {
            if record
                .keyterm_result(
                    system_names.first().map_or("consensus", String::as_str),
                    &item.id,
                    condition,
                )
                .is_some()
                && system_names
                    .iter()
                    .all(|name| record.keyterm_result(name, &item.id, condition).is_some())
            {
                continue;
            }
            for (_, capture) in &captured {
                capture.clear();
            }
            consensus_capture.clear();
            let policy = TranscribePolicy {
                language: language.clone(),
                keyterms: keyterm_entries(item, condition, &corpus, &keyterms),
                ..TranscribePolicy::default()
            };
            let started = Instant::now();
            let mut weighted = Vec::new();
            for ((spec, inner), (_, capture)) in shared_models.iter().zip(&captured) {
                let guarded: Box<dyn Transcriber> = Box::new(LanguageGuard {
                    inner: Box::new(SharedTranscriber(Arc::clone(inner))),
                    languages: spec.languages.clone(),
                    item_languages: item_languages.clone(),
                });
                let reviewed = Box::new(ReviewFlagTranscriber::new(
                    guarded,
                    ConfidenceConfig::default(),
                ));
                weighted.push((
                    Box::new(RecordingTranscriber::new(reviewed, capture.clone()))
                        as Box<dyn Transcriber>,
                    spec.weight,
                ));
            }
            let base: Box<dyn Transcriber> = if weighted.len() == 1 {
                weighted.remove(0).0
            } else {
                Box::new(MultiModelTranscriber::new(weighted))
            };
            let transcriber = RecordingTranscriber::new(
                Box::new(ChunkedTranscriber::new(base, window_ms)),
                consensus_capture.clone(),
            );
            let _ = transcriber
                .transcribe(
                    AudioInput {
                        bytes: &bytes,
                        media_type,
                    },
                    &policy,
                )
                .await;
            let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let consensus_result = consensus_capture.result();

            for (name, capture) in &captured {
                let mut result = capture.result();
                result.audio_ms = audio_ms;
                if mode == EvaluationMode::Single {
                    result.latency_ms = Some(wall_ms);
                    if result.error.is_none() && result.transcript.is_none() {
                        result.error = consensus_result.error.clone();
                    }
                }
                store_keyterm_result(&mut record, name, &item.id, condition, result);
            }
            if mode == EvaluationMode::Consensus {
                let mut result = consensus_result;
                result.latency_ms = Some(wall_ms);
                result.audio_ms = audio_ms;
                store_keyterm_result(&mut record, "consensus", &item.id, condition, result);
            }
            update_peak(&mut record, monitor.current());
            if let Some(callback) = on_progress.as_mut() {
                callback(&record).map_err(RunError::Progress)?;
            }
        }
    }

    update_peak(&mut record, monitor.finish().await);
    Ok(record)
}

/// Runs supplied diarizers alone, saving speaker turns under `diarization`.
#[tracing::instrument(skip_all, level = "debug", fields(models = models.len()))]
pub async fn run_diarization_with_diarizers(
    corpus: &Corpus,
    data_dir: &Path,
    window_ms: u64,
    settings: serde_json::Value,
    models: Vec<(ModelSpec, Box<dyn Diarizer>)>,
    options: RunOptions<'_>,
) -> Result<RunRecord, RunError> {
    if window_ms < 1_000 {
        return Err(RunError::InvalidWindow(window_ms));
    }
    if models.is_empty() {
        return Err(RunError::NoModels);
    }
    if options.mode == EvaluationMode::Single && models.len() != 1 {
        return Err(RunError::InvalidSingleModels(models.len()));
    }
    let specs: Vec<ModelSpec> = models.iter().map(|(spec, _)| spec.clone()).collect();
    let (corpus, use_exclusions) = corpus.filter_allowed(AllowedUse::Evaluation, false)?;
    let corpus = corpus.resolve_references(data_dir)?;
    let item_ids: Vec<String> = corpus.items.iter().map(|item| item.id.clone()).collect();
    if let Some(existing) = &options.existing {
        validate_resume(
            existing,
            &corpus.version,
            &item_ids,
            ModelStage::Diarization,
            options.mode,
            options.language_mode,
            window_ms,
            &settings,
            &specs,
            &options.keyterms,
        )?;
        validate_resume_commit(existing, options.hooks.corpus_commit.as_deref())?;
    }
    let monitor = MemoryMonitor::start(options.hooks.memory_probe.clone());
    let RunOptions {
        mode,
        language_mode,
        existing,
        hooks,
        keyterms,
    } = options;
    let mut on_progress = hooks.on_progress;
    let corpus_commit = hooks.corpus_commit;

    let recorded_uses = corpus.recorded_uses();
    let mut record = match existing {
        Some(mut existing) => {
            let item_ids: BTreeSet<&str> =
                corpus.items.iter().map(|item| item.id.as_str()).collect();
            for items in existing.systems.values_mut() {
                items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
            }
            for items in existing.diarization.values_mut() {
                items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
            }
            for items in existing.keyterm_results.values_mut() {
                items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
            }
            existing
                .allowed_uses
                .retain(|item_id, _| item_ids.contains(item_id.as_str()));
            existing.allowed_uses.extend(recorded_uses);
            existing.excluded_by_allowed_uses.clear();
            if let Some(excluded) = use_exclusions {
                existing.excluded_by_allowed_uses.push(excluded);
            }
            existing.corpus_commit = corpus_commit;
            existing.keyterm_policy = keyterms.clone();
            existing
        }
        None => RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit,
            item_ids: item_ids.clone(),
            window_ms,
            settings,
            stage: ModelStage::Diarization,
            mode,
            language_mode,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: specs.clone(),
            allowed_uses: recorded_uses,
            excluded_by_allowed_uses: use_exclusions.into_iter().collect(),
            systems: BTreeMap::new(),
            e2e_failed_items: BTreeSet::new(),
            diarization: specs
                .iter()
                .map(|spec| (spec.name.clone(), BTreeMap::new()))
                .collect(),
            keyterm_policy: keyterms.clone(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        },
    };
    for spec in &specs {
        record.diarization.entry(spec.name.clone()).or_default();
    }

    for item in &corpus.items {
        let finished = specs.iter().all(|spec| {
            record
                .diarization
                .get(&spec.name)
                .is_some_and(|results| results.contains_key(&item.id))
        });
        if finished {
            continue;
        }
        let path = data_dir.join(&item.audio.path);
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|source| RunError::ReadAudio {
                id: item.id.clone(),
                path: path.clone(),
                source,
            })?;
        let media_type = media_type(&item.audio.path);
        let audio_ms = audio_duration_ms(&bytes, media_type).await.ok();
        let policy = TranscribePolicy::default();
        for (spec, diarizer) in &models {
            let started = Instant::now();
            let result = diarizer
                .diarize(
                    AudioInput {
                        bytes: &bytes,
                        media_type,
                    },
                    &policy,
                )
                .await;
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let saved = match result {
                Ok(turns) => DiarizationResult {
                    turns: turns.into_iter().map(recorded_turn).collect(),
                    error: None,
                    latency_ms: Some(latency_ms),
                    audio_ms,
                },
                Err(error) => DiarizationResult {
                    turns: Vec::new(),
                    error: Some(error.to_string()),
                    latency_ms: Some(latency_ms),
                    audio_ms,
                },
            };
            record
                .diarization
                .get_mut(&spec.name)
                .expect("diarizer system exists")
                .insert(item.id.clone(), saved);
        }
        update_peak(&mut record, monitor.current());
        if let Some(callback) = on_progress.as_mut() {
            callback(&record).map_err(RunError::Progress)?;
        }
    }

    update_peak(&mut record, monitor.finish().await);
    Ok(record)
}

fn recorded_turn(turn: DiarizationTurn) -> RecordedTurn {
    RecordedTurn {
        start_ms: turn.start_ms,
        end_ms: turn.end_ms,
        speaker: turn.speaker,
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_resume(
    existing: &RunRecord,
    corpus_version: &str,
    item_ids: &[String],
    stage: ModelStage,
    mode: EvaluationMode,
    language_mode: LanguageMode,
    window_ms: u64,
    settings: &serde_json::Value,
    specs: &[ModelSpec],
    keyterms: &KeytermEvaluationPolicy,
) -> Result<(), RunError> {
    let mismatch = |detail: &str| Err(RunError::ResumeMismatch(detail.to_owned()));
    if existing.corpus_version != corpus_version {
        return mismatch("saved run has a different corpus version");
    }
    if existing.item_ids != item_ids {
        return mismatch("saved run used a different corpus item set or filters");
    }
    if existing.stage != stage {
        return mismatch("saved run has a different evaluation stage");
    }
    if existing.mode != mode {
        return mismatch("saved run has a different evaluation mode");
    }
    if existing.language_mode != language_mode {
        return mismatch("saved run uses a different language mode");
    }
    if existing.window_ms != window_ms {
        return mismatch("saved run has a different window_ms");
    }
    if existing.settings != *settings {
        return mismatch("saved run has different settings");
    }
    if existing.models != specs {
        return mismatch("saved run has different models");
    }
    if existing.keyterm_policy != *keyterms {
        return mismatch("saved run uses different key-term settings");
    }
    Ok(())
}

fn store_keyterm_result(
    record: &mut RunRecord,
    system: &str,
    item_id: &str,
    condition: KeytermCondition,
    result: SystemResult,
) {
    match condition {
        KeytermCondition::None => {
            record
                .systems
                .get_mut(system)
                .expect("model system exists")
                .insert(item_id.to_owned(), result);
        }
        KeytermCondition::Own | KeytermCondition::Long => {
            record
                .keyterm_results
                .entry(system.to_owned())
                .or_default()
                .entry(item_id.to_owned())
                .or_default()
                .insert(condition, result);
        }
    }
}

fn validate_resume_commit(
    existing: &RunRecord,
    corpus_commit: Option<&str>,
) -> Result<(), RunError> {
    let Some(expected) = corpus_commit else {
        return Ok(());
    };
    let mismatch = |detail: &str| Err(RunError::ResumeMismatch(detail.to_owned()));
    match existing.corpus_commit.as_deref() {
        Some(actual) if actual == expected => Ok(()),
        Some(_) => mismatch("saved run was recorded against a different corpus manifest"),
        None => mismatch("saved run has no recorded corpus commit"),
    }
}

struct SharedTranscriber(Arc<dyn Transcriber>);

#[async_trait]
impl Transcriber for SharedTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.0.transcribe(audio, policy).await
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn sap_processing::StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        self.0.transcribe_tracked(audio, policy, stages).await
    }

    fn model_identity(&self) -> serde_json::Value {
        self.0.model_identity()
    }

    fn models(&self) -> Vec<sap_processing::ModelInfo> {
        self.0.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.0.supported_languages()
    }

    fn supports_source(&self) -> bool {
        self.0.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.0.transcribe_source(url, policy).await
    }
}

struct LanguageGuard {
    inner: Box<dyn Transcriber>,
    languages: Option<Vec<String>>,
    item_languages: Vec<String>,
}

#[async_trait]
impl Transcriber for LanguageGuard {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if let Some(languages) = &self.languages {
            for language in self.item_languages.iter().chain(policy.language.iter()) {
                if !languages
                    .iter()
                    .any(|supported| same_language(supported, language))
                {
                    return Err(TranscribeError(format!("unsupported language {language}")));
                }
            }
        }
        self.inner.transcribe(audio, policy).await
    }

    fn models(&self) -> Vec<sap_processing::ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }
}

/// Recomputes consensus from saved word-level hypotheses with new voting weights.
#[tracing::instrument(skip_all, level = "debug")]
pub fn rescore_with_config(
    run: &RunRecord,
    config: &RunnerConfig,
) -> Result<RunRecord, RescoreError> {
    rescore_with_config_strict(run, config, false).map(|(record, _)| record)
}

/// Recomputes consensus with new voting weights for items allowed for tuning.
pub fn rescore_with_config_strict(
    run: &RunRecord,
    config: &RunnerConfig,
    strict: bool,
) -> Result<(RunRecord, Option<ExcludedItems>), RescoreError> {
    config.validate()?;
    let run_names: BTreeSet<&str> = run.models.iter().map(|model| model.name.as_str()).collect();
    let config_names: BTreeSet<&str> = config
        .models
        .iter()
        .map(|model| model.name.as_str())
        .collect();
    if let Some(name) = config_names.difference(&run_names).next() {
        return Err(RescoreError::UnknownModel((*name).to_owned()));
    }
    if let Some(name) = run_names.difference(&config_names).next() {
        return Err(RescoreError::MissingModel((*name).to_owned()));
    }
    let (filtered, excluded) = run.filter_allowed(AllowedUse::Tuning, strict)?;
    let replacements: BTreeMap<&str, &ModelConfig> = config
        .models
        .iter()
        .map(|model| (model.name.as_str(), model))
        .collect();
    let mut rescored = filtered;
    if let Some(excluded) = &excluded {
        if let Some(existing) = rescored
            .excluded_by_allowed_uses
            .iter_mut()
            .find(|entry| entry.purpose == AllowedUse::Tuning)
        {
            existing.items += excluded.items;
            for (source, count) in &excluded.sources {
                *existing.sources.entry(source.clone()).or_default() += count;
            }
        } else {
            rescored.excluded_by_allowed_uses.push(excluded.clone());
        }
    }
    for spec in &mut rescored.models {
        let replacement = replacements[spec.name.as_str()];
        spec.weight = replacement.weight;
        spec.languages = replacement.languages.clone();
    }

    let item_ids: BTreeSet<String> = rescored
        .systems
        .values()
        .flat_map(|items| items.keys().cloned())
        .collect();
    let mut consensus_results = BTreeMap::new();
    for item_id in item_ids {
        let mut chunks_by_index: BTreeMap<usize, Vec<WeightedHypothesis>> = BTreeMap::new();
        for spec in &rescored.models {
            let Some(result) = rescored
                .systems
                .get(&spec.name)
                .and_then(|systems| systems.get(&item_id))
            else {
                continue;
            };
            if result.chunks.is_empty() {
                if result.transcript.is_some() {
                    return Err(RescoreError::MissingHypotheses {
                        item: item_id,
                        system: spec.name.clone(),
                    });
                }
                continue;
            }
            for chunk in &result.chunks {
                chunks_by_index
                    .entry(chunk.index)
                    .or_default()
                    .push(WeightedHypothesis {
                        transcript: transcript_from_chunk(chunk),
                        weight: spec.weight,
                        supported_languages: model_languages(&spec.kind),
                        word_confidence_available: matches!(
                            spec.kind,
                            ModelKind::Primary | ModelKind::Tertiary
                        ),
                    });
            }
        }

        let consensus = build_consensus_result(chunks_by_index);
        consensus_results.insert(item_id, consensus);
    }
    rescored
        .systems
        .insert("consensus".into(), consensus_results);

    rescored.keyterm_results.remove("consensus");
    for condition in [KeytermCondition::Own, KeytermCondition::Long] {
        let item_ids: BTreeSet<String> = rescored
            .keyterm_results
            .values()
            .flat_map(|items| {
                items
                    .iter()
                    .filter(|(_, conditions)| conditions.contains_key(&condition))
                    .map(|(item_id, _)| item_id.clone())
            })
            .collect();
        for item_id in item_ids {
            let mut chunks_by_index: BTreeMap<usize, Vec<WeightedHypothesis>> = BTreeMap::new();
            for spec in &rescored.models {
                let Some(result) = rescored
                    .keyterm_results
                    .get(&spec.name)
                    .and_then(|items| items.get(&item_id))
                    .and_then(|conditions| conditions.get(&condition))
                else {
                    continue;
                };
                if result.chunks.is_empty() {
                    if result.transcript.is_some() {
                        return Err(RescoreError::MissingHypotheses {
                            item: item_id,
                            system: spec.name.clone(),
                        });
                    }
                    continue;
                }
                for chunk in &result.chunks {
                    chunks_by_index
                        .entry(chunk.index)
                        .or_default()
                        .push(WeightedHypothesis {
                            transcript: transcript_from_chunk(chunk),
                            weight: spec.weight,
                            supported_languages: model_languages(&spec.kind),
                            word_confidence_available: matches!(
                                spec.kind,
                                ModelKind::Primary | ModelKind::Tertiary
                            ),
                        });
                }
            }
            let consensus = build_consensus_result(chunks_by_index);
            rescored
                .keyterm_results
                .entry("consensus".into())
                .or_default()
                .entry(item_id)
                .or_default()
                .insert(condition, consensus);
        }
    }
    Ok((rescored, excluded))
}

fn build_consensus_result(
    chunks_by_index: BTreeMap<usize, Vec<WeightedHypothesis>>,
) -> SystemResult {
    if chunks_by_index.is_empty() {
        SystemResult {
            transcript: None,
            error: Some("no usable model hypotheses".into()),
            chunks: Vec::new(),
            latency_ms: None,
            audio_ms: None,
        }
    } else {
        let mut texts = Vec::new();
        let mut words = Vec::new();
        let mut qa_utterances = Vec::new();
        let mut language = None;
        let mut failure = None;
        for hypotheses in chunks_by_index.into_values() {
            let mut voted = match rover_vote_hypotheses(hypotheses) {
                Ok(transcript) => transcript,
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            };
            if language.is_none() {
                language = voted.language.take();
            }
            let chunk = CapturedTranscript::from_transcript(0, &voted);
            if !chunk.text.is_empty() {
                texts.push(chunk.text);
            }
            words.extend(chunk.words);
            qa_utterances.extend(chunk.qa_utterances);
        }
        if let Some(error) = failure {
            SystemResult {
                transcript: None,
                error: Some(error),
                chunks: Vec::new(),
                latency_ms: None,
                audio_ms: None,
            }
        } else {
            let text = texts.join(" ");
            SystemResult {
                transcript: Some(text.clone()),
                error: None,
                chunks: vec![CapturedTranscript {
                    index: 0,
                    language,
                    text,
                    words,
                    qa_utterances,
                }],
                latency_ms: None,
                audio_ms: None,
            }
        }
    }
}

fn model_languages(kind: &ModelKind) -> Option<&'static [&'static str]> {
    Some(match kind {
        ModelKind::Primary => QWEN3_LANGUAGES,
        ModelKind::Secondary => WHISPER_LANGUAGES,
        ModelKind::Tertiary => PARAKEET_LANGUAGES,
        ModelKind::Diarization | ModelKind::Custom(_) => return None,
    })
}

fn transcript_from_chunk(chunk: &CapturedTranscript) -> Transcript {
    let mut words = chunk.words.clone();
    if words.is_empty() && !chunk.text.trim().is_empty() {
        words = chunk
            .text
            .split_whitespace()
            .map(|word| Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 0,
                text: word.to_owned(),
                confidence: None,
                estimated: true,
            })
            .collect();
    }
    let start_ms = words.first().map_or(0, |word| word.start_ms);
    let end_ms = words.last().map_or(0, |word| word.end_ms);
    let utterances = if words.is_empty() {
        Vec::new()
    } else {
        vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: chunk.text.clone(),
            speaker: None,
            words,
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: chunk.language.clone(),
            language_confidence: chunk.language.as_ref().map(|_| 1.0),
            language_source: chunk
                .language
                .as_ref()
                .map(|_| sap_domain::LanguageSource::Detected),
        }]
    };
    let mut transcript = Transcript {
        invented_text_removed: Default::default(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        language_evidence: None,
        status: TranscriptStatus::Final,
        language: chunk.language.clone(),
        utterances,
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        languages: Vec::new(),
    };
    transcript.update_language_summary();
    transcript
}

fn item_languages(item: &crate::manifest::Item) -> Vec<String> {
    item.reference
        .segments
        .iter()
        .map(|segment| segment.language.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn unique_language(item: &crate::manifest::Item) -> Option<String> {
    let languages = item_languages(item);
    (languages.len() == 1).then(|| languages[0].clone())
}

fn media_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "webm" => "audio/webm",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "m4a" | "mp4" => "audio/mp4",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RescoreError {
    /// The runner configuration is invalid.
    #[error(transparent)]
    Config(#[from] RunConfigError),
    /// Configuration names a model that the saved run does not contain.
    #[error("configuration model {0:?} is not present in the saved run")]
    UnknownModel(String),
    /// The saved run contains a model missing from the configuration.
    #[error("saved run model {0:?} is missing from the configuration")]
    MissingModel(String),
    /// A saved result has no word-level hypotheses to re-vote.
    #[error(
        "saved run has no word-level hypotheses for item {item:?} system {system:?}; rerun the corpus to capture them"
    )]
    MissingHypotheses {
        /// Item identifier.
        item: String,
        /// Model system name.
        system: String,
    },
    /// Allowed-use filtering failed.
    #[error(transparent)]
    AllowedUse(#[from] AllowedUseError),
}

#[derive(Debug, thiserror::Error)]
pub enum RunConfigError {
    /// Configuration could not be read.
    #[error("cannot read runner configuration: {0}")]
    Io(#[from] std::io::Error),
    /// Configuration is not valid JSON.
    #[error("invalid runner configuration JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Configuration violates a runner rule.
    #[error("invalid runner configuration: {0}")]
    Invalid(String),
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The runner configuration is invalid.
    #[error(transparent)]
    Config(#[from] RunConfigError),
    /// The corpus manifest or a fetched reference file is invalid.
    #[error(transparent)]
    Manifest(#[from] crate::manifest::ManifestError),
    /// Allowed-use filtering failed.
    #[error(transparent)]
    AllowedUse(#[from] AllowedUseError),
    /// No models were supplied.
    #[error("at least one model is required")]
    NoModels,
    /// Chunk window is too small.
    #[error("window_ms must be at least 1000, got {0}")]
    InvalidWindow(u64),
    /// Single mode received more than one model.
    #[error("single mode requires exactly one model, got {0}")]
    InvalidSingleModels(usize),
    /// An audio file could not be read.
    #[error("cannot read audio for item {id:?} at {path:?}: {source}")]
    ReadAudio {
        /// Item identifier.
        id: String,
        /// Resolved media path.
        path: std::path::PathBuf,
        /// File system error.
        source: std::io::Error,
    },
    /// A saved partial run cannot be resumed with this configuration.
    #[error("cannot resume saved run: {0}")]
    ResumeMismatch(String),
    /// Incremental progress could not be written.
    #[error("cannot write run progress: {0}")]
    Progress(String),
    /// A model manifest was configured without a registry provider.
    #[error(
        "model {model:?} uses manifest {manifest:?}, but this provider has no model registry; provide a manifest-backed provider once #34 lands"
    )]
    ManifestUnsupported {
        /// Model label.
        model: String,
        /// Configured manifest path or identifier.
        manifest: String,
    },
    /// The built-in provider does not know a custom protocol.
    #[error("model {model:?} uses unsupported model protocol {kind:?}")]
    UnsupportedModelKind {
        /// Model label.
        model: String,
        /// Configured protocol name.
        kind: String,
    },
    /// A model protocol cannot serve the requested stage.
    #[error("model {model:?} protocol {kind:?} cannot run the {stage} stage")]
    WrongStage {
        /// Model label.
        model: String,
        /// Configured protocol name.
        kind: String,
        /// Requested stage.
        stage: &'static str,
    },
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};
    use sap_processing::TranscribeError;

    use super::*;
    use crate::manifest::{
        Access, AudioSource, Item, KeytermKind, KeytermMetadata, KeytermTerm, License, Origin,
        Reference, ReferenceKind, Segment, Source, Split, Tags,
    };

    struct Fixed {
        text: String,
        fail: bool,
        language: Option<String>,
    }

    impl Fixed {
        fn text(text: &str) -> Self {
            Self {
                text: text.into(),
                fail: false,
                language: Some("en".into()),
            }
        }
    }

    #[async_trait]
    impl Transcriber for Fixed {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            if self.fail {
                return Err(TranscribeError("model unavailable".into()));
            }
            let words = self
                .text
                .split_whitespace()
                .enumerate()
                .map(|(index, word)| Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: u64::try_from(index * 100).unwrap(),
                    end_ms: u64::try_from(index * 100 + 100).unwrap(),
                    text: format!(" {word}"),
                    confidence: Some(1.0),
                    estimated: false,
                })
                .collect();
            Ok(Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: TranscriptStatus::Final,
                language: policy.language.clone().or_else(|| self.language.clone()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: self.text.clone(),
                    speaker: None,
                    words,
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    struct Counting {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        policy_languages: Arc<std::sync::Mutex<Vec<Option<String>>>>,
        language: Option<String>,
    }

    #[async_trait]
    impl Transcriber for Counting {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.policy_languages
                .lock()
                .unwrap()
                .push(policy.language.clone());
            Ok(Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: TranscriptStatus::Final,
                language: policy.language.clone().or_else(|| self.language.clone()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "hello".into(),
                    speaker: None,
                    words: vec![Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 100,
                        text: "hello".into(),
                        confidence: Some(1.0),
                        estimated: false,
                    }],
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    struct FixedDiarizer;

    #[async_trait]
    impl Diarizer for FixedDiarizer {
        async fn diarize(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
            Ok(vec![DiarizationTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "speaker_00".into(),
            }])
        }
    }

    fn corpus() -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items: vec![Item {
                id: "one".into(),
                domain: "misc".into(),
                session: "s1".into(),
                split: Split::Test,
                access: Access::Restricted,
                origin: Origin::Natural,
                source_id: None,
                allowed_uses: None,
                speaker_count: None,
                tags: Tags::default(),
                audio: AudioSource {
                    path: "one.wav".into(),
                    url: None,
                    sha256: "a".repeat(64),
                    variants: BTreeMap::new(),
                },
                source: None,
                license: License {
                    spdx: "LicenseRef-test".into(),
                    url: String::new(),
                    attribution: String::new(),
                },
                reference: Reference {
                    kind: ReferenceKind::HumanVerified,
                    segments: vec![Segment {
                        language: "en".into(),
                        text: "hello".into(),
                        speaker: None,
                        start_ms: None,
                        end_ms: None,
                        words: None,
                    }],
                    file: None,
                },

                keyterms: None,
            }],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn two_item_corpus() -> Corpus {
        let mut corpus = corpus();
        let mut second = corpus.items[0].clone();
        second.id = "two".into();
        second.session = "s2".into();
        second.audio.path = "two.wav".into();
        corpus.items.push(second);
        corpus
    }

    fn sourced_corpus(uses: &[AllowedUse]) -> Corpus {
        let mut corpus = corpus();
        corpus.schema = 2;
        corpus.sources.insert(
            "test".into(),
            Source {
                allowed_uses: uses.to_vec(),
            },
        );
        for item in &mut corpus.items {
            item.source_id = Some("test".into());
        }
        corpus
    }

    fn spec(name: &str, weight: f32) -> ModelSpec {
        ModelSpec {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "test-1".into(),
            url: "http://example.test".into(),
            weight,
            languages: None,
            manifest: None,
        }
    }

    fn model_config(name: &str, weight: f32) -> ModelConfig {
        ModelConfig {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "test-1".into(),
            url: "http://example.test".into(),
            weight,
            languages: None,
            manifest: None,
        }
    }

    fn write_audio(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for index in 0..32_000 {
            let t = (index % 16_000) as f32 / 16_000.0;
            let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            let tone = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
            let sample = (tone * envelope * 0.6).clamp(-1.0, 1.0) * f32::from(i16::MAX);
            writer.write_sample(sample as i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    async fn run(model_fail: bool) -> RunRecord {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (
                spec("first", 1.0),
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: model_fail,
                    language: Some("en".into()),
                }),
            ),
            (spec("second", 1.0), Box::new(Fixed::text("hello"))),
        ];
        run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn captures_chunks_for_models_and_consensus() {
        let record = run(false).await;
        let first = &record.systems["first"]["one"];
        let consensus = &record.systems["consensus"]["one"];
        assert_eq!(first.transcript.as_deref(), Some("hello hello hello"));
        assert_eq!(consensus.transcript.as_deref(), Some("hello hello hello"));
        assert!(first.is_usable());
        assert!(first.audio_ms.is_some());
        assert!(first.latency_ms.is_some());
    }

    #[tokio::test]
    async fn failed_model_is_excluded_while_consensus_succeeds() {
        let record = run(true).await;
        assert!(record.systems["first"]["one"].error.is_some());
        assert!(!record.systems["first"]["one"].is_usable());
        assert!(record.systems["consensus"]["one"].is_usable());
    }

    #[tokio::test]
    async fn all_models_failing_fails_consensus() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![(
            spec("first", 1.0),
            Box::new(Fixed {
                text: "hello".into(),
                fail: true,
                language: Some("en".into()),
            }),
        )];
        let record = run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        assert!(record.systems["first"]["one"].error.is_some());
        assert!(record.systems["consensus"]["one"].error.is_some());
        assert!(!record.systems["consensus"]["one"].is_usable());
    }

    #[tokio::test]
    async fn single_model_mode_skips_consensus_and_records_metrics() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let languages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![(
            spec("only", 1.0),
            Box::new(Counting {
                calls: Arc::clone(&calls),
                policy_languages: Arc::clone(&languages),
                language: Some("fr".into()),
            }),
        )];
        let probe: Arc<dyn Fn() -> Option<u64> + Send + Sync> = Arc::new(|| Some(512));
        let record = run_with_transcribers_options(
            &corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            models,
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Auto,
                existing: None,
                hooks: RunHooks {
                    memory_probe: Some(probe),
                    on_progress: None,
                    corpus_commit: None,
                },

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(record.mode, EvaluationMode::Single);
        assert_eq!(record.language_mode, LanguageMode::Auto);
        assert_eq!(
            record.systems.keys().cloned().collect::<Vec<_>>(),
            vec!["only".to_string()]
        );
        let result = &record.systems["only"]["one"];
        assert_eq!(result.detected_language(), Some("fr"));
        assert!(result.latency_ms.is_some());
        assert_eq!(result.audio_ms, Some(2_000));
        assert_eq!(record.peak_gpu_memory_mb, Some(512));
        assert_eq!(*languages.lock().unwrap(), vec![None]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    struct LowConfidence;

    #[async_trait]
    impl Transcriber for LowConfidence {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Ok(Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "hello".into(),
                    speaker: None,
                    words: vec![Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 1_000,
                        text: "hello".into(),
                        confidence: Some(0.2),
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
                    model: "qwen3-asr".into(),
                    version: "1.7b".into(),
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

        fn models(&self) -> Vec<sap_processing::ModelInfo> {
            vec![sap_processing::ModelInfo::new("qwen3-asr", "1.7b").with_word_confidence(true)]
        }
    }

    #[tokio::test]
    async fn single_model_run_captures_confidence_review_metadata() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> =
            vec![(spec("only", 1.0), Box::new(LowConfidence))];
        let record = run_with_transcribers_options(
            &corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            models,
            RunOptions {
                mode: EvaluationMode::Single,
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        let qa = &record.systems["only"]["one"].chunks[0].qa_utterances;
        assert_eq!(qa.len(), 1);
        assert!((qa[0].confidence_score.unwrap() - 0.2).abs() < 1e-6);
        assert!(qa[0].flagged_for_review);
        assert_eq!(
            qa[0].flag_reasons,
            vec![sap_domain::FlagReason::LowWordConfidence]
        );
        assert_eq!(qa[0].language.as_deref(), Some("en"));
    }

    #[tokio::test]
    async fn given_language_mode_passes_reference_language() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let languages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![(
            spec("only", 1.0),
            Box::new(Counting {
                calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                policy_languages: Arc::clone(&languages),
                language: Some("en".into()),
            }),
        )];
        run_with_transcribers_options(
            &corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            models,
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: None,
                hooks: RunHooks::default(),

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(*languages.lock().unwrap(), vec![Some("en".to_string())]);
    }

    #[tokio::test]
    async fn interrupted_run_resumes_without_repeating_finished_items() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        write_audio(&directory.path().join("two.wav"));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let make_models = |calls: Arc<std::sync::atomic::AtomicUsize>| {
            let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![(
                spec("only", 1.0),
                Box::new(Counting {
                    calls,
                    policy_languages: Arc::new(std::sync::Mutex::new(Vec::new())),
                    language: Some("en".into()),
                }),
            )];
            models
        };
        let saved = Arc::new(std::sync::Mutex::new(None));
        let saved_callback = Arc::clone(&saved);
        let mut progress = move |record: &RunRecord| -> Result<(), String> {
            let mut saved = saved_callback.lock().unwrap();
            *saved = Some(record.clone());
            if saved.as_ref().unwrap().systems["only"].contains_key("one") {
                Err("simulated interruption".into())
            } else {
                Ok(())
            }
        };
        let error = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(Arc::clone(&calls)),
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: None,
                hooks: RunHooks {
                    memory_probe: None,
                    on_progress: Some(&mut progress),
                    corpus_commit: Some("commit-one".into()),
                },

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RunError::Progress(_)));
        let partial = saved.lock().unwrap().clone().unwrap();
        assert!(partial.systems["only"].contains_key("one"));
        assert!(!partial.systems["only"].contains_key("two"));
        assert_eq!(partial.corpus_commit.as_deref(), Some("commit-one"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let resumed = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(Arc::clone(&calls)),
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: Some(partial.clone()),
                hooks: RunHooks {
                    corpus_commit: Some("commit-one".into()),
                    ..RunHooks::default()
                },

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(resumed.systems["only"].contains_key("one"));
        assert!(resumed.systems["only"].contains_key("two"));
        assert_eq!(resumed.corpus_commit.as_deref(), Some("commit-one"));

        let mismatched = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(Arc::clone(&calls)),
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: Some(partial.clone()),
                hooks: RunHooks {
                    corpus_commit: Some("commit-two".into()),
                    ..RunHooks::default()
                },

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(mismatched, RunError::ResumeMismatch(_)));

        let mut commitless = partial;
        commitless.corpus_commit = None;
        let missing = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(Arc::clone(&calls)),
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: Some(commitless),
                hooks: RunHooks {
                    corpus_commit: Some("commit-one".into()),
                    ..RunHooks::default()
                },

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(missing, RunError::ResumeMismatch(_)));
    }

    #[tokio::test]
    async fn resume_rejects_different_corpus_version_and_filtered_items() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        write_audio(&directory.path().join("two.wav"));
        let make_models = || -> Vec<(ModelSpec, Box<dyn Transcriber>)> {
            vec![(spec("only", 1.0), Box::new(Fixed::text("hello")))]
        };
        let record = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(),
            RunOptions {
                mode: EvaluationMode::Single,
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(record.item_ids, vec!["one", "two"]);

        let mut changed_version = two_item_corpus();
        changed_version.version = "v2".into();
        let error = run_with_transcribers_options(
            &changed_version,
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(),
            RunOptions {
                mode: EvaluationMode::Single,
                existing: Some(record.clone()),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RunError::ResumeMismatch(_)));
        assert!(error.to_string().contains("corpus version"));

        let mut filtered = two_item_corpus();
        filtered.items.truncate(1);
        let error = run_with_transcribers_options(
            &filtered,
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(),
            RunOptions {
                mode: EvaluationMode::Single,
                existing: Some(record),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RunError::ResumeMismatch(_)));
        assert!(error.to_string().contains("item set or filters"));
    }

    #[tokio::test]
    async fn resume_preserves_peak_gpu_memory_from_progress_writes() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        write_audio(&directory.path().join("two.wav"));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let make_models = |calls: Arc<std::sync::atomic::AtomicUsize>| {
            let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![(
                spec("only", 1.0),
                Box::new(Counting {
                    calls,
                    policy_languages: Arc::new(std::sync::Mutex::new(Vec::new())),
                    language: Some("en".into()),
                }),
            )];
            models
        };
        let saved = Arc::new(std::sync::Mutex::new(None));
        let saved_callback = Arc::clone(&saved);
        let mut progress = move |record: &RunRecord| -> Result<(), String> {
            *saved_callback.lock().unwrap() = Some(record.clone());
            if record.systems["only"].contains_key("one") {
                Err("simulated interruption".into())
            } else {
                Ok(())
            }
        };
        let probe: Arc<dyn Fn() -> Option<u64> + Send + Sync> = Arc::new(|| Some(111));
        let error = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(Arc::clone(&calls)),
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: None,
                hooks: RunHooks {
                    memory_probe: Some(probe),
                    on_progress: Some(&mut progress),
                    corpus_commit: None,
                },

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RunError::Progress(_)));
        let partial = saved.lock().unwrap().clone().unwrap();
        assert_eq!(partial.peak_gpu_memory_mb, Some(111));

        let resumed = run_with_transcribers_options(
            &two_item_corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            make_models(Arc::clone(&calls)),
            RunOptions {
                mode: EvaluationMode::Single,
                language_mode: LanguageMode::Given,
                existing: Some(partial),
                hooks: RunHooks::default(),

                keyterms: KeytermEvaluationPolicy::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(resumed.peak_gpu_memory_mb, Some(111));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn resume_rejects_different_models() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> =
            vec![(spec("one", 1.0), Box::new(Fixed::text("hello")))];
        let record = run_with_transcribers_options(
            &corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            models,
            RunOptions {
                mode: EvaluationMode::Single,
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> =
            vec![(spec("two", 1.0), Box::new(Fixed::text("hello")))];
        let error = run_with_transcribers_options(
            &corpus(),
            directory.path(),
            30_000,
            serde_json::Value::Null,
            models,
            RunOptions {
                mode: EvaluationMode::Single,
                existing: Some(record),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RunError::ResumeMismatch(_)));
    }

    #[tokio::test]
    async fn diarization_runs_alone_and_saves_turns() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let mut diarization_spec = spec("diarizer", 1.0);
        diarization_spec.kind = ModelKind::Diarization;
        let models: Vec<(ModelSpec, Box<dyn Diarizer>)> =
            vec![(diarization_spec, Box::new(FixedDiarizer))];
        let record = run_diarization_with_diarizers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
            RunOptions {
                mode: EvaluationMode::Single,
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(record.stage, ModelStage::Diarization);
        assert!(record.systems.is_empty());
        let result = &record.diarization["diarizer"]["one"];
        assert_eq!(
            result.turns,
            vec![RecordedTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "speaker_00".into()
            }]
        );
        assert!(result.is_usable());
        assert!(result.latency_ms.is_some());
        assert_eq!(result.audio_ms, Some(2_000));
    }

    #[tokio::test]
    async fn rescore_revotes_saved_hypotheses_with_changed_weights() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (spec("first", 1.0), Box::new(Fixed::text("hello"))),
            (spec("second", 1.0), Box::new(Fixed::text("world"))),
        ];
        let tuning_corpus = sourced_corpus(&[AllowedUse::Evaluation, AllowedUse::Tuning]);
        let record = run_with_transcribers(
            &tuning_corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        assert_eq!(
            record.systems["consensus"]["one"].transcript.as_deref(),
            Some("hello hello hello")
        );
        assert!(
            record.systems["first"]["one"]
                .chunks
                .iter()
                .all(|chunk| !chunk.words.is_empty())
        );

        let saved = serde_json::to_string(&record).unwrap();
        let loaded: RunRecord = serde_json::from_str(&saved).unwrap();
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![
                ModelConfig {
                    languages: Some(vec!["en".into()]),
                    ..model_config("first", 1.0)
                },
                model_config("second", 2.0),
            ],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };
        let rescored = rescore_with_config(&loaded, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("world world world")
        );
        assert_eq!(rescored.models[1].weight, 2.0);
        assert_eq!(rescored.models[0].languages, Some(vec!["en".into()]));
    }

    #[tokio::test]
    async fn run_filters_disallowed_evaluation_and_records_allowed_uses() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        write_audio(&directory.path().join("two.wav"));
        let mut corpus = two_item_corpus();
        corpus.schema = 2;
        corpus.sources = BTreeMap::from([
            (
                "open".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            ),
            (
                "tuning".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Tuning],
                },
            ),
        ]);
        corpus.items[0].source_id = Some("open".into());
        corpus.items[1].source_id = Some("tuning".into());
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> =
            vec![(spec("first", 1.0), Box::new(Fixed::text("hello")))];
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        assert_eq!(
            record.systems["consensus"].keys().collect::<Vec<_>>(),
            vec!["one"]
        );
        assert_eq!(record.allowed_uses.len(), 1);
        assert_eq!(
            record.allowed_uses["one"].source_id.as_deref(),
            Some("open")
        );
        assert_eq!(
            record.allowed_uses["one"].allowed_uses,
            vec![AllowedUse::Evaluation, AllowedUse::Tuning]
        );
        assert!(record.item_allows("one", AllowedUse::Evaluation));
        assert!(record.item_allows("one", AllowedUse::Tuning));
        assert!(!record.item_allows("two", AllowedUse::Evaluation));
        assert_eq!(
            record.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Evaluation,
                items: 1,
                sources: BTreeMap::from([("tuning".into(), 1)]),
            }]
        );
    }

    #[tokio::test]
    async fn rescore_filters_tuning_uses_and_refuses_missing_allowed_uses() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        write_audio(&directory.path().join("two.wav"));
        let mut corpus = two_item_corpus();
        corpus.schema = 2;
        corpus.sources = BTreeMap::from([
            (
                "open".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            ),
            (
                "eval_only".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation],
                },
            ),
        ]);
        corpus.items[0].source_id = Some("open".into());
        corpus.items[1].source_id = Some("eval_only".into());
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (spec("first", 1.0), Box::new(Fixed::text("hello"))),
            (spec("second", 1.0), Box::new(Fixed::text("world"))),
        ];
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![model_config("first", 1.0), model_config("second", 2.0)],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };

        let (rescored, excluded) = rescore_with_config_strict(&record, &config, false).unwrap();
        assert_eq!(
            rescored.systems["consensus"].keys().collect::<Vec<_>>(),
            vec!["one"]
        );
        assert!(rescored.allowed_uses.contains_key("one"));
        assert!(!rescored.allowed_uses.contains_key("two"));
        assert_eq!(
            excluded,
            Some(ExcludedItems {
                purpose: AllowedUse::Tuning,
                items: 1,
                sources: BTreeMap::from([("eval_only".into(), 1)]),
            })
        );
        assert_eq!(rescored.excluded_by_allowed_uses, vec![excluded.unwrap()]);

        let prior_exclusions = rescored.excluded_by_allowed_uses.clone();
        let (rescored_again, excluded_again) =
            rescore_with_config_strict(&rescored, &config, false).unwrap();
        assert_eq!(excluded_again, None);
        assert_eq!(rescored_again.excluded_by_allowed_uses, prior_exclusions);
        assert_eq!(
            rescored_again.systems["consensus"]
                .keys()
                .collect::<Vec<_>>(),
            vec!["one"]
        );

        let error = rescore_with_config_strict(&record, &config, true).unwrap_err();
        assert!(error.to_string().contains("strict"));
        assert!(error.to_string().contains("eval_only"));

        let mut missing_uses = record.clone();
        missing_uses.allowed_uses.clear();
        let error = rescore_with_config(&missing_uses, &config).unwrap_err();
        assert!(matches!(
            error,
            RescoreError::AllowedUse(AllowedUseError::Empty { .. })
        ));
        assert!(error.to_string().contains("tuning"));
    }

    #[tokio::test]
    async fn resume_clears_stale_tuning_exclusions_from_rescored_run() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        write_audio(&directory.path().join("two.wav"));
        let mut corpus = two_item_corpus();
        corpus.schema = 2;
        corpus.sources = BTreeMap::from([
            (
                "open".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            ),
            (
                "eval_only".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation],
                },
            ),
            (
                "tuning_only".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Tuning],
                },
            ),
        ]);
        corpus.items[0].source_id = Some("open".into());
        corpus.items[1].source_id = Some("eval_only".into());
        let mut third = corpus.items[1].clone();
        third.id = "three".into();
        third.session = "s3".into();
        third.audio.path = "three.wav".into();
        third.source_id = Some("tuning_only".into());
        corpus.items.push(third);
        let run_models = || -> Vec<(ModelSpec, Box<dyn Transcriber>)> {
            vec![
                (spec("first", 1.0), Box::new(Fixed::text("hello"))),
                (spec("second", 1.0), Box::new(Fixed::text("world"))),
            ]
        };
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            run_models(),
        )
        .await
        .unwrap();
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![model_config("first", 1.0), model_config("second", 1.0)],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };
        let (rescored, _) = rescore_with_config_strict(&record, &config, false).unwrap();
        assert_eq!(
            rescored.systems["consensus"].keys().collect::<Vec<_>>(),
            vec!["one"]
        );
        assert!(
            rescored
                .excluded_by_allowed_uses
                .iter()
                .any(|entry| entry.purpose == AllowedUse::Tuning)
        );

        let resumed = run_with_transcribers_options(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            run_models(),
            RunOptions {
                existing: Some(rescored),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            resumed.systems["consensus"].keys().collect::<Vec<_>>(),
            vec!["one", "two"]
        );
        assert_eq!(
            resumed.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Evaluation,
                items: 1,
                sources: BTreeMap::from([("tuning_only".into(), 1)]),
            }]
        );
    }

    #[tokio::test]
    async fn decoder_failure_does_not_record_models_as_usable() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("one.wav"), b"not a wav file").unwrap();
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (spec("first", 1.0), Box::new(Fixed::text("hello"))),
            (spec("second", 1.0), Box::new(Fixed::text("hello"))),
        ];
        let record = run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        for name in ["first", "second"] {
            let result = &record.systems[name]["one"];
            assert!(result.transcript.is_none(), "{name}");
            assert!(result.error.is_none(), "{name}");
            assert!(!result.is_usable(), "{name}");
        }
        let consensus = &record.systems["consensus"]["one"];
        assert!(consensus.error.is_some());
        assert!(!consensus.is_usable());
    }

    #[tokio::test]
    async fn model_unsupported_language_is_not_called_or_voted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].language = "zh".into();
        corpus.items[0].reference.segments[0].text = "你好".into();
        let mut english_only = spec("english_only", 1.0);
        english_only.languages = Some(vec!["en".into()]);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (english_only, Box::new(Fixed::text("hello"))),
            (spec("multilingual", 1.0), Box::new(Fixed::text("ni hao"))),
        ];
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        let unsupported = &record.systems["english_only"]["one"];
        assert!(!unsupported.is_usable());
        assert!(
            unsupported
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("unsupported language zh")
        );
        assert_eq!(
            record.systems["consensus"]["one"].transcript.as_deref(),
            Some("ni hao ni hao ni hao")
        );
    }

    #[tokio::test]
    async fn model_unsupported_language_in_mixed_item_is_not_called_or_voted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let mut corpus = corpus();
        corpus.items[0].reference.segments = vec![
            crate::manifest::Segment {
                language: "en".into(),
                text: "hello".into(),
                speaker: None,
                start_ms: None,
                end_ms: None,
                words: None,
            },
            crate::manifest::Segment {
                language: "zh".into(),
                text: "你好".into(),
                speaker: None,
                start_ms: None,
                end_ms: None,
                words: None,
            },
        ];
        let mut english_only = spec("english_only", 1.0);
        english_only.languages = Some(vec!["en".into()]);
        let mut chinese_only = spec("chinese_only", 1.0);
        chinese_only.languages = Some(vec!["zh".into()]);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (english_only, Box::new(Fixed::text("hello"))),
            (chinese_only, Box::new(Fixed::text("ni hao"))),
            (
                spec("multilingual", 1.0),
                Box::new(Fixed::text("hello ni hao")),
            ),
        ];
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        for (name, missing) in [("english_only", "zh"), ("chinese_only", "en")] {
            let unsupported = &record.systems[name]["one"];
            assert!(!unsupported.is_usable());
            assert!(
                unsupported
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains(&format!("unsupported language {missing}"))
            );
        }
        assert_eq!(
            record.systems["consensus"]["one"].transcript.as_deref(),
            Some("hello ni hao hello ni hao hello ni hao")
        );
    }

    #[test]
    fn rescore_filters_models_unsupported_for_consensus_language() {
        use crate::capture::{CapturedTranscript, SystemResult};
        let word = |text: &str| Word {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 100,
            text: text.into(),
            confidence: Some(0.9),
            estimated: false,
        };
        let mut run = RunRecord {
            corpus_version: "v1".into(),
            corpus_commit: None,
            item_ids: Vec::new(),
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: vec![
                ModelSpec {
                    kind: ModelKind::Primary,
                    ..spec("qwen", 1.0)
                },
                ModelSpec {
                    kind: ModelKind::Tertiary,
                    ..spec("parakeet", 1.0)
                },
            ],
            allowed_uses: BTreeMap::from([(
                "one".into(),
                RecordedUses {
                    source_id: None,
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            )]),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::new(),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),

            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        };
        for (name, language, text) in [("qwen", "zh", "你好"), ("parakeet", "en", "hello")] {
            run.systems.insert(
                name.into(),
                BTreeMap::from([(
                    "one".into(),
                    SystemResult {
                        transcript: Some(text.into()),
                        error: None,
                        chunks: vec![CapturedTranscript {
                            index: 0,
                            language: Some(language.into()),
                            text: text.into(),
                            words: vec![word(text)],
                            qa_utterances: Vec::new(),
                        }],
                        latency_ms: None,
                        audio_ms: None,
                    },
                )]),
            );
        }
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![
                ModelConfig {
                    kind: ModelKind::Primary,
                    ..model_config("qwen", 1.0)
                },
                ModelConfig {
                    kind: ModelKind::Tertiary,
                    ..model_config("parakeet", 1.0)
                },
            ],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };
        let rescored = rescore_with_config(&run, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("你好")
        );
    }

    #[test]
    fn rescore_accepts_saved_chunks_without_words() {
        use crate::capture::{CapturedTranscript, SystemResult};
        let run = RunRecord {
            corpus_version: "v1".into(),
            corpus_commit: None,
            item_ids: Vec::new(),
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: vec![spec("legacy", 1.0)],
            systems: BTreeMap::from([(
                "legacy".into(),
                BTreeMap::from([(
                    "one".into(),
                    SystemResult {
                        transcript: Some("hello".into()),
                        error: None,
                        chunks: vec![CapturedTranscript {
                            index: 0,
                            language: Some("en".into()),
                            text: "hello".into(),
                            words: Vec::new(),
                            qa_utterances: Vec::new(),
                        }],
                        latency_ms: None,
                        audio_ms: None,
                    },
                )]),
            )]),
            allowed_uses: BTreeMap::from([(
                "one".into(),
                RecordedUses {
                    source_id: None,
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            )]),
            excluded_by_allowed_uses: Vec::new(),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),

            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        };
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![model_config("legacy", 1.0)],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };
        let rescored = rescore_with_config(&run, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn configuration_rejects_bad_weights_and_reserved_names() {
        let base = RunnerConfig {
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![ModelConfig {
                name: "qwen".into(),
                kind: ModelKind::Primary,
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: None,
            }],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };
        base.validate().unwrap();

        let mut bad = base.clone();
        bad.models[0].weight = 0.0;
        assert!(bad.validate().is_err());

        let mut reserved = base.clone();
        reserved.models[0].name = "consensus".into();
        assert!(reserved.validate().is_err());
        let mut empty_languages = base.clone();
        empty_languages.models[0].languages = Some(Vec::new());
        assert!(empty_languages.validate().is_err());

        let mut single_multiple = base;
        single_multiple.mode = EvaluationMode::Single;
        single_multiple.models.push(ModelConfig {
            name: "whisper".into(),
            kind: ModelKind::Secondary,
            version: "1".into(),
            url: "http://example.test".into(),
            weight: 1.0,
            languages: None,
            manifest: None,
        });
        assert!(single_multiple.validate().is_err());
    }

    #[test]
    fn model_kinds_accept_protocol_names_aliases_and_custom_extensions() {
        let parse = |kind: &str| {
            serde_json::from_value::<ModelKind>(serde_json::Value::String(kind.into())).unwrap()
        };
        assert_eq!(parse("primary"), ModelKind::Primary);
        assert_eq!(parse("qwen_chat"), ModelKind::Primary);
        assert_eq!(parse("secondary"), ModelKind::Secondary);
        assert_eq!(parse("onnx_asr"), ModelKind::Secondary);
        assert_eq!(parse("tertiary"), ModelKind::Tertiary);
        assert_eq!(parse("onnx_diarization"), ModelKind::Diarization);
        assert_eq!(
            parse("my_protocol"),
            ModelKind::Custom("my_protocol".into())
        );
        let model = ModelConfig {
            name: "new".into(),
            kind: ModelKind::Custom("my_protocol".into()),
            version: "1".into(),
            url: "http://example.test".into(),
            weight: 1.0,
            languages: None,
            manifest: None,
        };
        let error = match HttpModelProvider.transcriber(&model) {
            Err(error) => error,
            Ok(_) => panic!("custom protocol should need a provider"),
        };
        assert!(matches!(error, RunError::UnsupportedModelKind { .. }));

        let mut manifest_model = model;
        manifest_model.manifest = Some("models/new.toml".into());
        let error = match HttpModelProvider.transcriber(&manifest_model) {
            Err(error) => error,
            Ok(_) => panic!("manifest should need a registry provider"),
        };
        assert!(matches!(error, RunError::ManifestUnsupported { .. }));
    }

    struct CustomProvider;

    impl ModelProvider for CustomProvider {
        fn transcriber(&self, model: &ModelConfig) -> Result<Box<dyn Transcriber>, RunError> {
            if model.kind == ModelKind::Custom("my_protocol".into())
                && model.manifest.as_deref() == Some("models/new.toml")
            {
                Ok(Box::new(Fixed::text("hello")))
            } else {
                Err(RunError::UnsupportedModelKind {
                    model: model.name.clone(),
                    kind: model.kind.as_str().to_owned(),
                })
            }
        }

        fn diarizer(&self, model: &ModelConfig) -> Result<Box<dyn Diarizer>, RunError> {
            Err(RunError::WrongStage {
                model: model.name.clone(),
                kind: model.kind.as_str().to_owned(),
                stage: "diarization",
            })
        }
    }

    #[tokio::test]
    async fn custom_provider_can_resolve_a_new_protocol_or_manifest() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let config = RunnerConfig {
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Single,
            language_mode: LanguageMode::Auto,
            models: vec![ModelConfig {
                name: "new-model".into(),
                kind: ModelKind::Custom("my_protocol".into()),
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: Some("models/new.toml".into()),
            }],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        };
        let record = run_corpus_resumable(
            &corpus(),
            directory.path(),
            &config,
            &CustomProvider,
            None,
            RunHooks::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            record.systems["new-model"]["one"].transcript.as_deref(),
            Some("hello")
        );
    }

    struct PolicyRecorder {
        seen: Arc<std::sync::Mutex<Vec<Option<Vec<String>>>>>,
    }

    #[async_trait]
    impl Transcriber for PolicyRecorder {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            self.seen
                .lock()
                .unwrap()
                .push(policy.keyterms.as_ref().map(|entries| {
                    entries
                        .iter()
                        .flat_map(sap_domain::KeytermEntry::variants)
                        .collect()
                }));
            Ok(Transcript {
                language_evidence: None,
                status: TranscriptStatus::Final,
                language: policy.language.clone(),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 900,
                    text: "take metformin".into(),
                    speaker: None,
                    words: vec![
                        Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 300,
                            text: "take".into(),
                            confidence: Some(1.0),
                            estimated: false,
                        },
                        Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 300,
                            end_ms: 900,
                            text: "metformin".into(),
                            confidence: Some(1.0),
                            estimated: false,
                        },
                    ],
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                invented_text_removed: Default::default(),
            })
        }
    }

    #[tokio::test]
    async fn keyterm_items_run_none_own_and_long_conditions_and_resume() {
        let directory = tempfile::tempdir().unwrap();
        write_audio(&directory.path().join("one.wav"));
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "take metformin".into();
        corpus.items[0].keyterms = Some(KeytermMetadata {
            kind: KeytermKind::Term,
            terms: vec![KeytermTerm {
                term: "metformin".into(),
                alternates: vec!["metformine".into()],
            }],
        });
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let options = RunOptions {
            mode: EvaluationMode::Single,
            keyterms: KeytermEvaluationPolicy {
                accept_alternate_spellings: true,
                long_list_size: 128,
            },
            ..RunOptions::default()
        };
        let record = run_with_transcribers_options(
            &corpus,
            directory.path(),
            30_000,
            serde_json::Value::Null,
            vec![(
                spec("one", 1.0),
                Box::new(PolicyRecorder {
                    seen: Arc::clone(&seen),
                }),
            )],
            options,
        )
        .await
        .unwrap();
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0], None);
        assert_eq!(
            calls[1],
            Some(vec!["metformin".to_owned(), "metformine".to_owned()])
        );
        let long = calls[2].as_ref().unwrap();
        assert_eq!(
            long.len(),
            129,
            "own group has two spellings plus 127 fillers"
        );
        assert_eq!(long[0], "metformin");
        assert_eq!(long[1], "metformine");
        assert!(record.systems["one"].contains_key("one"));
        assert!(record.keyterm_results["one"]["one"].contains_key(&KeytermCondition::Own));
        assert!(record.keyterm_results["one"]["one"].contains_key(&KeytermCondition::Long));
        assert!(record.keyterm_policy.accept_alternate_spellings);
        assert_eq!(
            record
                .keyterm_result("one", "one", KeytermCondition::Own)
                .unwrap()
                .transcript
                .as_deref(),
            Some("take metformin")
        );
        assert_eq!(
            record
                .keyterm_result("one", "one", KeytermCondition::Long)
                .unwrap()
                .transcript
                .as_deref(),
            Some("take metformin")
        );

        let resumed_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let resumed = run_with_transcribers_options(
            &corpus,
            directory.path(),
            30_000,
            serde_json::Value::Null,
            vec![(
                spec("one", 1.0),
                Box::new(PolicyRecorder {
                    seen: Arc::clone(&resumed_seen),
                }),
            )],
            RunOptions {
                mode: EvaluationMode::Single,
                existing: Some(record.clone()),
                keyterms: KeytermEvaluationPolicy {
                    accept_alternate_spellings: true,
                    long_list_size: 128,
                },
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert!(resumed_seen.lock().unwrap().is_empty());
        assert_eq!(resumed.keyterm_results, record.keyterm_results);
    }

    #[test]
    fn legacy_run_files_default_new_fields() {
        let legacy = serde_json::json!({
            "corpus_version": "v1",
            "window_ms": 30000,
            "settings": null,
            "models": [{
                "name": "one",
                "kind": "primary",
                "version": "1",
                "url": "http://example.test",
                "weight": 1.0
            }],
            "systems": {
                "consensus": {
                    "one": {"transcript": "hello", "error": null}
                }
            }
        });
        let record: RunRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(record.stage, ModelStage::Asr);
        assert_eq!(record.mode, EvaluationMode::Consensus);
        assert_eq!(record.language_mode, LanguageMode::Given);
        assert!(record.item_ids.is_empty());
        assert_eq!(record.models[0].kind, ModelKind::Primary);
        assert_eq!(record.models[0].manifest, None);
        assert_eq!(record.peak_gpu_memory_mb, None);
        assert!(record.diarization.is_empty());
        assert_eq!(record.keyterm_policy, KeytermEvaluationPolicy::default());
        assert!(record.keyterm_results.is_empty());
        assert_eq!(record.systems["consensus"]["one"].latency_ms, None);
        assert!(record.allowed_uses.is_empty());
        assert!(!record.item_allows("one", AllowedUse::Tuning));
        assert!(!record.item_allows("one", AllowedUse::Training));

        let with_uses = serde_json::json!({
            "corpus_version": "v1",
            "window_ms": 30000,
            "settings": null,
            "models": [],
            "allowed_uses": {
                "one": {
                    "source_id": "test",
                    "allowed_uses": [
                        "evaluation",
                        "tuning",
                        "training",
                        "speaker_identification"
                    ]
                }
            },
            "systems": {}
        });
        let record: RunRecord = serde_json::from_value(with_uses).unwrap();
        for purpose in [
            AllowedUse::Evaluation,
            AllowedUse::Tuning,
            AllowedUse::Training,
            AllowedUse::SpeakerIdentification,
        ] {
            assert!(record.item_allows("one", purpose), "{}", purpose.as_str());
        }
        assert!(!record.item_allows("missing", AllowedUse::Evaluation));
    }
    #[test]
    fn rescore_recomputes_consensus_keyterm_results_from_model_chunks() {
        use crate::capture::{CapturedTranscript, SystemResult};
        let make = |text: &str| SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: vec![CapturedTranscript {
                index: 0,
                language: Some("en".into()),
                text: text.into(),
                words: Vec::new(),
                qa_utterances: Vec::new(),
            }],
            latency_ms: None,
            audio_ms: None,
        };
        let run = RunRecord {
            corpus_version: "v1".into(),
            corpus_commit: None,
            item_ids: vec!["one".into()],
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: vec![spec("one", 1.0), spec("two", 1.0)],
            allowed_uses: BTreeMap::from([(
                "one".into(),
                RecordedUses {
                    source_id: None,
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            )]),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([
                (
                    "one".into(),
                    BTreeMap::from([("one".into(), make("hello"))]),
                ),
                (
                    "two".into(),
                    BTreeMap::from([("one".into(), make("hello"))]),
                ),
            ]),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::from([
                (
                    "one".into(),
                    BTreeMap::from([(
                        "one".into(),
                        BTreeMap::from([
                            (KeytermCondition::Own, make("metformin")),
                            (KeytermCondition::Long, make("metformin")),
                        ]),
                    )]),
                ),
                (
                    "two".into(),
                    BTreeMap::from([(
                        "one".into(),
                        BTreeMap::from([
                            (KeytermCondition::Own, make("metformin")),
                            (KeytermCondition::Long, make("metformin")),
                        ]),
                    )]),
                ),
                (
                    "consensus".into(),
                    BTreeMap::from([(
                        "one".into(),
                        BTreeMap::from([
                            (KeytermCondition::Own, make("stale")),
                            (KeytermCondition::Long, make("stale")),
                        ]),
                    )]),
                ),
            ]),
            e2e_failed_conditions: BTreeMap::new(),
        };
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            keyterms: KeytermEvaluationPolicy::default(),
            models: vec![model_config("one", 2.0), model_config("two", 1.0)],
        };
        let rescored = rescore_with_config(&run, &config).unwrap();
        for condition in [KeytermCondition::Own, KeytermCondition::Long] {
            assert_eq!(
                rescored
                    .keyterm_result("consensus", "one", condition)
                    .unwrap()
                    .transcript
                    .as_deref(),
                Some("metformin"),
                "{}",
                condition.as_str()
            );
        }
        assert_eq!(
            rescored
                .keyterm_result("one", "one", KeytermCondition::Long)
                .unwrap()
                .transcript
                .as_deref(),
            Some("metformin")
        );
    }
}
