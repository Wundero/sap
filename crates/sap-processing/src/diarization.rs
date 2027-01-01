//! Pluggable speaker diarization backends.

use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use speakrs::inference::EmbeddingModel;
use speakrs::{
    AhcConfig, ExecutionMode, ModelBundle, OwnedDiarizationPipeline, PipelineBuilder,
    PipelineConfig,
};

use crate::{
    AudioInput, DiarizationTurn, Diarizer, Embedder, HttpDiarizer, HttpEmbedder, ModelInfo,
    TranscribeError, TranscribePolicy, cosine_similarity, decode_pcm16k,
};

/// Stable identifier of the speakrs WeSpeaker embedding model.
pub const SPEAKRS_EMBEDDING_MODEL_ID: &str = "speakrs-0.8.1/wespeaker-voxceleb-resnet34";

const SAMPLE_RATE: u64 = 16_000;
const MAX_MIN_SPEAKER_ATTEMPTS: u32 = 4;
const AHC_THRESHOLD_STEP: f32 = 0.1;
const MIN_AHC_THRESHOLD: f32 = 0.05;

/// One speaker embedding returned by diarization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerEmbedding {
    /// Speaker label matching the turns.
    pub speaker: String,
    /// Embedding vector, L2-normalised by speakrs when it comes from a centroid.
    pub embedding: Vec<f32>,
}

/// Speaker turns and reusable per-speaker embeddings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiarizationOutput {
    /// Speaker turns sorted by start time.
    pub turns: Vec<DiarizationTurn>,
    /// One embedding per speaker when the backend produces them.
    pub speaker_embeddings: Vec<SpeakerEmbedding>,
}

impl DiarizationOutput {
    /// Returns the embedding for a speaker label, when present.
    #[must_use]
    pub fn embedding_for(&self, speaker: &str) -> Option<&[f32]> {
        self.speaker_embeddings
            .iter()
            .find(|entry| entry.speaker == speaker)
            .map(|entry| entry.embedding.as_slice())
    }
}

/// A pluggable speaker diarization backend.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait DiarizationBackend: Send + Sync {
    /// Diarizes audio under the speaker-count bounds in `policy`.
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<DiarizationOutput, TranscribeError>;

    /// Extracts one speaker embedding for enrollment or matching.
    async fn embed(&self, _audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        Err(TranscribeError::new(
            "diarization backend does not support speaker embeddings",
        ))
    }

    /// Whether this backend can extract speaker embeddings.
    fn supports_embeddings(&self) -> bool {
        false
    }

    /// Identifies the diarization model this backend invokes.
    fn model(&self) -> ModelInfo {
        ModelInfo::unknown()
    }

    /// Identifier of the embedding model used by this backend.
    fn embedding_model_id(&self) -> &str {
        "unspecified"
    }

    /// Identifies the embedding model used by this backend.
    fn embedding_model(&self) -> ModelInfo {
        ModelInfo::unknown()
    }

    /// Stable identity of the backend configuration for resumable stages.
    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({"kind": std::any::type_name::<Self>()})
    }
}

/// HTTP diarization service backend (the existing `/diarize` protocol).
pub struct HttpDiarizationBackend {
    diarizer: HttpDiarizer,
    embedder: Option<HttpEmbedder>,
    embedding_model_id: String,
}

impl HttpDiarizationBackend {
    /// Creates a backend from an existing HTTP diarizer client.
    #[must_use]
    pub fn new(diarizer: HttpDiarizer) -> Self {
        Self {
            diarizer,
            embedder: None,
            embedding_model_id: "http-default".to_owned(),
        }
    }

    /// Adds an HTTP embedding client and its model identifier.
    #[must_use]
    pub fn with_embedder(mut self, embedder: HttpEmbedder, model_id: impl Into<String>) -> Self {
        self.embedder = Some(embedder);
        self.embedding_model_id = model_id.into();
        self
    }
}

#[async_trait]
impl DiarizationBackend for HttpDiarizationBackend {
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<DiarizationOutput, TranscribeError> {
        let turns = self.diarizer.diarize(audio, policy).await?;
        Ok(DiarizationOutput {
            turns,
            speaker_embeddings: Vec::new(),
        })
    }

    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        self.embedder
            .as_ref()
            .ok_or_else(|| TranscribeError::new("embedding service is not configured"))?
            .embed(audio)
            .await
    }

    fn supports_embeddings(&self) -> bool {
        self.embedder.is_some()
    }

    fn model(&self) -> ModelInfo {
        self.diarizer.model()
    }

    fn embedding_model_id(&self) -> &str {
        &self.embedding_model_id
    }

    fn embedding_model(&self) -> ModelInfo {
        self.embedder
            .as_ref()
            .map(Embedder::model)
            .unwrap_or_else(ModelInfo::unknown)
    }

    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "http",
            "diarizer": self.diarizer.model_identity(),
            "embedding_model": self.embedding_model_id,
            "embeddings": self.supports_embeddings(),
        })
    }
}

/// Adapts a [`DiarizationBackend`] to the turn-only [`Diarizer`] interface.
pub struct BackendDiarizer {
    backend: Arc<dyn DiarizationBackend>,
}

impl BackendDiarizer {
    /// Wraps a backend.
    #[must_use]
    pub fn new(backend: Arc<dyn DiarizationBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Diarizer for BackendDiarizer {
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
        Ok(self.backend.diarize(audio, policy).await?.turns)
    }

    async fn diarize_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<DiarizationOutput, TranscribeError> {
        self.backend.diarize(audio, policy).await
    }

    fn embedding_model_id(&self) -> Option<&str> {
        self.backend
            .supports_embeddings()
            .then(|| self.backend.embedding_model_id())
    }

    fn model(&self) -> ModelInfo {
        self.backend.model()
    }

    fn model_identity(&self) -> serde_json::Value {
        self.backend.model_identity()
    }
}

/// Adapts a [`DiarizationBackend`] to the [`Embedder`] interface.
pub struct BackendEmbedder {
    backend: Arc<dyn DiarizationBackend>,
}

impl BackendEmbedder {
    /// Wraps a backend.
    #[must_use]
    pub fn new(backend: Arc<dyn DiarizationBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Embedder for BackendEmbedder {
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        self.backend.embed(audio).await
    }

    fn model(&self) -> ModelInfo {
        self.backend.embedding_model()
    }

    fn model_id(&self) -> String {
        self.backend.embedding_model_id().to_owned()
    }
}

/// speakrs execution backend selected in configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakrsExecutionMode {
    /// Native Rust CPU inference.
    Cpu,
    /// Native NVIDIA CUDA inference.
    Cuda,
    /// Faster CUDA inference with a 2 second segmentation step.
    CudaFast,
    /// Native Apple CoreML inference.
    CoreMl,
    /// Faster CoreML inference with a 2 second segmentation step.
    CoreMlFast,
    /// AMD GPU inference through ONNX Runtime MIGraphX.
    MiGraphX,
}

impl FromStr for SpeakrsExecutionMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cpu" => Ok(Self::Cpu),
            "cuda" => Ok(Self::Cuda),
            "cuda-fast" | "cuda_fast" => Ok(Self::CudaFast),
            "coreml" => Ok(Self::CoreMl),
            "coreml-fast" | "coreml_fast" => Ok(Self::CoreMlFast),
            "migraphx" => Ok(Self::MiGraphX),
            other => Err(format!(
                "unknown speakrs execution mode {other:?}; expected cpu, cuda, cuda-fast, coreml, coreml-fast, or migraphx"
            )),
        }
    }
}

impl SpeakrsExecutionMode {
    const fn to_execution_mode(self) -> ExecutionMode {
        match self {
            Self::Cpu => ExecutionMode::Cpu,
            Self::Cuda => ExecutionMode::Cuda,
            Self::CudaFast => ExecutionMode::CudaFast,
            Self::CoreMl => ExecutionMode::CoreMl,
            Self::CoreMlFast => ExecutionMode::CoreMlFast,
            Self::MiGraphX => ExecutionMode::MiGraphX,
        }
    }
}

/// Settings for the in-process speakrs backend.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakrsOptions {
    /// Execution backend.
    pub execution_mode: SpeakrsExecutionMode,
    /// Maximum samples passed to a single speakrs pipeline run, in milliseconds.
    pub max_chunk_ms: u64,
    /// Audio included past each chunk core boundary for segmentation context.
    pub overlap_ms: u64,
    /// AHC merge threshold passed to speakrs.
    pub ahc_threshold: f32,
    /// Minimum cosine similarity for matching one speaker across chunks.
    pub cross_chunk_threshold: f32,
}

impl Default for SpeakrsOptions {
    fn default() -> Self {
        Self {
            execution_mode: SpeakrsExecutionMode::Cpu,
            max_chunk_ms: 1_800_000,
            overlap_ms: 10_000,
            ahc_threshold: 0.6,
            cross_chunk_threshold: 0.6,
        }
    }
}

impl SpeakrsOptions {
    /// Validates chunking, thresholds, and bounds.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid chunking or threshold configuration.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_chunk_ms < 1_000 {
            return Err("max_chunk_ms must be at least 1000".to_owned());
        }
        if self.overlap_ms >= self.max_chunk_ms / 2 {
            return Err("overlap_ms must be less than half of max_chunk_ms".to_owned());
        }
        if !(self.ahc_threshold.is_finite() && self.ahc_threshold >= 0.0) {
            return Err("ahc_threshold must be finite and non-negative".to_owned());
        }
        if !(self.cross_chunk_threshold.is_finite()
            && (0.0..=1.0).contains(&self.cross_chunk_threshold))
        {
            return Err("cross_chunk_threshold must be between 0 and 1".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct ChunkTurn {
    start_sec: f64,
    end_sec: f64,
    speaker: String,
}

#[derive(Debug, Clone, Default)]
struct ChunkOutput {
    turns: Vec<ChunkTurn>,
    centroids: Vec<SpeakerEmbedding>,
}

#[derive(Debug, Clone, Copy)]
struct ChunkParams {
    ahc_threshold: f32,
}

trait SpeakrsEngine: Send + Sync {
    fn run_chunk(&self, samples: &[f32], params: ChunkParams) -> Result<ChunkOutput, String>;
    fn embed_samples(&self, _samples: &[f32]) -> Result<Vec<f32>, String> {
        Err("speakrs engine does not support embeddings".to_owned())
    }
}

struct RealSpeakrsEngine {
    pipeline: Mutex<OwnedDiarizationPipeline>,
    embedding: Mutex<Option<EmbeddingModel>>,
    embedding_selector: PathBuf,
    mode: ExecutionMode,
}

impl RealSpeakrsEngine {
    fn load(model_dir: PathBuf, mode: ExecutionMode) -> Result<Self, String> {
        let bundle = ModelBundle::from_dir(model_dir.clone())
            .map_err(|error| format!("cannot load speakrs models: {error}"))?;
        let embedding_selector = bundle.embedding_path().to_path_buf();
        let pipeline = PipelineBuilder::from_bundle(bundle, mode)
            .build()
            .map_err(|error| format!("cannot build speakrs pipeline: {error}"))?;
        Ok(Self {
            pipeline: Mutex::new(pipeline),
            embedding: Mutex::new(None),
            embedding_selector,
            mode,
        })
    }
}

impl SpeakrsEngine for RealSpeakrsEngine {
    fn run_chunk(&self, samples: &[f32], params: ChunkParams) -> Result<ChunkOutput, String> {
        let mut config = PipelineConfig::for_mode(self.mode);
        let ahc = AhcConfig::new(params.ahc_threshold)
            .map_err(|error| format!("invalid AHC threshold: {error}"))?;
        config.clustering = config.clustering.with_ahc(ahc);
        let mut pipeline = self
            .pipeline
            .lock()
            .map_err(|_| "speakrs pipeline lock poisoned".to_owned())?;
        let result = pipeline
            .run_with_config(samples, "chunk", &config)
            .map_err(|error| format!("speakrs diarization failed: {error}"))?;
        let turns = result
            .segments
            .iter()
            .map(|segment| ChunkTurn {
                start_sec: segment.start,
                end_sec: segment.end,
                speaker: segment.speaker.clone(),
            })
            .collect();
        let centroids = result
            .speaker_centroids()
            .into_iter()
            .map(|centroid| SpeakerEmbedding {
                speaker: centroid.label,
                embedding: centroid.embedding,
            })
            .collect();
        Ok(ChunkOutput { turns, centroids })
    }

    fn embed_samples(&self, samples: &[f32]) -> Result<Vec<f32>, String> {
        let mut guard = self
            .embedding
            .lock()
            .map_err(|_| "speakrs embedding lock poisoned".to_owned())?;
        if guard.is_none() {
            let model = EmbeddingModel::with_mode(&self.embedding_selector, self.mode)
                .map_err(|error| format!("cannot load speakrs embedding model: {error}"))?;
            *guard = Some(model);
        }
        let model = guard
            .as_mut()
            .ok_or_else(|| "speakrs embedding model is unavailable".to_owned())?;
        let embedding = model
            .embed(samples)
            .map_err(|error| format!("speakrs embedding failed: {error}"))?;
        Ok(embedding.to_vec())
    }
}

/// In-process speakrs diarization backend.
pub struct SpeakrsDiarizationBackend {
    engine: Arc<dyn SpeakrsEngine>,
    options: SpeakrsOptions,
}

impl SpeakrsDiarizationBackend {
    /// Loads speakrs models from `model_dir`.
    ///
    /// # Errors
    ///
    /// Returns an error when the options or local model files are invalid.
    pub fn from_dir(
        model_dir: impl Into<PathBuf>,
        options: SpeakrsOptions,
    ) -> Result<Self, TranscribeError> {
        options.validate().map_err(TranscribeError::new)?;
        let engine =
            RealSpeakrsEngine::load(model_dir.into(), options.execution_mode.to_execution_mode())
                .map_err(TranscribeError::new)?;
        Ok(Self {
            engine: Arc::new(engine),
            options,
        })
    }

    #[cfg(test)]
    fn from_engine(engine: Arc<dyn SpeakrsEngine>, options: SpeakrsOptions) -> Self {
        Self { engine, options }
    }
}

#[async_trait]
impl DiarizationBackend for SpeakrsDiarizationBackend {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), min_speakers = ?policy.min_speakers, max_speakers = ?policy.max_speakers))]
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<DiarizationOutput, TranscribeError> {
        validate_bounds(policy)?;
        let pcm = decode_pcm16k(audio.bytes, audio.media_type).await?;
        if pcm.is_empty() {
            return Ok(DiarizationOutput::default());
        }
        let samples: Arc<Vec<f32>> = Arc::new(
            pcm.into_iter()
                .map(|sample| f32::from(sample) / 32768.0)
                .collect(),
        );
        let total_ms = u64::try_from(samples.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(1000)
            / SAMPLE_RATE;
        let windows = chunk_windows(total_ms, &self.options);

        let mut threshold = self.options.ahc_threshold;
        let mut best: Option<DiarizationOutput> = None;
        for attempt in 0..MAX_MIN_SPEAKER_ATTEMPTS {
            let output = self.run_windows(&samples, &windows, threshold).await?;
            let count = output.speaker_embeddings.len();
            let below_min = policy
                .min_speakers
                .is_some_and(|min| count < usize::try_from(min).unwrap_or(usize::MAX));
            if best
                .as_ref()
                .is_none_or(|current| count > current.speaker_embeddings.len())
            {
                best = Some(output);
            }
            if !below_min || attempt + 1 >= MAX_MIN_SPEAKER_ATTEMPTS {
                break;
            }
            threshold = (threshold - AHC_THRESHOLD_STEP).max(MIN_AHC_THRESHOLD);
        }
        let mut output = best.unwrap_or_default();
        if let Some(max) = policy.max_speakers {
            merge_output_to_max(&mut output, usize::try_from(max).unwrap_or(usize::MAX));
        }
        if let Some(min) = policy.min_speakers
            && output.speaker_embeddings.len() < usize::try_from(min).unwrap_or(usize::MAX)
        {
            tracing::debug!(
                found = output.speaker_embeddings.len(),
                min,
                "speakrs found fewer speakers than the requested minimum"
            );
        }
        Ok(output)
    }

    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        let pcm = decode_pcm16k(audio.bytes, audio.media_type).await?;
        if pcm.is_empty() {
            return Err(TranscribeError::new(
                "cannot extract an embedding from empty audio",
            ));
        }
        let samples: Vec<f32> = pcm
            .into_iter()
            .map(|sample| f32::from(sample) / 32768.0)
            .collect();
        let engine = Arc::clone(&self.engine);
        let audio_seconds = Some(samples.len() as f64 / SAMPLE_RATE as f64);
        let uses_gpu = matches!(
            self.options.execution_mode,
            SpeakrsExecutionMode::Cuda
                | SpeakrsExecutionMode::CudaFast
                | SpeakrsExecutionMode::MiGraphX
        );
        tokio::task::spawn_blocking(move || {
            sap_telemetry::usage::measure_in_process(
                "embed",
                SPEAKRS_EMBEDDING_MODEL_ID,
                Some("0.8.1".into()),
                audio_seconds,
                uses_gpu,
                sap_telemetry::BatchBasis::AudioSeconds,
                || engine.embed_samples(&samples),
            )
            .map(|(embedding, _report)| embedding)
        })
        .await
        .map_err(|error| TranscribeError::new(format!("embedding task failed: {error}")))?
        .map_err(TranscribeError::new)
    }

    fn supports_embeddings(&self) -> bool {
        true
    }

    fn model(&self) -> ModelInfo {
        ModelInfo::new("speakrs", "0.8.1")
    }

    fn embedding_model_id(&self) -> &str {
        SPEAKRS_EMBEDDING_MODEL_ID
    }

    fn embedding_model(&self) -> ModelInfo {
        ModelInfo::new("speakrs", "0.8.1/wespeaker-voxceleb-resnet34")
    }

    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "speakrs",
            "embedding_model": SPEAKRS_EMBEDDING_MODEL_ID,
            "execution_mode": format!("{:?}", self.options.execution_mode),
            "max_chunk_ms": self.options.max_chunk_ms,
            "overlap_ms": self.options.overlap_ms,
            "ahc_threshold": self.options.ahc_threshold,
            "cross_chunk_threshold": self.options.cross_chunk_threshold,
        })
    }
}

impl SpeakrsDiarizationBackend {
    async fn run_windows(
        &self,
        samples: &Arc<Vec<f32>>,
        windows: &[ChunkWindow],
        ahc_threshold: f32,
    ) -> Result<DiarizationOutput, TranscribeError> {
        let mut raw_turns = Vec::new();
        let mut globals: Vec<GlobalSpeaker> = Vec::new();
        for window in windows {
            let engine = Arc::clone(&self.engine);
            let samples = Arc::clone(samples);
            let start = window.start_sample;
            let end = window.end_sample;
            let audio_seconds = Some((end.saturating_sub(start)) as f64 / SAMPLE_RATE as f64);
            let uses_gpu = matches!(
                self.options.execution_mode,
                SpeakrsExecutionMode::Cuda
                    | SpeakrsExecutionMode::CudaFast
                    | SpeakrsExecutionMode::MiGraphX
            );
            let result = tokio::task::spawn_blocking(move || {
                sap_telemetry::usage::measure_in_process(
                    "diarize",
                    "speakrs",
                    Some("0.8.1".into()),
                    audio_seconds,
                    uses_gpu,
                    sap_telemetry::BatchBasis::AudioSeconds,
                    || engine.run_chunk(&samples[start..end], ChunkParams { ahc_threshold }),
                )
                .map(|(result, _report)| result)
            })
            .await
            .map_err(|error| {
                TranscribeError::new(format!("speakrs diarization task failed: {error}"))
            })?
            .map_err(TranscribeError::new)?;
            let mut chunk = normalize_output(result);
            let mapping =
                reconcile_speakers(&chunk, &mut globals, self.options.cross_chunk_threshold);
            for turn in chunk.turns.drain(..) {
                let Some(mapped) = mapping.get(&turn.speaker) else {
                    continue;
                };
                let Some(start_ms) = seconds_to_ms(turn.start_sec) else {
                    continue;
                };
                let Some(end_ms) = seconds_to_ms(turn.end_sec) else {
                    continue;
                };
                let abs_start = window.start_ms.saturating_add(start_ms);
                let abs_end = window.start_ms.saturating_add(end_ms).min(window.end_ms);
                let clipped_start = abs_start.max(window.core_start_ms);
                let clipped_end = abs_end.min(window.core_end_ms);
                if clipped_end > clipped_start {
                    raw_turns.push(DiarizationTurn {
                        start_ms: clipped_start,
                        end_ms: clipped_end,
                        speaker: mapped.clone(),
                    });
                }
            }
        }
        let turns = merge_touching_turns(raw_turns);
        let used: std::collections::HashSet<&str> =
            turns.iter().map(|turn| turn.speaker.as_str()).collect();
        let speaker_embeddings = globals
            .into_iter()
            .filter(|speaker| used.contains(speaker.label.as_str()))
            .map(|speaker| SpeakerEmbedding {
                speaker: speaker.label,
                embedding: speaker.embedding,
            })
            .collect();
        let mut output = DiarizationOutput {
            turns,
            speaker_embeddings,
        };
        renumber_labels(&mut output);
        Ok(output)
    }
}

#[derive(Debug, Clone)]
struct GlobalSpeaker {
    label: String,
    embedding: Vec<f32>,
    chunks: u32,
}

#[derive(Debug, Clone, Copy)]
struct ChunkWindow {
    start_ms: u64,
    end_ms: u64,
    core_start_ms: u64,
    core_end_ms: u64,
    start_sample: usize,
    end_sample: usize,
}

fn validate_bounds(policy: &TranscribePolicy) -> Result<(), TranscribeError> {
    if let Some(max) = policy.max_speakers
        && max == 0
    {
        return Err(TranscribeError::new("max_speakers must be at least 1"));
    }
    if let (Some(min), Some(max)) = (policy.min_speakers, policy.max_speakers)
        && min > max
    {
        return Err(TranscribeError::new(
            "min_speakers must not exceed max_speakers",
        ));
    }
    Ok(())
}

fn chunk_windows(total_ms: u64, options: &SpeakrsOptions) -> Vec<ChunkWindow> {
    if total_ms == 0 {
        return Vec::new();
    }
    let build = |start_ms: u64, end_ms: u64, core_start_ms: u64, core_end_ms: u64| ChunkWindow {
        start_ms,
        end_ms,
        core_start_ms,
        core_end_ms,
        start_sample: samples_for_ms(start_ms),
        end_sample: samples_for_ms(end_ms),
    };
    if total_ms <= options.max_chunk_ms {
        return vec![build(0, total_ms, 0, total_ms)];
    }
    let step = options
        .max_chunk_ms
        .saturating_sub(options.overlap_ms)
        .max(1);
    let mut windows = Vec::new();
    let mut core_start = 0_u64;
    loop {
        let core_end = core_start.saturating_add(step).min(total_ms);
        let window_end = core_end.saturating_add(options.overlap_ms).min(total_ms);
        windows.push(build(core_start, window_end, core_start, core_end));
        if core_end >= total_ms {
            break;
        }
        core_start = core_end;
    }
    windows
}

fn samples_for_ms(ms: u64) -> usize {
    usize::try_from(ms.saturating_mul(SAMPLE_RATE) / 1000).unwrap_or(usize::MAX)
}

fn seconds_to_ms(seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((seconds * 1000.0).round() as u64)
}

fn normalize_output(mut output: ChunkOutput) -> ChunkOutput {
    let mut order = Vec::<String>::new();
    for turn in &output.turns {
        if !order.iter().any(|label| label == &turn.speaker) {
            order.push(turn.speaker.clone());
        }
    }
    let mut mapping = HashMap::new();
    for (index, label) in order.into_iter().enumerate() {
        mapping.insert(label, format!("speaker_{index:02}"));
    }
    for turn in &mut output.turns {
        if let Some(mapped) = mapping.get(&turn.speaker) {
            turn.speaker.clone_from(mapped);
        }
    }
    for centroid in &mut output.centroids {
        if let Some(mapped) = mapping.get(&centroid.speaker) {
            centroid.speaker.clone_from(mapped);
        }
    }
    output
}

fn reconcile_speakers(
    chunk: &ChunkOutput,
    globals: &mut Vec<GlobalSpeaker>,
    threshold: f32,
) -> HashMap<String, String> {
    let mut local: Vec<String> = Vec::new();
    for turn in &chunk.turns {
        if !local.contains(&turn.speaker) {
            local.push(turn.speaker.clone());
        }
    }
    let mut mapping = HashMap::new();
    for label in local {
        let embedding = chunk
            .centroids
            .iter()
            .find(|centroid| centroid.speaker == label)
            .map(|centroid| centroid.embedding.as_slice());
        let matched = embedding.and_then(|embedding| {
            let mut best: Option<(f32, usize)> = None;
            for (index, speaker) in globals.iter().enumerate() {
                if speaker.embedding.is_empty() {
                    continue;
                }
                let score = cosine_similarity(embedding, &speaker.embedding);
                if score >= threshold && best.is_none_or(|(current, _)| score > current) {
                    best = Some((score, index));
                }
            }
            best.map(|(_, index)| index)
        });
        let global_index = match matched {
            Some(index) => {
                let chunks = globals[index].chunks;
                if let Some(embedding) = embedding {
                    update_centroid(&mut globals[index].embedding, embedding, chunks);
                }
                globals[index].chunks = chunks.saturating_add(1);
                index
            }
            None => {
                let label = format!("speaker_{:02}", globals.len());
                globals.push(GlobalSpeaker {
                    label: label.clone(),
                    embedding: embedding.map(normalize).unwrap_or_default(),
                    chunks: 1,
                });
                globals.len() - 1
            }
        };
        mapping.insert(label, globals[global_index].label.clone());
    }
    mapping
}

#[allow(clippy::cast_possible_truncation)]
fn update_centroid(existing: &mut Vec<f32>, incoming: &[f32], chunks: u32) {
    if existing.len() != incoming.len() || existing.is_empty() {
        existing.clone_from(&normalize(incoming));
        return;
    }
    let weight = f64::from(chunks.max(1));
    let incoming_weight = 1.0_f64;
    let total = weight + incoming_weight;
    let mut merged: Vec<f32> = existing
        .iter()
        .zip(incoming)
        .map(|(old, new)| {
            let value = (f64::from(*old) * weight + f64::from(*new) * incoming_weight) / total;
            value as f32
        })
        .collect();
    let norm = normalize(&merged);
    if !norm.is_empty() {
        merged = norm;
    }
    *existing = merged;
}

fn normalize(vector: &[f32]) -> Vec<f32> {
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm <= 0.0 || !norm.is_finite() {
        return Vec::new();
    }
    vector.iter().map(|value| value / norm).collect()
}

fn merge_output_to_max(output: &mut DiarizationOutput, max: usize) {
    let max = max.max(1);
    while output.speaker_embeddings.len() > max {
        let mut best: Option<(f32, usize, usize)> = None;
        for left in 0..output.speaker_embeddings.len() {
            for right in (left + 1)..output.speaker_embeddings.len() {
                let score = cosine_similarity(
                    &output.speaker_embeddings[left].embedding,
                    &output.speaker_embeddings[right].embedding,
                );
                if best.is_none_or(|(current, _, _)| score > current) {
                    best = Some((score, left, right));
                }
            }
        }
        let Some((_, keep, remove)) = best else {
            break;
        };
        let removed = output.speaker_embeddings.remove(remove);
        for turn in &mut output.turns {
            if turn.speaker == removed.speaker {
                turn.speaker
                    .clone_from(&output.speaker_embeddings[keep].speaker);
            }
        }
        update_centroid(
            &mut output.speaker_embeddings[keep].embedding,
            &removed.embedding,
            1,
        );
    }
    output.turns = merge_touching_turns(std::mem::take(&mut output.turns));
    renumber_labels(output);
}

fn merge_touching_turns(mut turns: Vec<DiarizationTurn>) -> Vec<DiarizationTurn> {
    turns.sort_by(|left, right| {
        left.start_ms
            .cmp(&right.start_ms)
            .then_with(|| left.end_ms.cmp(&right.end_ms))
            .then_with(|| left.speaker.cmp(&right.speaker))
    });
    let mut merged: Vec<DiarizationTurn> = Vec::with_capacity(turns.len());
    for turn in turns {
        if let Some(previous) = merged.last_mut()
            && previous.speaker == turn.speaker
            && turn.start_ms <= previous.end_ms
        {
            previous.end_ms = previous.end_ms.max(turn.end_ms);
            continue;
        }
        merged.push(turn);
    }
    merged
}

fn renumber_labels(output: &mut DiarizationOutput) {
    let mut order = Vec::<String>::new();
    for turn in &output.turns {
        if !order.contains(&turn.speaker) {
            order.push(turn.speaker.clone());
        }
    }
    let mut mapping = HashMap::new();
    for (index, label) in order.into_iter().enumerate() {
        mapping.insert(label, format!("speaker_{index:02}"));
    }
    for turn in &mut output.turns {
        if let Some(mapped) = mapping.get(&turn.speaker) {
            turn.speaker.clone_from(mapped);
        }
    }
    for centroid in &mut output.speaker_embeddings {
        if let Some(mapped) = mapping.get(&centroid.speaker) {
            centroid.speaker.clone_from(mapped);
        }
    }
    output.speaker_embeddings.retain(|centroid| {
        output
            .turns
            .iter()
            .any(|turn| turn.speaker == centroid.speaker)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeEngine {
        calls: AtomicUsize,
        speaker_counts: Vec<usize>,
        chunks: Mutex<Vec<(usize, usize, usize)>>,
    }

    impl FakeEngine {
        fn new(speaker_counts: Vec<usize>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                speaker_counts,
                chunks: Mutex::new(Vec::new()),
            }
        }
    }

    impl SpeakrsEngine for FakeEngine {
        fn run_chunk(&self, samples: &[f32], _params: ChunkParams) -> Result<ChunkOutput, String> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            self.chunks
                .lock()
                .unwrap()
                .push((call, samples.len(), self.speaker_counts.len()));
            let count = self
                .speaker_counts
                .get(call)
                .copied()
                .unwrap_or(*self.speaker_counts.last().unwrap_or(&1))
                .max(1);
            let mut turns = Vec::new();
            let mut centroids = Vec::new();
            let duration = samples.len() as f64 / 16_000.0;
            for index in 0..count {
                turns.push(ChunkTurn {
                    start_sec: 0.0,
                    end_sec: duration,
                    speaker: format!("SPEAKER_{index:02}"),
                });
                let mut embedding = vec![0.0_f32; 8];
                let slot = index % 8;
                embedding[slot] = 1.0;
                centroids.push(SpeakerEmbedding {
                    speaker: format!("SPEAKER_{index:02}"),
                    embedding,
                });
            }
            Ok(ChunkOutput { turns, centroids })
        }

        fn embed_samples(&self, _samples: &[f32]) -> Result<Vec<f32>, String> {
            Ok(vec![1.0, 1.0])
        }
    }

    fn options() -> SpeakrsOptions {
        SpeakrsOptions {
            max_chunk_ms: 2_000,
            overlap_ms: 200,
            ..SpeakrsOptions::default()
        }
    }

    fn wav_bytes(ms: u64) -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut bytes = Vec::new();
        let mut writer = hound::WavWriter::new(std::io::Cursor::new(&mut bytes), spec).unwrap();
        let count = usize::try_from(ms).unwrap() * 16;
        for index in 0..count {
            let sample = if index % 32 == 0 { 1000_i16 } else { 0_i16 };
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        bytes
    }

    #[test]
    fn chunk_windows_cover_long_audio_with_overlap() {
        let windows = chunk_windows(5_000, &options());
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].core_start_ms, 0);
        assert_eq!(windows[0].core_end_ms, 1_800);
        assert_eq!(windows[0].end_ms, 2_000);
        assert_eq!(windows[1].core_start_ms, 1_800);
        assert_eq!(windows[1].core_end_ms, 3_600);
        assert_eq!(windows[2].core_end_ms, 5_000);
        assert_eq!(windows[2].end_ms, 5_000);
    }

    #[test]
    fn max_speakers_merges_similar_centroids() {
        let mut output = DiarizationOutput {
            turns: vec![
                DiarizationTurn {
                    start_ms: 0,
                    end_ms: 1000,
                    speaker: "a".into(),
                },
                DiarizationTurn {
                    start_ms: 1000,
                    end_ms: 2000,
                    speaker: "b".into(),
                },
                DiarizationTurn {
                    start_ms: 2000,
                    end_ms: 3000,
                    speaker: "c".into(),
                },
            ],
            speaker_embeddings: vec![
                SpeakerEmbedding {
                    speaker: "a".into(),
                    embedding: vec![1.0, 0.0],
                },
                SpeakerEmbedding {
                    speaker: "b".into(),
                    embedding: vec![0.99, 0.01],
                },
                SpeakerEmbedding {
                    speaker: "c".into(),
                    embedding: vec![0.0, 1.0],
                },
            ],
        };
        merge_output_to_max(&mut output, 2);
        assert_eq!(output.speaker_embeddings.len(), 2);
        assert_eq!(output.turns.len(), 2);
        assert!(output.turns.iter().all(|turn| turn.speaker != "b"));
    }

    #[tokio::test]
    async fn supports_bounds_and_returns_reusable_embeddings() {
        let engine = Arc::new(FakeEngine::new(vec![1, 3]));
        let backend = SpeakrsDiarizationBackend::from_engine(engine.clone(), options());
        let wav = wav_bytes(1_000);
        let policy = TranscribePolicy {
            min_speakers: Some(3),
            max_speakers: Some(3),
            ..TranscribePolicy::default()
        };
        let output = backend
            .diarize(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            )
            .await
            .unwrap();
        assert_eq!(output.speaker_embeddings.len(), 3);
        assert_eq!(engine.calls.load(Ordering::SeqCst), 2);
        assert!(output.embedding_for("speaker_00").is_some());
    }

    #[tokio::test]
    async fn chunks_long_recordings_and_reconciles_speakers() {
        let engine = Arc::new(FakeEngine::new(vec![1, 1, 1]));
        let backend = SpeakrsDiarizationBackend::from_engine(engine.clone(), options());
        let wav = wav_bytes(5_000);
        let output = backend
            .diarize(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(engine.calls.load(Ordering::SeqCst), 3);
        assert_eq!(output.turns.len(), 1);
        assert_eq!(output.turns[0].start_ms, 0);
        assert_eq!(output.turns[0].end_ms, 5_000);
    }

    #[tokio::test]
    async fn embed_decodes_audio_and_uses_engine() {
        let engine = Arc::new(FakeEngine::new(vec![1]));
        let backend = SpeakrsDiarizationBackend::from_engine(engine, options());
        let wav = wav_bytes(100);
        let embedding = backend
            .embed(AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            })
            .await
            .unwrap();
        assert_eq!(embedding[1], 1.0);
        assert_eq!(backend.embedding_model_id(), SPEAKRS_EMBEDDING_MODEL_ID);
    }

    #[test]
    fn options_validate_chunk_and_threshold_bounds() {
        assert!(SpeakrsOptions::default().validate().is_ok());
        let bad = SpeakrsOptions {
            max_chunk_ms: 500,
            ..SpeakrsOptions::default()
        };
        assert!(bad.validate().is_err());
        let bad = SpeakrsOptions {
            overlap_ms: 1_000_000,
            ..SpeakrsOptions::default()
        };
        assert!(bad.validate().is_err());
    }
}
