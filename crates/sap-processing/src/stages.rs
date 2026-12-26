//! Stage contracts and backend adapters shared by native, ONNX, sidecar, and vendor runtimes.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;

use crate::registry::{BackendKind, ModelBinding, ModelError, SidecarProtocol, StageKind};
use crate::{
    AudioInput, DiarizationTurn, Diarizer, HttpDiarizer, PrimaryHttpTranscriber,
    SecondaryHttpTranscriber, TranscribeError, TranscribePolicy, Transcriber,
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
        self.inner.transcribe(audio, policy).await
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        self.inner.transcribe_source(url, policy).await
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
            SidecarProtocol::OnnxDiarization => {
                return Err(ModelError::BackendUnavailable {
                    backend: BackendKind::Sidecar,
                    stage: StageKind::Asr,
                    id: binding.id.clone(),
                    message: "protocol 'onnx_diarization' cannot serve the asr stage".into(),
                });
            }
        };
        Ok(Box::new(BoundAsr::new(binding, inner)))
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
