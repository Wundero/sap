//! Reloadable runtime snapshots for the configured model pipeline.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use sap_processing::{
    AudioInput, BackendRegistry, BuiltPipeline, ModelCache, ModelError, ModelRegistry,
    TranscribeError, TranscribePolicy, Transcriber, ValidatedPipeline, prepare_pipeline_weights,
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
    registry: RwLock<ModelRegistry>,
    stamp: RwLock<String>,
    reload_lock: Mutex<()>,
    supports_source: AtomicBool,
}

impl ModelPipelineRuntime {
    /// Loads manifests, fetches and verifies weights, and builds the initial pipeline.
    pub async fn load(
        config: ModelPipelineConfig,
        internal_token: Option<String>,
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
        let supports_source = built.transcriber.supports_source();
        Ok(Self {
            config,
            cache,
            backends,
            internal_token,
            current: RwLock::new(Arc::new(built)),
            registry: RwLock::new(registry),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            supports_source: AtomicBool::new(supports_source),
        })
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
            let registry = {
                let current = self.registry.read().await;
                current.refresh(&self.config.manifests)?
            };
            let pipeline =
                ValidatedPipeline::from_spec(&self.config.spec, &registry, &self.backends)?;
            let built = build_snapshot_with_pipeline(
                &self.config,
                &pipeline,
                &self.cache,
                &self.backends,
                self.internal_token.as_deref(),
            )
            .await?;
            self.supports_source
                .store(built.transcriber.supports_source(), Ordering::Relaxed);
            *self.registry.write().await = registry;
            *self.current.write().await = Arc::new(built);
            Ok(())
        }
        .await;
        // Record the attempted stamp even on failure so an invalid edit is not
        // retried on every new session or job until the manifests change again.
        *self.stamp.write().await = stamp;
        result.map(|()| true)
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

/// Loads the configured pipeline, swallowing failures only in API-only processes.
///
/// Worker and combined API+worker processes fail fast so they cannot start with an
/// unusable worker transcriber. Public error strings keep the `model pipeline:` prefix.
pub async fn load_optional_runtime(
    config: Option<ModelPipelineConfig>,
    api: bool,
    worker: bool,
    internal_token: Option<String>,
) -> Result<Option<Arc<ModelPipelineRuntime>>, String> {
    let Some(config) = config else {
        return Ok(None);
    };
    match ModelPipelineRuntime::load(config, internal_token).await {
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
}

#[async_trait]
impl Transcriber for DynamicTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.runtime.current().await;
        pipeline.transcriber.transcribe(audio, policy).await
    }

    fn supports_source(&self) -> bool {
        self.runtime.supports_source.load(Ordering::Relaxed)
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        let pipeline = self.runtime.current().await;
        pipeline.transcriber.transcribe_source(url, policy).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::{
        CompliancePolicy, ModelError, PipelineSpec, S3WeightConfig, WeightSource,
    };
    use std::collections::BTreeMap;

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
        let cache = Arc::new(ModelCache::new(&config.cache_dir, source.clone()));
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
            registry: RwLock::new(registry),
            stamp: RwLock::new(stamp),
            reload_lock: Mutex::new(()),
            supports_source: AtomicBool::new(false),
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
        };
        std::fs::remove_file(&manifest_path).unwrap();

        assert!(
            load_optional_runtime(Some(config.clone()), true, false, None)
                .await
                .unwrap()
                .is_none()
        );
        for (api, worker) in [(false, true), (true, true)] {
            let error = load_optional_runtime(Some(config.clone()), api, worker, None)
                .await
                .err()
                .unwrap();
            assert!(error.starts_with("model pipeline:"), "{error}");
        }
        assert!(
            load_optional_runtime(None, true, true, None)
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}
