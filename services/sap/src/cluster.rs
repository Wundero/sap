//! Optional iroh cluster startup, discovery, and load advertisement.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sap_cluster::{
    AdmissionPolicy, ClusterError, ClusterHandle, ClusterOptions, ClusterRelayMode, Hardware,
    LocalUpdate, ModelHost, ModelKey, ModelPolicy, ModelRequirements, NodeId, NodeLoad,
    PeerDiscovery, StaticDiscovery, start_cluster,
};
use sap_processing::{
    AudioInput, BackendKind, ModelInfo, StageStore, TranscribeError, TranscribePolicy, Transcriber,
    TranscriptionOutput, ValidatedPipeline,
};

use crate::config::ClusterConfig;
pub use crate::forward::ForwardState;
use crate::model_pipeline::ModelPipelineRuntime;

/// Hickory-backed resolver for stable-name cluster discovery.
struct HickoryDiscoveryResolver {
    resolver: hickory_resolver::TokioResolver,
}

impl HickoryDiscoveryResolver {
    fn new() -> Result<Self, ClusterError> {
        let resolver = hickory_resolver::TokioResolver::builder_tokio()
            .map_err(|error| ClusterError::Runtime(format!("DNS resolver setup failed: {error}")))?
            .build()
            .map_err(|error| {
                ClusterError::Runtime(format!("DNS resolver setup failed: {error}"))
            })?;
        Ok(Self { resolver })
    }
}

#[async_trait]
impl sap_cluster::DiscoveryResolver for HickoryDiscoveryResolver {
    async fn txt(&self, name: &str) -> Result<Vec<String>, ClusterError> {
        let records = self
            .resolver
            .txt_lookup(name.trim())
            .await
            .map_err(|error| ClusterError::Runtime(format!("DNS TXT lookup failed: {error}")))?;
        Ok(records
            .answers()
            .iter()
            .filter_map(|record| {
                let hickory_resolver::proto::rr::RData::TXT(txt) = &record.data else {
                    return None;
                };
                let value: Vec<u8> = txt
                    .txt_data
                    .iter()
                    .flat_map(|part| part.iter().copied())
                    .collect();
                Some(String::from_utf8_lossy(&value).into_owned())
            })
            .collect())
    }

    async fn srv(&self, name: &str) -> Result<Vec<sap_cluster::ServiceTarget>, ClusterError> {
        let records = self
            .resolver
            .srv_lookup(name.trim())
            .await
            .map_err(|error| ClusterError::Runtime(format!("DNS SRV lookup failed: {error}")))?;
        Ok(records
            .answers()
            .iter()
            .filter_map(|record| {
                let hickory_resolver::proto::rr::RData::SRV(srv) = &record.data else {
                    return None;
                };
                Some(sap_cluster::ServiceTarget {
                    host: srv.target.to_string().trim_end_matches('.').to_owned(),
                    port: srv.port,
                })
            })
            .collect())
    }

    async fn addrs(&self, host: &str) -> Result<Vec<std::net::IpAddr>, ClusterError> {
        let lookup = self
            .resolver
            .lookup_ip(host.trim())
            .await
            .map_err(|error| {
                ClusterError::Runtime(format!("DNS address lookup failed: {error}"))
            })?;
        Ok(lookup.iter().collect())
    }
}

/// Starts the cluster runtime without a local model host or preloaded models.
pub async fn start(
    config: &ClusterConfig,
    pipeline: Option<&ValidatedPipeline>,
) -> Result<ClusterHandle, ClusterError> {
    start_with_host(config, pipeline, None, BTreeSet::new()).await
}

/// Starts the cluster runtime for this node with a local model loader and actual loaded set.
pub async fn start_with_host(
    config: &ClusterConfig,
    pipeline: Option<&ValidatedPipeline>,
    model_host: Option<Arc<dyn ModelHost>>,
    loaded_models: BTreeSet<ModelKey>,
) -> Result<ClusterHandle, ClusterError> {
    start_with_host_and_forward(
        config,
        pipeline,
        model_host,
        loaded_models,
        ForwardState::new(),
    )
    .await
}

/// Starts the cluster runtime wired for any-gateway WebSocket forwarding.
pub async fn start_with_host_and_forward(
    config: &ClusterConfig,
    pipeline: Option<&ValidatedPipeline>,
    model_host: Option<Arc<dyn ModelHost>>,
    loaded_models: BTreeSet<ModelKey>,
    forward_state: ForwardState,
) -> Result<ClusterHandle, ClusterError> {
    let allowed_peers = config
        .allowed_peers
        .iter()
        .map(|peer| {
            let node = NodeId::new(peer.trim())?;
            node.to_endpoint_id()?;
            Ok(node)
        })
        .collect::<Result<Vec<_>, ClusterError>>()?;
    let admission = AdmissionPolicy::new(allowed_peers, config.secret.clone())?;
    let discovery: Arc<dyn PeerDiscovery> = if config.discovery_dns.is_empty() {
        Arc::new(StaticDiscovery::default())
    } else {
        Arc::new(sap_cluster::DnsDiscovery::new(
            config.discovery_dns.clone(),
            Arc::new(HickoryDiscoveryResolver::new()?),
        ))
    };
    let mut desired_models = pipeline.map(model_requirements).unwrap_or_default();
    apply_model_copies(&mut desired_models, &config.model_copies)?;
    let mut options = ClusterOptions::new(config.topic.clone(), admission, discovery);
    options.node_key = config.key.clone();
    options.seeds = config.seeds.clone();
    options.hardware = Hardware::detect();
    options.loaded_models = loaded_models;
    options.desired_models = desired_models;
    options.zone = config.zone.clone();
    options.model_host = model_host;
    options.heartbeat_interval = Duration::from_millis(config.heartbeat_ms);
    options.discovery_interval = Duration::from_millis(config.discovery_interval_ms);
    options.peer_timeout = Duration::from_millis(config.peer_timeout_ms);
    options.relay_mode = if config.relay_disabled {
        ClusterRelayMode::Disabled
    } else {
        ClusterRelayMode::Default
    };
    options.bind_addr = config.bind;
    options.forward = Some(forward_state.runtime());
    start_cluster(options).await
}

/// Model host that loads and unloads per-model weight sets in the server runtime.
pub struct RuntimeModelHost {
    runtime: Arc<ModelPipelineRuntime>,
}

impl RuntimeModelHost {
    /// Creates a model host backed by the server model runtime.
    #[must_use]
    pub fn new(runtime: Arc<ModelPipelineRuntime>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl ModelHost for RuntimeModelHost {
    async fn load(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.runtime
            .load_model(model)
            .await
            .map_err(|error| ClusterError::Runtime(format!("load model {model}: {error}")))
    }

    async fn unload(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.runtime
            .unload_model(model)
            .await
            .map_err(|error| ClusterError::Runtime(format!("unload model {model}: {error}")))
    }
}

fn model_requirements(pipeline: &ValidatedPipeline) -> BTreeMap<ModelKey, ModelRequirements> {
    let mut requirements = BTreeMap::new();
    for binding in pipeline.model_bindings() {
        let key = ModelKey::new(binding.id.clone(), binding.version.clone());
        let weights_mb = binding
            .weights
            .size_bytes
            .map(|bytes| bytes.div_ceil(1024 * 1024).max(1))
            .unwrap_or(64);
        let memory_mb = binding
            .memory_mb
            .unwrap_or_else(|| weights_mb.saturating_mul(2).saturating_add(128));
        let inferred_gpu = if binding.backend == BackendKind::Native
            && std::env::var("SAP_CANDLE_DEVICE").is_ok_and(|device| {
                let device = device.trim().to_ascii_lowercase();
                device.starts_with("cuda") || device.starts_with("metal")
            }) {
            weights_mb
        } else {
            0
        };
        let gpu_memory_mb = binding.gpu_memory_mb.unwrap_or(inferred_gpu);
        requirements.insert(
            key,
            ModelRequirements {
                memory_mb,
                gpu_memory_mb,
                policy: ModelPolicy::default(),
            },
        );
    }
    requirements
}

fn apply_model_copies(
    desired_models: &mut BTreeMap<ModelKey, ModelRequirements>,
    model_copies: &BTreeMap<String, ModelPolicy>,
) -> Result<(), ClusterError> {
    for (name, policy) in model_copies {
        let matching: Vec<ModelKey> = desired_models
            .keys()
            .filter(|key| name == &format!("{}@{}", key.id, key.version) || name == &key.id)
            .cloned()
            .collect();
        if matching.is_empty() {
            return Err(ClusterError::InvalidConfig(format!(
                "cluster.model_copies references unknown model '{name}'"
            )));
        }
        for key in matching {
            if let Some(requirements) = desired_models.get_mut(&key) {
                requirements.policy = *policy;
            }
        }
    }
    Ok(())
}

/// Periodic reporter that advertises active model request load to the cluster.
pub fn spawn_load_reporter(handle: ClusterHandle, active: Arc<AtomicU32>) {
    tokio::spawn(async move {
        let mut last = u32::MAX;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let now = active.load(Ordering::Relaxed);
            if now == last {
                continue;
            }
            if handle
                .update_local(LocalUpdate {
                    load: Some(NodeLoad {
                        active_requests: now,
                        queued_requests: 0,
                    }),
                    ..LocalUpdate::default()
                })
                .await
                .is_err()
            {
                break;
            }
            last = now;
        }
    });
}

/// Periodically marks the local node draining while the GPU worker circuit is open.
pub fn spawn_gpu_health_reporter(handle: ClusterHandle, runtime: Arc<ModelPipelineRuntime>) {
    drop(spawn_gpu_health_reporter_with(
        handle,
        runtime,
        Duration::from_secs(1),
    ));
}

pub(crate) fn spawn_gpu_health_reporter_with(
    handle: ClusterHandle,
    source: Arc<dyn crate::health::GpuHealthSource>,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_unhealthy: Option<bool> = None;
        let mut tick = tokio::time::interval(interval.max(Duration::from_millis(1)));
        loop {
            tick.tick().await;
            let health = source.gpu_health_snapshot();
            let unhealthy = health.has_models() && !health.healthy;
            if last_unhealthy == Some(unhealthy) {
                continue;
            }
            last_unhealthy = Some(unhealthy);
            if let Err(error) = handle
                .update_local(LocalUpdate {
                    draining: Some(unhealthy),
                    ..LocalUpdate::default()
                })
                .await
            {
                tracing::warn!(%error, "failed to advertise GPU worker health");
                break;
            }
            if unhealthy {
                tracing::error!(
                    crashes = health.crashes_total,
                    "GPU worker unhealthy; node marked draining for cluster placement"
                );
            } else if health.has_models() {
                tracing::info!("GPU worker healthy; node available for cluster placement");
            }
        }
    })
}

/// Wraps a transcriber to count in-flight model requests for cluster load advertisements.
pub struct LoadTrackingTranscriber {
    inner: Arc<dyn Transcriber>,
    active: Arc<AtomicU32>,
}

impl LoadTrackingTranscriber {
    /// Wraps `inner` and increments `active` around each transcription call.
    #[must_use]
    pub fn new(inner: Arc<dyn Transcriber>, active: Arc<AtomicU32>) -> Self {
        Self { inner, active }
    }

    fn enter(&self) -> ActiveRequest {
        self.active.fetch_add(1, Ordering::Relaxed);
        ActiveRequest {
            active: self.active.clone(),
        }
    }
}

struct ActiveRequest {
    active: Arc<AtomicU32>,
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

struct TrackedStreamingSession {
    inner: Box<dyn sap_processing::StreamingSession>,
    _guard: ActiveRequest,
}

#[async_trait]
impl sap_processing::StreamingSession for TrackedStreamingSession {
    async fn push_pcm(
        &mut self,
        pcm: &[i16],
    ) -> Result<Vec<sap_processing::StreamEvent>, TranscribeError> {
        self.inner.push_pcm(pcm).await
    }

    async fn finish(&mut self) -> Result<Vec<sap_processing::StreamEvent>, TranscribeError> {
        self.inner.finish().await
    }

    fn last_first_text_ms(&self) -> Option<u64> {
        self.inner.last_first_text_ms()
    }
}

#[async_trait]
impl Transcriber for LoadTrackingTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let _guard = self.enter();
        self.inner.transcribe(audio, policy).await
    }

    async fn transcribe_batch(
        &self,
        clips: &[AudioInput<'_>],
        policy: &TranscribePolicy,
    ) -> Vec<Result<sap_domain::Transcript, TranscribeError>> {
        let _guard = self.enter();
        self.inner.transcribe_batch(clips, policy).await
    }
    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let _guard = self.enter();
        self.inner.transcribe_tracked(audio, policy, stages).await
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let _guard = self.enter();
        self.inner
            .transcribe_with_boundaries(audio, policy, stages, speaker_boundaries_ms)
            .await
    }

    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        let _guard = self.enter();
        self.inner.transcribe_output(audio, policy, stages).await
    }

    fn model_identity(&self) -> serde_json::Value {
        self.inner.model_identity()
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    fn supports_reader(&self) -> bool {
        self.inner.supports_reader()
    }

    async fn transcribe_reader(
        &self,
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        media_type: &str,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let _guard = self.enter();
        self.inner
            .transcribe_reader(reader, media_type, policy, stages)
            .await
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let _guard = self.enter();
        self.inner.transcribe_source(url, policy).await
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn sap_processing::StreamingSession>, TranscribeError> {
        let guard = self.enter();
        let inner = self.inner.open_stream(language).await?;
        Ok(Box::new(TrackedStreamingSession {
            inner,
            _guard: guard,
        }))
    }
}

/// Returns the distinct model keys in a pipeline for advertisement/testing.
pub fn pipeline_models(pipeline: &ValidatedPipeline) -> BTreeSet<ModelKey> {
    model_requirements(pipeline).into_keys().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    struct ObservedTranscriber {
        observed: Arc<AtomicU32>,
        active: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Transcriber for ObservedTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            self.observed
                .store(self.active.load(Ordering::Relaxed), Ordering::Relaxed);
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

    struct BatchForwardingProbe {
        tracked_calls: Arc<AtomicU32>,
        output_calls: Arc<AtomicU32>,
        batch_calls: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Transcriber for BatchForwardingProbe {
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
            assert!(stages.is_some(), "tracked stage store must be forwarded");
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
            assert!(stages.is_some(), "output stage store must be forwarded");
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
                embedding_model_id: Some("embedding-model".into()),
            })
        }

        fn models(&self) -> Vec<sap_processing::ModelInfo> {
            vec![sap_processing::ModelInfo::new("asr-model", "1")]
        }
    }

    struct DummyStages;

    #[async_trait]
    impl sap_processing::StageStore for DummyStages {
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
    async fn load_tracking_forwards_tracked_output_batch_embeddings_and_models() {
        let tracked_calls = Arc::new(AtomicU32::new(0));
        let output_calls = Arc::new(AtomicU32::new(0));
        let batch_calls = Arc::new(AtomicU32::new(0));
        let active = Arc::new(AtomicU32::new(0));
        let inner: Arc<dyn Transcriber> = Arc::new(BatchForwardingProbe {
            tracked_calls: tracked_calls.clone(),
            output_calls: output_calls.clone(),
            batch_calls: batch_calls.clone(),
        });
        let tracking = LoadTrackingTranscriber::new(inner, active.clone());
        let audio = AudioInput {
            bytes: b"audio",
            media_type: "audio/wav",
        };
        let stages = DummyStages;
        tracking
            .transcribe_tracked(audio, &TranscribePolicy::default(), Some(&stages))
            .await
            .unwrap();
        let output = tracking
            .transcribe_output(audio, &TranscribePolicy::default(), Some(&stages))
            .await
            .unwrap();
        assert_eq!(
            output.embedding_model_id.as_deref(),
            Some("embedding-model")
        );
        let batch = tracking
            .transcribe_batch(&[audio], &TranscribePolicy::default())
            .await;
        assert_eq!(batch.len(), 1);
        assert!(batch[0].is_ok());
        assert_eq!(
            tracking.models()[0].model,
            "asr-model",
            "wrapper must expose inner model metadata"
        );
        assert_eq!(tracked_calls.load(Ordering::SeqCst), 1);
        assert_eq!(output_calls.load(Ordering::SeqCst), 1);
        assert_eq!(batch_calls.load(Ordering::SeqCst), 1);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    struct GuardProbeSession;

    #[async_trait]
    impl sap_processing::StreamingSession for GuardProbeSession {
        async fn push_pcm(
            &mut self,
            _pcm: &[i16],
        ) -> Result<Vec<sap_processing::StreamEvent>, TranscribeError> {
            Ok(Vec::new())
        }

        async fn finish(&mut self) -> Result<Vec<sap_processing::StreamEvent>, TranscribeError> {
            Ok(Vec::new())
        }
    }

    struct GuardProbeTranscriber;

    #[async_trait]
    impl Transcriber for GuardProbeTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            Err(TranscribeError::new("unused"))
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        async fn open_stream(
            &self,
            _language: Option<&str>,
        ) -> Result<Box<dyn sap_processing::StreamingSession>, TranscribeError> {
            Ok(Box::new(GuardProbeSession))
        }
    }

    #[tokio::test]
    async fn load_tracking_counts_active_open_streams_until_dropped() {
        let active = Arc::new(AtomicU32::new(0));
        let inner: Arc<dyn Transcriber> = Arc::new(GuardProbeTranscriber);
        let tracking = LoadTrackingTranscriber::new(inner, active.clone());
        let session = tracking.open_stream(None).await.unwrap();
        assert_eq!(
            active.load(Ordering::Relaxed),
            1,
            "open live stream should hold an active request"
        );
        drop(session);
        assert_eq!(active.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn load_tracking_counts_requests_around_transcription() {
        let active = Arc::new(AtomicU32::new(0));
        let observed = Arc::new(AtomicU32::new(0));
        let inner: Arc<dyn Transcriber> = Arc::new(ObservedTranscriber {
            observed: observed.clone(),
            active: active.clone(),
        });
        let tracking = LoadTrackingTranscriber::new(inner, active.clone());
        tracking
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(observed.load(Ordering::Relaxed), 1);
        assert_eq!(active.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn pipeline_models_are_distinct_immutable_keys() {
        let pipeline: ValidatedPipeline = toml::from_str::<sap_processing::PipelineSpec>(
            "asr = [{ model = \"whisper\", url = \"http://sidecar:9000\" }]",
        )
        .map(|spec| {
            let registry = sap_processing::ModelRegistry::from_manifests(
                vec![
                    sap_processing::ModelManifest::parse(
                        r#"
schema = 1
id = "whisper"
version = "1.0.0"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "s3://models/whisper.tar"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
size_bytes = 1048576
"#,
                    )
                    .unwrap(),
                ],
                sap_processing::CompliancePolicy::default(),
            )
            .unwrap();
            let backends = sap_processing::BackendRegistry::with_sidecar();
            sap_processing::ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap()
        })
        .unwrap();
        let models = model_requirements(&pipeline);
        assert_eq!(
            models.get(&ModelKey::new("whisper", "1.0.0")),
            Some(&ModelRequirements {
                memory_mb: 130,
                gpu_memory_mb: 0,
                policy: ModelPolicy::default(),
            })
        );
        assert_eq!(pipeline_models(&pipeline).len(), 1);
    }

    #[test]
    fn model_requirements_use_explicit_runtime_and_gpu_limits() {
        let manifest = sap_processing::ModelManifest::parse(
            r#"
schema = 1
id = "whisper"
version = "1.0.0"
backend = "native"
architecture = "whisper"
memory_mb = 4096
gpu_memory_mb = 8192

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "s3://models/whisper.tar"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
size_bytes = 1048576
"#,
        )
        .unwrap();
        let registry = sap_processing::ModelRegistry::from_manifests(
            vec![manifest],
            sap_processing::CompliancePolicy::default(),
        )
        .unwrap();
        let spec: sap_processing::PipelineSpec =
            toml::from_str("asr = [{ model = \"whisper\" }]").unwrap();
        let pipeline = sap_processing::ValidatedPipeline::from_spec(
            &spec,
            &registry,
            &crate::backends::registry(),
        )
        .unwrap();
        assert_eq!(
            model_requirements(&pipeline).get(&ModelKey::new("whisper", "1.0.0")),
            Some(&ModelRequirements {
                memory_mb: 4096,
                gpu_memory_mb: 8192,
                policy: ModelPolicy::default(),
            })
        );
    }

    #[test]
    fn model_copy_policies_apply_by_exact_key_or_model_id() {
        let asr = ModelKey::new("asr", "1");
        let live = ModelKey::new("live", "2");
        let mut desired = BTreeMap::from([
            (
                asr.clone(),
                ModelRequirements {
                    memory_mb: 512,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::default(),
                },
            ),
            (
                live.clone(),
                ModelRequirements {
                    memory_mb: 512,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::default(),
                },
            ),
        ]);
        let copies = BTreeMap::from([
            ("asr@1".to_owned(), ModelPolicy::fixed(2)),
            ("live".to_owned(), ModelPolicy::all_capable()),
        ]);
        apply_model_copies(&mut desired, &copies).unwrap();
        assert_eq!(desired[&asr].policy, ModelPolicy::fixed(2));
        assert_eq!(desired[&live].policy, ModelPolicy::all_capable());

        let unknown = BTreeMap::from([("missing".to_owned(), ModelPolicy::fixed(2))]);
        let error = apply_model_copies(&mut desired, &unknown).unwrap_err();
        assert!(error.to_string().contains("unknown model"));
    }
    struct ForwardingProbe {
        calls: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl ForwardingProbe {
        fn record(&self, name: &'static str) {
            self.calls.lock().unwrap().push(name);
        }

        fn transcript(&self) -> sap_domain::Transcript {
            sap_domain::Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: sap_domain::TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            }
        }
    }

    #[async_trait]
    impl Transcriber for ForwardingProbe {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            self.record("transcribe");
            Ok(self.transcript())
        }

        async fn transcribe_tracked(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
            _stages: Option<&dyn StageStore>,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            self.record("transcribe_tracked");
            Ok(self.transcript())
        }

        async fn transcribe_with_boundaries(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
            _stages: Option<&dyn StageStore>,
            _speaker_boundaries_ms: &[u64],
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            self.record("transcribe_with_boundaries");
            Ok(self.transcript())
        }

        async fn transcribe_output(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
            _stages: Option<&dyn StageStore>,
        ) -> Result<TranscriptionOutput, TranscribeError> {
            self.record("transcribe_output");
            Ok(TranscriptionOutput {
                transcript: self.transcript(),
                speaker_embeddings: Vec::new(),
                embedding_model_id: None,
            })
        }

        fn model_identity(&self) -> serde_json::Value {
            self.record("model_identity");
            serde_json::json!({"kind": "probe"})
        }

        fn supports_source(&self) -> bool {
            self.record("supports_source");
            true
        }

        fn models(&self) -> Vec<ModelInfo> {
            self.record("models");
            vec![ModelInfo::new("probe", "1")]
        }

        fn supported_languages(&self) -> Option<&'static [&'static str]> {
            self.record("supported_languages");
            Some(&["en"])
        }

        async fn transcribe_source(
            &self,
            _url: &str,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            self.record("transcribe_source");
            Ok(self.transcript())
        }

        fn supports_streaming(&self) -> bool {
            self.record("supports_streaming");
            true
        }

        async fn open_stream(
            &self,
            _language: Option<&str>,
        ) -> Result<Box<dyn sap_processing::StreamingSession>, TranscribeError> {
            self.record("open_stream");
            Err(TranscribeError::new("probe stream error"))
        }
    }

    #[tokio::test]
    async fn load_tracking_forwards_every_transcriber_method() {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let active = Arc::new(AtomicU32::new(0));
        let tracking = LoadTrackingTranscriber::new(
            Arc::new(ForwardingProbe {
                calls: calls.clone(),
            }),
            active.clone(),
        );
        let audio = AudioInput {
            bytes: b"audio",
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        tracking.transcribe(audio, &policy).await.unwrap();
        tracking
            .transcribe_tracked(audio, &policy, None)
            .await
            .unwrap();
        tracking
            .transcribe_with_boundaries(audio, &policy, None, &[500])
            .await
            .unwrap();
        tracking
            .transcribe_output(audio, &policy, None)
            .await
            .unwrap();
        assert_eq!(
            tracking.model_identity(),
            serde_json::json!({"kind": "probe"})
        );
        assert_eq!(tracking.models(), vec![ModelInfo::new("probe", "1")]);
        assert_eq!(tracking.supported_languages(), Some(&["en"][..]));
        assert!(tracking.supports_source());
        tracking
            .transcribe_source("https://example.test/a", &policy)
            .await
            .unwrap();
        assert!(tracking.supports_streaming());
        let error = match tracking.open_stream(Some("en")).await {
            Ok(_) => panic!("probe stream must fail"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), "probe stream error");
        let recorded = calls.lock().unwrap().clone();
        for method in [
            "transcribe",
            "transcribe_tracked",
            "transcribe_with_boundaries",
            "transcribe_output",
            "model_identity",
            "supports_source",
            "models",
            "supported_languages",
            "transcribe_source",
            "supports_streaming",
            "open_stream",
        ] {
            assert!(recorded.contains(&method), "missing forward for {method}");
        }
        assert_eq!(active.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn gpu_health_reporter_marks_node_draining_and_recovers() {
        use std::collections::BTreeMap;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ToggleHealth {
            unhealthy: AtomicBool,
        }

        impl crate::health::GpuHealthSource for ToggleHealth {
            fn gpu_health_snapshot(&self) -> sap_gpu_worker::GpuHealthSnapshot {
                let loaded = !self.unhealthy.load(Ordering::SeqCst);
                sap_gpu_worker::GpuHealthSnapshot {
                    healthy: loaded,
                    crashes_total: u64::from(!loaded),
                    restarts_total: 0,
                    last_restart_seconds: None,
                    consecutive_crashes: u32::from(!loaded),
                    requests_total: 0,
                    failures_total: 0,
                    batch_requests_total: 0,
                    clips_total: 0,
                    max_batch_clips: 0,
                    last_error: None,
                    models: BTreeMap::from([(
                        "asr".to_owned(),
                        sap_gpu_worker::ModelHealth {
                            id: "asr".into(),
                            version: "1.0.0".into(),
                            precision: "q4_k_m".into(),
                            backend: "fake".into(),
                            gpu_memory_mb: Some(1024),
                            loaded,
                            last_error: None,
                        },
                    )]),
                }
            }
        }

        let config = ClusterConfig {
            topic: "gpu-health-test".into(),
            seeds: Vec::new(),
            discovery_dns: Vec::new(),
            allowed_peers: Vec::new(),
            secret: Some("test-secret".into()),
            key: None,
            relay_disabled: true,
            bind: Some("127.0.0.1:0".parse().unwrap()),
            heartbeat_ms: 100,
            discovery_interval_ms: 60_000,
            peer_timeout_ms: 5_000,
            zone: None,
            model_copies: BTreeMap::new(),
        };
        let handle = start(&config, None).await.unwrap();
        let source = Arc::new(ToggleHealth {
            unhealthy: AtomicBool::new(true),
        });
        let reporter = spawn_gpu_health_reporter_with(
            handle.clone(),
            source.clone(),
            Duration::from_millis(20),
        );
        let mut draining = false;
        for _ in 0..100 {
            if handle.state().local_advertisement().draining {
                draining = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            draining,
            "open GPU circuit should mark cluster node draining"
        );

        source.unhealthy.store(false, Ordering::SeqCst);
        let mut recovered = false;
        for _ in 0..100 {
            if !handle.state().local_advertisement().draining {
                recovered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(recovered, "healthy GPU circuit should clear draining");
        reporter.abort();
        handle.shutdown().await.unwrap();
    }
}
