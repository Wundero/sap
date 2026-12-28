//! Optional iroh cluster startup, discovery, and load advertisement.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sap_cluster::{
    AdmissionPolicy, ClusterError, ClusterHandle, ClusterOptions, ClusterRelayMode, Hardware,
    LocalUpdate, ModelKey, ModelRequirements, NodeId, NodeLoad, PeerDiscovery, PeerSeed,
    StaticDiscovery, start_cluster,
};
use sap_processing::{
    AudioInput, TranscribeError, TranscribePolicy, Transcriber, ValidatedPipeline,
};

use crate::config::ClusterConfig;

/// DNS TXT platform discovery.
///
/// Each configured TXT record name resolves to one or more seed entries formatted as
/// `node_id` or `node_id@addr[,addr...]`, matching `SAP_CLUSTER_SEEDS` entries.
#[derive(Debug, Clone)]
pub struct DnsTxtDiscovery {
    names: Vec<String>,
}

impl DnsTxtDiscovery {
    /// Creates discovery for the configured DNS TXT record names.
    #[must_use]
    pub fn new(names: Vec<String>) -> Self {
        Self { names }
    }
}

#[async_trait]
impl PeerDiscovery for DnsTxtDiscovery {
    async fn discover(&self) -> Result<Vec<PeerSeed>, ClusterError> {
        if self.names.is_empty() {
            return Ok(Vec::new());
        }
        let resolver = hickory_resolver::TokioResolver::builder_tokio()
            .map_err(|error| ClusterError::Runtime(format!("DNS resolver setup failed: {error}")))?
            .build()
            .map_err(|error| {
                ClusterError::Runtime(format!("DNS resolver setup failed: {error}"))
            })?;
        let mut peers = Vec::new();
        for name in &self.names {
            let records = resolver.txt_lookup(name.trim()).await.map_err(|error| {
                ClusterError::Runtime(format!("DNS lookup {name} failed: {error}"))
            })?;
            for record in records.answers() {
                let hickory_resolver::proto::rr::RData::TXT(txt) = &record.data else {
                    continue;
                };
                let value: Vec<u8> = txt
                    .txt_data
                    .iter()
                    .flat_map(|part| part.iter().copied())
                    .collect();
                let text = String::from_utf8_lossy(&value);
                for entry in text
                    .split(',')
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                {
                    peers.push(PeerSeed::parse(entry, false)?);
                }
            }
        }
        Ok(peers)
    }
}

/// Starts the cluster runtime for this node from server configuration and pipeline bindings.
pub async fn start(
    config: &ClusterConfig,
    pipeline: Option<&ValidatedPipeline>,
) -> Result<ClusterHandle, ClusterError> {
    let allowed_peers = config
        .allowed_peers
        .iter()
        .map(|peer| NodeId::new(peer.trim()))
        .collect::<Result<Vec<_>, _>>()?;
    let admission = AdmissionPolicy::new(allowed_peers, config.secret.clone())?;
    let discovery: Arc<dyn PeerDiscovery> = if config.discovery_dns.is_empty() {
        Arc::new(StaticDiscovery::default())
    } else {
        Arc::new(DnsTxtDiscovery::new(config.discovery_dns.clone()))
    };
    let desired_models = pipeline.map(model_requirements).unwrap_or_default();
    let loaded_models = desired_models.keys().cloned().collect();
    let mut options = ClusterOptions::new(config.topic.clone(), admission, discovery);
    options.node_key = config.key.clone();
    options.seeds = config.seeds.clone();
    options.hardware = Hardware::detect();
    options.loaded_models = loaded_models;
    options.desired_models = desired_models;
    options.heartbeat_interval = Duration::from_millis(config.heartbeat_ms);
    options.discovery_interval = Duration::from_millis(config.discovery_interval_ms);
    options.peer_timeout = Duration::from_millis(config.peer_timeout_ms);
    options.relay_mode = if config.relay_disabled {
        ClusterRelayMode::Disabled
    } else {
        ClusterRelayMode::Default
    };
    options.bind_addr = config.bind;
    start_cluster(options).await
}

fn model_requirements(pipeline: &ValidatedPipeline) -> BTreeMap<ModelKey, ModelRequirements> {
    let mut requirements = BTreeMap::new();
    for binding in pipeline.model_bindings() {
        let key = ModelKey::new(binding.id.clone(), binding.version.clone());
        let memory_mb = binding
            .weights
            .size_bytes
            .map(|bytes| bytes.div_ceil(1024 * 1024).max(64))
            .unwrap_or(64);
        requirements.insert(
            key,
            ModelRequirements {
                memory_mb,
                gpu_memory_mb: 0,
            },
        );
    }
    requirements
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

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let _guard = self.enter();
        self.inner.transcribe_source(url, policy).await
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
                status: sap_domain::TranscriptStatus::Final,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                warnings: Vec::new(),
                skipped_speaker_ids: Vec::new(),
            })
        }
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
                memory_mb: 64,
                gpu_memory_mb: 0,
            })
        );
        assert_eq!(pipeline_models(&pipeline).len(), 1);
    }
}
