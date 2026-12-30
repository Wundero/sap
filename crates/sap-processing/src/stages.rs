//! Stage contracts and backend adapters shared by native, ONNX, sidecar, and vendor runtimes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use sap_domain::{ModelProvenance, ModelPurpose, ModelStatus};

use crate::provenance::ModelInfo;
use crate::registry::{BackendKind, ModelBinding, ModelError, SidecarProtocol, StageKind};
use crate::{
    AlignedTiming, Aligner, AudioInput, DiarizationTurn, Diarizer, HttpDiarizer,
    PrimaryHttpTranscriber, QwenForcedAlignerClient, SecondaryHttpTranscriber, StreamingSession,
    TranscribeError, TranscribePolicy, Transcriber,
};

/// Metadata identifying the immutable model behind a stage.
pub trait StageIdentity: Send + Sync {
    /// Returns the immutable model binding used by this stage.
    fn model_binding(&self) -> &ModelBinding;
}

/// Contract for an ASR stage, regardless of execution backend.
pub trait AsrStage: Transcriber + StageIdentity {}

impl<T: Transcriber + StageIdentity + ?Sized> AsrStage for T {}

/// Contract for an end-to-end diarization stage.
pub trait DiarizationStage: Diarizer + StageIdentity {}

impl<T: Diarizer + StageIdentity + ?Sized> DiarizationStage for T {}

/// Contract for a forced word alignment stage.
pub trait AlignerStage: Aligner + StageIdentity {}

impl<T: Aligner + StageIdentity + ?Sized> AlignerStage for T {}

/// One contiguous speech region produced by a segmentation sub-stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechSegment {
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
}

/// Diarization sub-stage that finds candidate speech segments.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait SegmentationStage: StageIdentity {
    /// Returns speech segments for the supplied audio.
    async fn segment(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<SpeechSegment>, TranscribeError>;
}

/// Diarization sub-stage that embeds each segmented region.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait SpeakerEmbeddingStage: StageIdentity {
    /// Returns one embedding per segment in matching order.
    async fn embed_segments(
        &self,
        audio: AudioInput<'_>,
        segments: &[SpeechSegment],
    ) -> Result<Vec<Vec<f32>>, TranscribeError>;
}

/// Diarization sub-stage that assigns speaker labels to segment embeddings.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait ClusteringStage: StageIdentity {
    /// Returns one speaker label per embedding in matching order.
    async fn cluster(
        &self,
        embeddings: &[Vec<f32>],
        policy: &TranscribePolicy,
    ) -> Result<Vec<String>, TranscribeError>;
}

/// Wraps a transcriber with its immutable model binding.
pub struct BoundAsr {
    binding: ModelBinding,
    inner: Box<dyn Transcriber>,
}

impl BoundAsr {
    /// Binds a transcriber implementation to a model manifest identity.
    #[must_use]
    pub fn new(binding: ModelBinding, inner: Box<dyn Transcriber>) -> Self {
        Self { binding, inner }
    }

    fn model_info(&self) -> ModelInfo {
        ModelInfo::new(self.binding.id.clone(), self.binding.version.clone())
            .with_word_confidence(self.binding.capabilities.word_confidence)
    }

    fn stamp_provenance(&self, transcript: &mut sap_domain::Transcript) {
        transcript
            .model_provenance
            .retain(|entry| entry.purpose != ModelPurpose::Asr);
        let info = self.model_info();
        transcript.model_provenance.insert(
            0,
            ModelProvenance {
                model: info.model,
                version: info.version,
                purpose: ModelPurpose::Asr,
                status: ModelStatus::Succeeded,
                error: None,
                manifest_id: info.manifest_id,
            },
        );
    }
}

impl StageIdentity for BoundAsr {
    fn model_binding(&self) -> &ModelBinding {
        &self.binding
    }
}

#[async_trait]
impl Transcriber for BoundAsr {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let mut transcript = self.inner.transcribe(audio, policy).await?;
        self.stamp_provenance(&mut transcript);
        Ok(transcript)
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![self.model_info()]
    }

    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "bound_asr",
            "model": self.binding.id,
            "version": self.binding.version,
            "backend": self.binding.backend.as_str(),
            "checksum": self.binding.checksum,
        })
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let mut transcript = self.inner.transcribe_source(url, policy).await?;
        self.stamp_provenance(&mut transcript);
        Ok(transcript)
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        self.inner.open_stream(language).await
    }
}

/// Wraps an aligner with its immutable model binding.
pub struct BoundAligner {
    binding: ModelBinding,
    inner: Box<dyn Aligner>,
}

impl BoundAligner {
    /// Binds an aligner implementation to a model manifest identity.
    #[must_use]
    pub fn new(binding: ModelBinding, inner: Box<dyn Aligner>) -> Self {
        Self { binding, inner }
    }
}

impl StageIdentity for BoundAligner {
    fn model_binding(&self) -> &ModelBinding {
        &self.binding
    }
}

#[async_trait]
impl Aligner for BoundAligner {
    async fn align(
        &self,
        audio: AudioInput<'_>,
        language: &str,
        text: &str,
    ) -> Result<Vec<AlignedTiming>, TranscribeError> {
        self.inner.align(audio, language, text).await
    }

    fn model(&self) -> ModelInfo {
        ModelInfo::new(self.binding.id.clone(), self.binding.version.clone())
    }

    fn supported_languages(&self) -> &'static [&'static str] {
        self.inner.supported_languages()
    }

    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "bound_aligner",
            "model": self.binding.id,
            "version": self.binding.version,
            "backend": self.binding.backend.as_str(),
            "checksum": self.binding.checksum,
        })
    }
}

/// Wraps a diarizer with its immutable model binding.
pub struct BoundDiarizer {
    binding: ModelBinding,
    inner: Box<dyn Diarizer>,
}

impl BoundDiarizer {
    /// Binds a diarizer implementation to a model manifest identity.
    #[must_use]
    pub fn new(binding: ModelBinding, inner: Box<dyn Diarizer>) -> Self {
        Self { binding, inner }
    }
}

impl StageIdentity for BoundDiarizer {
    fn model_binding(&self) -> &ModelBinding {
        &self.binding
    }
}

#[async_trait]
impl Diarizer for BoundDiarizer {
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
        self.inner.diarize(audio, policy).await
    }
}

/// Diarization adapter composed from segmentation, embedding, and clustering stages.
pub struct DiarizationPipeline {
    segmentation: Box<dyn SegmentationStage>,
    embedding: Box<dyn SpeakerEmbeddingStage>,
    clustering: Box<dyn ClusteringStage>,
}

impl DiarizationPipeline {
    /// Creates a sub-stage diarization pipeline.
    #[must_use]
    pub fn new(
        segmentation: Box<dyn SegmentationStage>,
        embedding: Box<dyn SpeakerEmbeddingStage>,
        clustering: Box<dyn ClusteringStage>,
    ) -> Self {
        Self {
            segmentation,
            embedding,
            clustering,
        }
    }

    /// Returns the model bindings for the three sub-stages.
    #[must_use]
    pub fn models(&self) -> [&ModelBinding; 3] {
        [
            self.segmentation.model_binding(),
            self.embedding.model_binding(),
            self.clustering.model_binding(),
        ]
    }
}

#[async_trait]
impl Diarizer for DiarizationPipeline {
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
        let segments = self.segmentation.segment(audio, policy).await?;
        if segments.is_empty() {
            return Ok(Vec::new());
        }
        let embeddings = self
            .embedding
            .embed_segments(
                AudioInput {
                    bytes: audio.bytes,
                    media_type: audio.media_type,
                },
                &segments,
            )
            .await?;
        if embeddings.len() != segments.len() {
            return Err(TranscribeError::new(format!(
                "diarization embedding stage returned {} embeddings for {} segments",
                embeddings.len(),
                segments.len()
            )));
        }
        let labels = self.clustering.cluster(&embeddings, policy).await?;
        if labels.len() != segments.len() {
            return Err(TranscribeError::new(format!(
                "diarization clustering stage returned {} labels for {} segments",
                labels.len(),
                segments.len()
            )));
        }
        Ok(segments
            .into_iter()
            .zip(labels)
            .map(|(segment, speaker)| DiarizationTurn {
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                speaker,
            })
            .collect())
    }
}

/// Per-build options supplied to a backend factory.
#[derive(Debug, Clone, Default)]
pub struct BackendOptions {
    /// Shared internal bearer token, when model services require one.
    pub internal_token: Option<String>,
    /// Sidecar base URL from pipeline configuration.
    pub base_url: Option<String>,
    /// Verified local path to this model version's cached weight artifact.
    pub weights_path: Option<PathBuf>,
}

/// Wraps a transcriber so model panics or task failures become ordinary errors.
///
/// Inference runs in a spawned task under a bounded concurrency permit. A poisoned or
/// panicking model therefore fails that transcription instead of unwinding the caller's
/// live connection task. This cannot contain process-level aborts or hardware faults; use
/// a separate role/process or sidecar where those must be isolated.
pub struct FaultIsolatedTranscriber {
    inner: Arc<dyn Transcriber>,
    permits: Arc<tokio::sync::Semaphore>,
    queue_timeout: Duration,
}

impl FaultIsolatedTranscriber {
    /// Wraps `inner` with at most `max_concurrency` in-flight calls and a queue timeout.
    #[must_use]
    pub fn new(
        inner: Box<dyn Transcriber>,
        max_concurrency: usize,
        queue_timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::from(inner),
            permits: Arc::new(tokio::sync::Semaphore::new(max_concurrency.max(1))),
            queue_timeout,
        }
    }

    async fn permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, TranscribeError> {
        match tokio::time::timeout(self.queue_timeout, self.permits.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(TranscribeError::new("model concurrency limiter closed")),
            Err(_) => Err(TranscribeError::new(format!(
                "model concurrency limit reached; queued longer than {} ms",
                self.queue_timeout.as_millis()
            ))),
        }
    }
}

#[async_trait]
impl Transcriber for FaultIsolatedTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let permit = self.permit().await?;
        let inner = self.inner.clone();
        let bytes = audio.bytes.to_vec();
        let media_type = audio.media_type.to_owned();
        let policy = policy.clone();
        let handle = tokio::spawn(async move {
            let _permit = permit;
            inner
                .transcribe(
                    AudioInput {
                        bytes: &bytes,
                        media_type: &media_type,
                    },
                    &policy,
                )
                .await
        });
        handle.await.map_err(|error| {
            TranscribeError::new(if error.is_panic() {
                "in-process model panicked while transcribing".to_owned()
            } else {
                format!("in-process model task failed: {error}")
            })
        })?
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let permit = self.permit().await?;
        let inner = self.inner.clone();
        let url = url.to_owned();
        let policy = policy.clone();
        let handle = tokio::spawn(async move {
            let _permit = permit;
            inner.transcribe_source(&url, &policy).await
        });
        handle.await.map_err(|error| {
            TranscribeError::new(if error.is_panic() {
                "in-process model panicked while transcribing".to_owned()
            } else {
                format!("in-process model task failed: {error}")
            })
        })?
    }

    fn model_identity(&self) -> serde_json::Value {
        self.inner.model_identity()
    }

    fn models(&self) -> Vec<crate::ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        let permit = self.permit().await?;
        let inner = self.inner.clone();
        let language = language.map(str::to_owned);
        let mut handle = tokio::spawn(async move {
            let stream = inner.open_stream(language.as_deref()).await?;
            Ok::<Box<dyn StreamingSession>, TranscribeError>(Box::new(PermittedStreamingSession {
                inner: stream,
                permit: Some(permit),
            }))
        });
        match tokio::time::timeout(self.queue_timeout, &mut handle).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(TranscribeError::new(if error.is_panic() {
                "in-process model panicked while opening a stream".to_owned()
            } else {
                format!("in-process model stream task failed: {error}")
            })),
            Err(_) => {
                handle.abort();
                Err(TranscribeError::new(format!(
                    "in-process model stream open timed out after {} ms",
                    self.queue_timeout.as_millis()
                )))
            }
        }
    }
}

struct PermittedStreamingSession {
    inner: Box<dyn StreamingSession>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

#[async_trait]
impl StreamingSession for PermittedStreamingSession {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<crate::StreamEvent>, TranscribeError> {
        self.inner.push_pcm(pcm).await
    }

    async fn finish(&mut self) -> Result<Vec<crate::StreamEvent>, TranscribeError> {
        let result = self.inner.finish().await;
        self.permit.take();
        result
    }

    fn last_first_text_ms(&self) -> Option<u64> {
        self.inner.last_first_text_ms()
    }
}

/// Factory that builds stage traits for one backend kind.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait BackendFactory: Send + Sync {
    /// Backend kind implemented by this factory.
    fn kind(&self) -> BackendKind;

    /// Validates at config load that this backend can serve `stage` for `binding`.
    fn validate_stage(
        &self,
        binding: &ModelBinding,
        stage: StageKind,
        url: Option<&str>,
    ) -> Result<(), ModelError>;

    /// Builds an ASR stage.
    async fn build_asr(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AsrStage>, ModelError> {
        let _ = options;
        Err(unsupported(self.kind(), StageKind::Asr, &binding))
    }

    /// Builds an end-to-end diarization stage.
    async fn build_diarization(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn DiarizationStage>, ModelError> {
        let _ = options;
        Err(unsupported(self.kind(), StageKind::Diarization, &binding))
    }

    /// Builds a diarization segmentation sub-stage.
    async fn build_segmentation(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn SegmentationStage>, ModelError> {
        let _ = options;
        Err(unsupported(self.kind(), StageKind::Segmentation, &binding))
    }

    /// Builds a diarization speaker embedding sub-stage.
    async fn build_speaker_embedding(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn SpeakerEmbeddingStage>, ModelError> {
        let _ = options;
        Err(unsupported(
            self.kind(),
            StageKind::SpeakerEmbedding,
            &binding,
        ))
    }

    /// Builds a diarization clustering sub-stage.
    async fn build_clustering(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn ClusteringStage>, ModelError> {
        let _ = options;
        Err(unsupported(self.kind(), StageKind::Clustering, &binding))
    }

    /// Builds a forced word alignment stage.
    async fn build_aligner(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AlignerStage>, ModelError> {
        let _ = options;
        Err(unsupported(self.kind(), StageKind::Alignment, &binding))
    }
}

fn unsupported(kind: BackendKind, stage: StageKind, binding: &ModelBinding) -> ModelError {
    ModelError::BackendUnavailable {
        backend: kind,
        stage,
        id: binding.id.clone(),
        message: format!("the {kind} backend does not implement the {stage} stage"),
    }
}

/// Registry of available backend factories keyed by backend kind.
#[derive(Default)]
pub struct BackendRegistry {
    factories: BTreeMap<BackendKind, Arc<dyn BackendFactory>>,
}

impl BackendRegistry {
    /// Creates an empty backend registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry with the HTTP sidecar backend available.
    #[must_use]
    pub fn with_sidecar() -> Self {
        let mut registry = Self::new();
        registry.register(Arc::new(SidecarBackendFactory));
        registry
    }

    /// Registers a backend factory, replacing any previous factory for its kind.
    pub fn register(&mut self, factory: Arc<dyn BackendFactory>) {
        self.factories.insert(factory.kind(), factory);
    }

    /// Returns the factory for `kind`, when registered.
    #[must_use]
    pub fn factory(&self, kind: BackendKind) -> Option<&Arc<dyn BackendFactory>> {
        self.factories.get(&kind)
    }

    /// Validates that a backend can serve a stage before any session starts.
    pub fn validate_stage(
        &self,
        binding: &ModelBinding,
        stage: StageKind,
        url: Option<&str>,
    ) -> Result<(), ModelError> {
        let Some(factory) = self.factories.get(&binding.backend) else {
            return Err(ModelError::BackendUnavailable {
                backend: binding.backend,
                stage,
                id: binding.id.clone(),
                message: format!(
                    "the {} backend is not available in this server build",
                    binding.backend
                ),
            });
        };
        factory.validate_stage(binding, stage, url)
    }
}

/// Built-in factory for HTTP sidecar model services.
pub struct SidecarBackendFactory;

impl SidecarBackendFactory {
    fn protocol_for(binding: &ModelBinding, default: SidecarProtocol) -> SidecarProtocol {
        binding.protocol.unwrap_or(default)
    }

    fn require_url<'a>(
        binding: &ModelBinding,
        stage: StageKind,
        url: Option<&'a str>,
    ) -> Result<&'a str, ModelError> {
        let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) else {
            return Err(ModelError::BackendUnavailable {
                backend: BackendKind::Sidecar,
                stage,
                id: binding.id.clone(),
                message: "sidecar stages require a service url in the pipeline configuration"
                    .into(),
            });
        };
        let parsed = reqwest::Url::parse(url).map_err(|error| ModelError::BackendUnavailable {
            backend: BackendKind::Sidecar,
            stage,
            id: binding.id.clone(),
            message: format!("invalid sidecar service url '{url}': {error}"),
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ModelError::BackendUnavailable {
                backend: BackendKind::Sidecar,
                stage,
                id: binding.id.clone(),
                message: format!("sidecar service url '{url}' must use http or https"),
            });
        }
        Ok(url)
    }
}

#[async_trait]
impl BackendFactory for SidecarBackendFactory {
    fn kind(&self) -> BackendKind {
        BackendKind::Sidecar
    }

    fn validate_stage(
        &self,
        binding: &ModelBinding,
        stage: StageKind,
        url: Option<&str>,
    ) -> Result<(), ModelError> {
        Self::require_url(binding, stage, url)?;
        match stage {
            StageKind::Asr => {
                let protocol =
                    Self::protocol_for(binding, SidecarProtocol::OnnxAsr);
                if matches!(protocol, SidecarProtocol::QwenChat | SidecarProtocol::OnnxAsr) {
                    Ok(())
                } else {
                    Err(ModelError::BackendUnavailable {
                        backend: BackendKind::Sidecar,
                        stage,
                        id: binding.id.clone(),
                        message: "protocol 'onnx_diarization' cannot serve the asr stage".into(),
                    })
                }
            }
            StageKind::Diarization => {
                let protocol =
                    Self::protocol_for(binding, SidecarProtocol::OnnxDiarization);
                if protocol == SidecarProtocol::OnnxDiarization {
                    Ok(())
                } else {
                    Err(ModelError::BackendUnavailable {
                        backend: BackendKind::Sidecar,
                        stage,
                        id: binding.id.clone(),
                        message: format!(
                            "protocol '{protocol}' cannot serve the diarization stage"
                        ),
                    })
                }
            }
            StageKind::Alignment => {
                let protocol = Self::protocol_for(binding, SidecarProtocol::QwenForcedAligner);
                if protocol == SidecarProtocol::QwenForcedAligner {
                    Ok(())
                } else {
                    Err(ModelError::BackendUnavailable {
                        backend: BackendKind::Sidecar,
                        stage: StageKind::Alignment,
                        id: binding.id.clone(),
                        message: format!(
                            "protocol '{protocol}' cannot serve the alignment stage"
                        ),
                    })
                }
            }
            other => Err(ModelError::BackendUnavailable {
                backend: BackendKind::Sidecar,
                stage: other,
                id: binding.id.clone(),
                message: "the sidecar backend currently supports only whole asr and diarization stages; use a combined diarization model or another backend for sub-stages".into(),
            }),
        }
    }

    async fn build_asr(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AsrStage>, ModelError> {
        let url = Self::require_url(&binding, StageKind::Asr, options.base_url.as_deref())?;
        let protocol = Self::protocol_for(&binding, SidecarProtocol::OnnxAsr);
        let inner: Box<dyn Transcriber> = match protocol {
            SidecarProtocol::QwenChat => {
                let client = PrimaryHttpTranscriber::new(url);
                let client = match &options.internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                Box::new(client)
            }
            SidecarProtocol::OnnxAsr => {
                let client = SecondaryHttpTranscriber::new(url);
                let client = match &options.internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                Box::new(client)
            }
            SidecarProtocol::OnnxDiarization | SidecarProtocol::QwenForcedAligner => {
                return Err(ModelError::BackendUnavailable {
                    backend: BackendKind::Sidecar,
                    stage: StageKind::Asr,
                    id: binding.id.clone(),
                    message: format!("protocol '{protocol}' cannot serve the asr stage"),
                });
            }
        };
        Ok(Box::new(BoundAsr::new(binding, inner)))
    }

    async fn build_aligner(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AlignerStage>, ModelError> {
        let url = Self::require_url(&binding, StageKind::Alignment, options.base_url.as_deref())?;
        let protocol = Self::protocol_for(&binding, SidecarProtocol::QwenForcedAligner);
        if protocol != SidecarProtocol::QwenForcedAligner {
            return Err(ModelError::BackendUnavailable {
                backend: BackendKind::Sidecar,
                stage: StageKind::Alignment,
                id: binding.id.clone(),
                message: format!("protocol '{protocol}' cannot serve the alignment stage"),
            });
        }
        let client = QwenForcedAlignerClient::new(url);
        let client = match &options.internal_token {
            Some(token) => client.with_token(token),
            None => client,
        };
        Ok(Box::new(BoundAligner::new(binding, Box::new(client))))
    }

    async fn build_diarization(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn DiarizationStage>, ModelError> {
        let url = Self::require_url(
            &binding,
            StageKind::Diarization,
            options.base_url.as_deref(),
        )?;
        let protocol = Self::protocol_for(&binding, SidecarProtocol::OnnxDiarization);
        if protocol != SidecarProtocol::OnnxDiarization {
            return Err(ModelError::BackendUnavailable {
                backend: BackendKind::Sidecar,
                stage: StageKind::Diarization,
                id: binding.id.clone(),
                message: format!("protocol '{protocol}' cannot serve the diarization stage"),
            });
        }
        let client = HttpDiarizer::new(url);
        let client = match &options.internal_token {
            Some(token) => client.with_token(token),
            None => client,
        };
        Ok(Box::new(BoundDiarizer::new(binding, Box::new(client))))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use async_trait::async_trait;
    use sap_domain::{Transcript, TranscriptStatus};

    use super::*;

    struct PanicOnce {
        panicked: AtomicBool,
    }

    #[async_trait]
    impl Transcriber for PanicOnce {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            if !self.panicked.swap(true, Ordering::SeqCst) {
                panic!("simulated model panic");
            }
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn fault_isolation_turns_model_panics_into_errors() {
        let isolated = FaultIsolatedTranscriber::new(
            Box::new(PanicOnce {
                panicked: AtomicBool::new(false),
            }),
            1,
            Duration::from_secs(1),
        );
        let audio = AudioInput {
            bytes: b"audio",
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        let error = isolated.transcribe(audio, &policy).await.unwrap_err();
        assert!(error.to_string().contains("panicked"), "{error}");
        // The caller's task and the limiter remain usable after a model panic.
        isolated.transcribe(audio, &policy).await.unwrap();
    }

    struct SlowTranscriber;

    #[async_trait]
    impl Transcriber for SlowTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn fault_isolation_bounds_concurrency_and_times_out_queued_calls() {
        let isolated = Arc::new(FaultIsolatedTranscriber::new(
            Box::new(SlowTranscriber),
            1,
            Duration::from_millis(20),
        ));
        let first = {
            let isolated = isolated.clone();
            tokio::spawn(async move {
                isolated
                    .transcribe(
                        AudioInput {
                            bytes: b"audio",
                            media_type: "audio/wav",
                        },
                        &TranscribePolicy::default(),
                    )
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        let error = isolated
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("concurrency limit"), "{error}");
        first.await.unwrap().unwrap();
    }
}
