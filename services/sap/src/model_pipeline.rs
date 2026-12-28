//! Reloadable runtime snapshots for the configured model pipeline.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use sap_processing::{
    AudioInput, BackendRegistry, BuiltPipeline, ComplianceRequirements, DeploymentCompliance,
    ModelCache, ModelError, ModelRegistry, TranscribeError, TranscribePolicy, Transcriber,
    ValidatedPipeline, prepare_pipeline_weights,
};
use tokio::sync::{Mutex, RwLock};

use crate::config::ModelPipelineConfig;
use crate::upload::sha256_hex;

/// Holds the active immutable pipeline snapshot and observes manifest changes.
///
/// Reloading validates the new manifests and builds a new snapshot. Existing
/// sessions keep the snapshot they captured, so a manifest change only affects
/// sessions started afterwards.
pub struct ModelPipelineRuntime {
    config: ModelPipelineConfig,
    cache: Arc<ModelCache>,
    backends: Arc<BackendRegistry>,
    internal_token: Option<String>,
    current: RwLock<Arc<BuiltPipeline>>,
    permitted: RwLock<HashMap<ComplianceRequirements, Arc<BuiltPipeline>>>,
    registry: RwLock<ModelRegistry>,
    stamp: RwLock<String>,
    reload_lock: Mutex<()>,
    compliance: DeploymentCompliance,
}

impl ModelPipelineRuntime {
    /// Loads manifests, fetches and verifies weights, and builds the initial pipeline.
    pub async fn load(
        config: ModelPipelineConfig,
        internal_token: Option<String>,
        compliance: DeploymentCompliance,
    ) -> Result<Self, ModelError> {
        let cache = Arc::new(ModelCache::from_s3(&config.cache_dir, &config.s3)?);
        let backends = Arc::new(crate::backends::registry());
        let registry = ModelRegistry::load_paths(&config.manifests, config.compliance)?;
        let pipeline = ValidatedPipeline::from_spec(&config.spec, &registry, &backends)?;
        let built = build_snapshot_with_pipeline(
            &config,
            &pipeline,
            &cache,
            &backends,
            internal_token.as_deref(),
        )
        .await?;
        let stamp = manifest_stamp(&config.manifests)?;
        Ok(Self {
            config,
            cache,
            backends,
            internal_token,
            current: RwLock::new(Arc::new(built)),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance,
        })
    }

    /// Returns the deployment default compliance requirements.
    #[must_use]
    pub const fn default_requirements(&self) -> ComplianceRequirements {
        self.compliance.default_requirements()
    }

    /// Returns the configured worker window bound in milliseconds.
    #[must_use]
    pub const fn window_ms(&self) -> u64 {
        self.config.window_ms
    }

    /// Returns the current snapshot, reloading it first when manifests changed.
    ///
    /// An invalid update is logged and ignored so a bad file edit cannot break
    /// running or newly created sessions on this node.
    pub async fn current(&self) -> Arc<BuiltPipeline> {
        if let Err(error) = self.refresh_if_changed().await {
            tracing::warn!(%error, "model pipeline reload failed; keeping the previous snapshot");
        }
        self.current.read().await.clone()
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
        if let Err(error) = self.refresh_if_changed().await {
            tracing::warn!(%error, "model pipeline reload failed; keeping the previous snapshot");
        }
        let current = self.current.read().await.clone();
        let permitted = current.bindings.permit(requirements)?;
        if permitted == current.bindings {
            return Ok(current);
        }
        if let Some(cached) = self.permitted.read().await.get(requirements).cloned() {
            return Ok(cached);
        }
        let built = Arc::new(
            build_snapshot_with_pipeline(
                &self.config,
                &permitted,
                &self.cache,
                &self.backends,
                self.internal_token.as_deref(),
            )
            .await?,
        );
        self.permitted
            .write()
            .await
            .insert(*requirements, built.clone());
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
        let registry = {
            let current = self.registry.read().await;
            current.refresh(&self.config.manifests)?
        };
        let pipeline = ValidatedPipeline::from_spec(&self.config.spec, &registry, &self.backends)?;
        let built = build_snapshot_with_pipeline(
            &self.config,
            &pipeline,
            &self.cache,
            &self.backends,
            self.internal_token.as_deref(),
        )
        .await?;
        let previous = self.current.read().await.clone();
        self.retire_removed_weights(&previous.bindings, &built.bindings)
            .await;
        *self.registry.write().await = registry;
        *self.current.write().await = Arc::new(built);
        *self.permitted.write().await = HashMap::new();
        *self.stamp.write().await = stamp;
        Ok(true)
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

    /// Prunes cached weights retired longer ago than `retention`.
    pub async fn prune_retired_weights(
        &self,
        retention: std::time::Duration,
    ) -> Result<usize, ModelError> {
        let bindings: Vec<_> = self
            .current
            .read()
            .await
            .bindings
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
pub async fn run_weight_retention(runtime: Arc<ModelPipelineRuntime>, retention_seconds: u64) {
    if retention_seconds == 0 {
        return;
    }
    let retention = std::time::Duration::from_secs(retention_seconds);
    loop {
        match runtime.prune_retired_weights(retention).await {
            Ok(deleted) if deleted > 0 => {
                tracing::info!(deleted, "pruned retired model weights past audit retention");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "model weight retention failed"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    }
}

async fn build_snapshot_with_pipeline(
    config: &ModelPipelineConfig,
    pipeline: &ValidatedPipeline,
    cache: &ModelCache,
    backends: &BackendRegistry,
    internal_token: Option<&str>,
) -> Result<BuiltPipeline, ModelError> {
    let weights = prepare_pipeline_weights(pipeline, cache).await?;
    pipeline
        .build_with_weights(backends, internal_token, config.window_ms, &weights)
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
}

#[async_trait]
impl Transcriber for DynamicTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let requirements = policy
            .compliance
            .unwrap_or_else(|| self.runtime.default_requirements());
        let pipeline = self
            .runtime
            .pipeline_for(&requirements)
            .await
            .map_err(|error| TranscribeError::new(format!("compliance policy: {error}")))?;
        pipeline.transcriber.transcribe(audio, policy).await
    }

    fn supports_source(&self) -> bool {
        false
    }
}

/// Spawns selected shadow model transcriptions without touching primary output.
///
/// The task is detached, errors are only logged, and the primary transcript is
/// already committed before this is called. Returns the number of selected
/// shadow models.
pub fn spawn_shadow_evaluation(
    pipeline: Arc<BuiltPipeline>,
    session_key: String,
    audio: Vec<u8>,
    media_type: String,
    policy: TranscribePolicy,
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
                async move {
                    let started = std::time::Instant::now();
                    match transcriber
                        .transcribe(
                            AudioInput {
                                bytes: audio,
                                media_type,
                            },
                            policy,
                        )
                        .await
                    {
                        Ok(transcript) => tracing::info!(
                            model_id = %id,
                            model_version = %version,
                            model_checksum = %checksum,
                            session = %session_key,
                            utterances = transcript.utterances.len(),
                            latency_ms = started.elapsed().as_millis(),
                            "shadow evaluation completed"
                        ),
                        Err(error) => tracing::warn!(
                            model_id = %id,
                            model_version = %version,
                            session = %session_key,
                            %error,
                            "shadow evaluation failed"
                        ),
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
        ComplianceLevel, CompliancePolicy, ComplianceRequirements, ModelError, PipelineSpec,
        S3WeightConfig, TranscribePolicy, WeightSource, pcm16k_to_wav,
    };
    use std::collections::BTreeMap;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn speech_wav() -> Vec<u8> {
        let samples: Vec<i16> = (0..16_000_usize)
            .map(|sample| {
                let t = sample as f32 / 16_000.0;
                let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
                let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let signal = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                    + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
                (signal * envelope * 0.6 * f32::from(i16::MAX)) as i16
            })
            .collect();
        pcm16k_to_wav(&samples).unwrap()
    }

    struct StaticSource {
        objects: BTreeMap<String, Vec<u8>>,
    }

    #[async_trait]
    impl WeightSource for StaticSource {
        async fn open(
            &self,
            uri: &str,
        ) -> Result<Box<dyn tokio::io::AsyncRead + Unpin + Send>, ModelError> {
            let bytes = self
                .objects
                .get(uri)
                .cloned()
                .ok_or_else(|| ModelError::WeightSource(format!("missing fixture {uri}")))?;
            Ok(Box::new(std::io::Cursor::new(bytes)))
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
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = ModelPipelineRuntime {
            config,
            cache,
            backends,
            internal_token: None,
            current: RwLock::new(Arc::new(built)),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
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
        let _ = std::fs::remove_dir_all(directory);
    }
    #[tokio::test]
    async fn shadow_evaluation_runs_selected_share_without_changing_primary_output() {
        let primary = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "primary output",
                "tokens": []
            })))
            .expect(1)
            .mount(&primary)
            .await;
        let shadow = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "shadow output",
                "tokens": []
            })))
            .mount(&shadow)
            .await;

        let directory =
            std::env::temp_dir().join(format!("sap-shadow-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let asr_path = directory.join("asr.toml");
        let shadow_path = directory.join("shadow.toml");
        let asr_bytes = b"asr weights".to_vec();
        let shadow_bytes = b"shadow weights".to_vec();
        let asr_uri = "s3://models/asr/v1.bin";
        let shadow_uri = "s3://models/shadow/v1.bin";
        std::fs::write(
            &asr_path,
            manifest_toml_for("asr", "private", true, false, asr_uri, &sha256(&asr_bytes)),
        )
        .unwrap();
        std::fs::write(
            &shadow_path,
            manifest_toml_for(
                "shadow-asr",
                "private",
                true,
                false,
                shadow_uri,
                &sha256(&shadow_bytes),
            ),
        )
        .unwrap();
        let manifests = vec![asr_path, shadow_path];
        let source = Arc::new(StaticSource {
            objects: BTreeMap::from([
                (asr_uri.to_owned(), asr_bytes),
                (shadow_uri.to_owned(), shadow_bytes),
            ]),
        });
        let spec: PipelineSpec = toml::from_str(&format!(
            "asr = [{{ model = \"asr\", url = \"{}\" }}]\n\
             shadow = [\
                {{ model = \"shadow-asr\", url = \"{}\", share = 1.0 }},\
                {{ model = \"shadow-asr\", url = \"{}\", share = 0.0 }}\
             ]",
            primary.uri(),
            shadow.uri(),
            shadow.uri(),
        ))
        .unwrap();
        let registry = ModelRegistry::load_paths(&manifests, CompliancePolicy::default()).unwrap();
        let backends = Arc::new(BackendRegistry::with_sidecar());
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let config = ModelPipelineConfig {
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
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = Arc::new(ModelPipelineRuntime {
            config,
            cache,
            backends,
            internal_token: None,
            current: RwLock::new(Arc::new(built)),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
        });
        let wav = speech_wav();
        let transcript = DynamicTranscriber::new(runtime.clone())
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(transcript.utterances[0].text, "primary output");
        let built = runtime
            .pipeline_for(&runtime.default_requirements())
            .await
            .unwrap();
        assert_eq!(built.shadow_for_session("session-1").len(), 1);
        let selected = spawn_shadow_evaluation(
            built,
            "session-1".into(),
            wav,
            "audio/wav".into(),
            TranscribePolicy::default(),
        );
        assert_eq!(selected, 1);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while shadow.received_requests().await.unwrap().is_empty()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(shadow.received_requests().await.unwrap().len(), 1);
        assert_eq!(primary.received_requests().await.unwrap().len(), 1);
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
        };
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source));
        let built = build_snapshot_with_pipeline(&config, &pipeline, &cache, &backends, None)
            .await
            .unwrap();
        let stamp = manifest_stamp(&config.manifests).unwrap();
        let runtime = Arc::new(ModelPipelineRuntime {
            config,
            cache,
            backends,
            internal_token: None,
            current: RwLock::new(Arc::new(built)),
            permitted: RwLock::new(HashMap::new()),
            registry: RwLock::new(registry),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            compliance: DeploymentCompliance::default(),
        });
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let selected = runtime.pipeline_for(&requirements).await.unwrap();
        assert_eq!(selected.bindings.asr.len(), 1);
        assert_eq!(selected.bindings.asr[0].model.id, "private-asr");

        let transcriber = super::DynamicTranscriber::new(runtime);
        let wav = speech_wav();
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    compliance: Some(requirements),
                    ..TranscribePolicy::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(transcript.utterances[0].text, "private ok");
        assert_eq!(private_mock.received_requests().await.unwrap().len(), 1);
        assert!(
            third_party.received_requests().await.unwrap().is_empty(),
            "a private session must never reach a third-party backend"
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}
