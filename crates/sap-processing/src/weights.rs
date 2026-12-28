//! Direct S3 weight fetching, local caching, and checksum enforcement.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sap_audio_store::{AudioStore as _, S3AudioStore, S3Credentials};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::registry::{ModelBinding, ModelError, is_safe_component, parse_s3_uri};

/// Configuration for the S3-compatible bucket that stores model weights.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3WeightConfig {
    /// S3-compatible endpoint including scheme.
    pub endpoint: String,
    /// Bucket that holds weight objects.
    pub bucket: String,
    /// Signing region.
    pub region: String,
    /// Static access key id.
    pub access_key_id: String,
    /// Static secret access key.
    pub secret_access_key: String,
    /// Optional temporary credential session token.
    #[serde(default)]
    pub session_token: Option<String>,
}

impl fmt::Debug for S3WeightConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3WeightConfig")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// A source that can open a streaming reader for a weight URI.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait WeightSource: Send + Sync {
    /// Opens a streaming reader for the immutable weight object at `uri`.
    async fn open(&self, uri: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, ModelError>;
}

/// S3-compatible weight source backed by the shared object-store implementation.
#[derive(Clone)]
pub struct S3WeightSource {
    store: S3AudioStore,
    bucket: String,
}

impl S3WeightSource {
    /// Builds a weight source from explicit S3 configuration.
    pub fn new(config: &S3WeightConfig) -> Result<Self, ModelError> {
        let mut credentials = S3Credentials::new(
            config.access_key_id.clone(),
            config.secret_access_key.clone(),
        );
        if let Some(token) = &config.session_token {
            credentials = credentials.with_session_token(token.clone());
        }
        let store = S3AudioStore::new(
            config.endpoint.clone(),
            config.bucket.clone(),
            config.region.clone(),
            credentials,
        )
        .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        Ok(Self {
            store,
            bucket: config.bucket.clone(),
        })
    }
}

#[async_trait]
impl WeightSource for S3WeightSource {
    async fn open(&self, uri: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, ModelError> {
        let (bucket, key) = parse_s3_uri(uri).map_err(ModelError::WeightSource)?;
        if bucket != self.bucket {
            return Err(ModelError::WeightSource(format!(
                "weight URI '{uri}' references bucket '{bucket}' but the configured model weight bucket is '{}'",
                self.bucket
            )));
        }
        self.store
            .get(key)
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))
    }
}

/// Verified local cache for immutable model weights.
pub struct ModelCache {
    root: PathBuf,
    source: Arc<dyn WeightSource>,
    lock: tokio::sync::Mutex<()>,
}

impl ModelCache {
    /// Creates a cache rooted at `root` backed by `source`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, source: Arc<dyn WeightSource>) -> Self {
        Self {
            root: root.into(),
            source,
            lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Creates a cache backed by an S3 bucket.
    pub fn from_s3(root: impl Into<PathBuf>, config: &S3WeightConfig) -> Result<Self, ModelError> {
        let source: Arc<dyn WeightSource> = Arc::new(S3WeightSource::new(config)?);
        Ok(Self::new(root, source))
    }

    /// Returns the cache root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the cached path for a model binding without touching the network.
    pub fn cached_path(&self, binding: &ModelBinding) -> Result<PathBuf, ModelError> {
        if !is_safe_component(&binding.id)
            || !is_safe_component(&binding.version)
            || !is_safe_component(&binding.weights.filename())
        {
            return Err(ModelError::WeightSource(format!(
                "model '{}' version '{}' has an unsafe cache path component",
                binding.id, binding.version
            )));
        }
        let checksum = binding.checksum.to_ascii_lowercase();
        if !is_sha256(&checksum) {
            return Err(ModelError::WeightSource(format!(
                "model '{}' version '{}' has an invalid checksum",
                binding.id, binding.version
            )));
        }
        Ok(self
            .root
            .join(&binding.id)
            .join(&binding.version)
            .join(checksum)
            .join(binding.weights.filename()))
    }

    /// Fetches, verifies, caches, and returns the local weight path for `binding`.
    pub async fn ensure_cached(&self, binding: &ModelBinding) -> Result<PathBuf, ModelError> {
        let destination = self.cached_path(binding)?;
        let marker = marker_path(&destination, binding);
        if cache_hit(&destination, &marker, binding).await {
            self.clear_retired(binding).await?;
            return Ok(destination);
        }
        let _guard = self.lock.lock().await;
        if cache_hit(&destination, &marker, binding).await {
            self.clear_retired(binding).await?;
            return Ok(destination);
        }
        self.download(binding, &destination, &marker).await?;
        self.clear_retired(binding).await?;
        Ok(destination)
    }

    /// Marks cached weights as retired at `retired_at_unix_secs`.
    ///
    /// Retired weights stay on disk until audit retention expires. Returns
    /// whether a cached weight file existed to mark.
    pub async fn mark_retired(
        &self,
        binding: &ModelBinding,
        retired_at_unix_secs: u64,
    ) -> Result<bool, ModelError> {
        let destination = self.cached_path(binding)?;
        if !tokio::fs::metadata(&destination)
            .await
            .is_ok_and(|meta| meta.is_file())
        {
            return Ok(false);
        }
        let marker = retired_marker(&destination)?;
        tokio::fs::write(&marker, retired_at_unix_secs.to_string())
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        Ok(true)
    }

    /// Clears a retirement marker when a version becomes active again.
    pub async fn clear_retired(&self, binding: &ModelBinding) -> Result<(), ModelError> {
        let destination = self.cached_path(binding)?;
        let marker = retired_marker(&destination)?;
        match tokio::fs::remove_file(&marker).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ModelError::WeightSource(error.to_string())),
        }
    }

    /// Deletes retired weight directories older than `retention` that are not active.
    ///
    /// Active bindings are never touched. Returns the number of cached weight
    /// directories removed.
    pub async fn prune_retired(
        &self,
        retention: std::time::Duration,
        active: &[ModelBinding],
        now_unix_secs: u64,
    ) -> Result<usize, ModelError> {
        let active: std::collections::BTreeSet<(String, String, String)> = active
            .iter()
            .map(|binding| {
                (
                    binding.id.clone(),
                    binding.version.clone(),
                    binding.checksum.to_ascii_lowercase(),
                )
            })
            .collect();
        let root = self.root.clone();
        let retention_secs = retention.as_secs();
        tokio::task::spawn_blocking(move || {
            prune_retired_sync(&root, &active, retention_secs, now_unix_secs)
        })
        .await
        .map_err(|error| ModelError::WeightSource(error.to_string()))?
    }

    async fn download(
        &self,
        binding: &ModelBinding,
        destination: &Path,
        marker: &Path,
    ) -> Result<(), ModelError> {
        let directory = destination
            .parent()
            .ok_or_else(|| ModelError::WeightSource("cache path has no parent".into()))?;
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        let temporary = directory.join(format!(".download-{}", uuid::Uuid::now_v7().simple()));
        let result = self
            .download_to(binding, &temporary, destination, marker)
            .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&temporary).await;
        }
        result
    }

    async fn download_to(
        &self,
        binding: &ModelBinding,
        temporary: &Path,
        destination: &Path,
        marker: &Path,
    ) -> Result<(), ModelError> {
        let mut reader = self
            .source
            .open(&binding.weights.uri)
            .await
            .map_err(|error| ModelError::WeightFetch {
                id: binding.id.clone(),
                version: binding.version.clone(),
                uri: binding.weights.uri.clone(),
                message: error.to_string(),
            })?;
        let mut output = tokio::fs::File::create(temporary)
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .await
                .map_err(|error| ModelError::WeightFetch {
                    id: binding.id.clone(),
                    version: binding.version.clone(),
                    uri: binding.weights.uri.clone(),
                    message: error.to_string(),
                })?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if let Some(expected) = binding.weights.size_bytes
                && size > expected
            {
                return Err(ModelError::SizeMismatch {
                    id: binding.id.clone(),
                    version: binding.version.clone(),
                    expected,
                    actual: size,
                });
            }
            hasher.update(&buffer[..read]);
            output
                .write_all(&buffer[..read])
                .await
                .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        }
        output
            .flush()
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        drop(output);
        let actual = hex_digest(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(&binding.checksum) {
            return Err(ModelError::ChecksumMismatch {
                id: binding.id.clone(),
                version: binding.version.clone(),
                expected: binding.checksum.clone(),
                actual,
            });
        }
        if let Some(expected) = binding.weights.size_bytes
            && size != expected
        {
            return Err(ModelError::SizeMismatch {
                id: binding.id.clone(),
                version: binding.version.clone(),
                expected,
                actual: size,
            });
        }
        tokio::fs::rename(temporary, destination)
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        tokio::fs::write(marker, binding.checksum.to_ascii_lowercase())
            .await
            .map_err(|error| ModelError::WeightSource(error.to_string()))?;
        Ok(())
    }
}

fn retired_marker(destination: &Path) -> Result<PathBuf, ModelError> {
    let directory = destination
        .parent()
        .ok_or_else(|| ModelError::WeightSource("cache path has no directory".into()))?;
    Ok(directory.join(".retired_at"))
}

fn prune_retired_sync(
    root: &Path,
    active: &std::collections::BTreeSet<(String, String, String)>,
    retention_secs: u64,
    now_unix_secs: u64,
) -> Result<usize, ModelError> {
    if !root.exists() {
        return Ok(0);
    }
    let mut removed = 0_usize;
    let read_dir = |path: &Path| -> Result<Vec<std::fs::DirEntry>, ModelError> {
        std::fs::read_dir(path)
            .map_err(|error| ModelError::WeightSource(error.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ModelError::WeightSource(error.to_string()))
    };
    for model_dir in read_dir(root)? {
        if !model_dir.path().is_dir() {
            continue;
        }
        let id = model_dir.file_name().to_string_lossy().to_string();
        for version_dir in read_dir(&model_dir.path())? {
            if !version_dir.path().is_dir() {
                continue;
            }
            let version = version_dir.file_name().to_string_lossy().to_string();
            for checksum_dir in read_dir(&version_dir.path())? {
                if !checksum_dir.path().is_dir() {
                    continue;
                }
                let checksum = checksum_dir.file_name().to_string_lossy().to_string();
                let marker = checksum_dir.path().join(".retired_at");
                let Ok(text) = std::fs::read_to_string(&marker) else {
                    continue;
                };
                if active.contains(&(id.clone(), version.clone(), checksum.clone())) {
                    continue;
                }
                let Ok(retired_at) = text.trim().parse::<u64>() else {
                    continue;
                };
                if now_unix_secs.saturating_sub(retired_at) >= retention_secs {
                    std::fs::remove_dir_all(checksum_dir.path())
                        .map_err(|error| ModelError::WeightSource(error.to_string()))?;
                    removed += 1;
                }
            }
        }
    }
    Ok(removed)
}

fn marker_path(destination: &Path, binding: &ModelBinding) -> PathBuf {
    destination.with_file_name(format!(".{}.verified", binding.weights.filename()))
}

async fn cache_hit(path: &Path, marker: &Path, binding: &ModelBinding) -> bool {
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    if let Some(expected) = binding.weights.size_bytes
        && metadata.len() != expected
    {
        return false;
    }
    match tokio::fs::read_to_string(marker).await {
        Ok(actual) if actual.trim().eq_ignore_ascii_case(&binding.checksum) => {}
        _ => return false,
    }
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        match file.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(_) => return false,
        }
    }
    hex_digest(&hasher.finalize()).eq_ignore_ascii_case(&binding.checksum)
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{CompliancePolicy, ModelManifest, ModelRegistry};

    struct StaticSource {
        bytes: Vec<u8>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl StaticSource {
        fn new(bytes: &[u8]) -> Self {
            Self {
                bytes: bytes.to_vec(),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl WeightSource for StaticSource {
        async fn open(&self, _uri: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, ModelError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(std::io::Cursor::new(self.bytes.clone())))
        }
    }

    fn binding(checksum: &str, data: &[u8]) -> ModelBinding {
        binding_with_filename(checksum, data, None)
    }

    fn binding_with_filename(checksum: &str, data: &[u8], filename: Option<&str>) -> ModelBinding {
        let filename = filename
            .map(|filename| format!("filename = \"{filename}\"\n"))
            .unwrap_or_default();
        let manifest = ModelManifest::parse(&format!(
            r#"
schema = 1
id = "test-model"
version = "1.0.0"
backend = "native"

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "s3://models/test-model.bin"
sha256 = "{checksum}"
size_bytes = {}
{filename}"#,
            data.len()
        ))
        .unwrap();
        ModelRegistry::from_manifests(vec![manifest.clone()], CompliancePolicy::default()).unwrap();
        manifest.binding()
    }

    fn checksum(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data);
        hex_digest(&hasher.finalize())
    }

    #[tokio::test]
    async fn downloads_verifies_and_caches_weights() {
        let data = b"model weight bytes";
        let source = Arc::new(StaticSource::new(data));
        let root =
            std::env::temp_dir().join(format!("sap-model-cache-test-{}", uuid::Uuid::now_v7()));
        let cache = ModelCache::new(&root, source.clone());
        let binding = binding(&checksum(data), data);

        let path = cache.ensure_cached(&binding).await.unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), data);
        assert_eq!(source.calls(), 1);
        let second = cache.ensure_cached(&binding).await.unwrap();
        assert_eq!(second, path);
        assert_eq!(source.calls(), 1);
        assert!(path.starts_with(&root));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn refuses_checksum_mismatch_and_leaves_no_cached_weights() {
        let data = b"tampered model bytes";
        let source = Arc::new(StaticSource::new(data));
        let root =
            std::env::temp_dir().join(format!("sap-model-cache-mismatch-{}", uuid::Uuid::now_v7()));
        let cache = ModelCache::new(&root, source.clone());
        let expected = "0".repeat(64);
        let binding = binding(&expected, data);
        let error = cache.ensure_cached(&binding).await.unwrap_err();
        assert!(matches!(error, ModelError::ChecksumMismatch { .. }));
        assert!(error.to_string().contains("checksum mismatch"));
        let path = cache.cached_path(&binding).unwrap();
        assert!(!path.exists());
        assert!(!marker_path(&path, &binding).exists());
        assert_eq!(source.calls(), 1);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn keeps_weights_whose_filename_ends_in_sha256() {
        let data = b"weights ending in sha256";
        let source = Arc::new(StaticSource::new(data));
        let root =
            std::env::temp_dir().join(format!("sap-model-cache-suffix-{}", uuid::Uuid::now_v7()));
        let cache = ModelCache::new(&root, source.clone());
        let binding = binding_with_filename(&checksum(data), data, Some("model.sha256"));

        let path = cache.ensure_cached(&binding).await.unwrap();
        assert_eq!(path.file_name().unwrap(), "model.sha256");
        assert_eq!(tokio::fs::read(&path).await.unwrap(), data);
        assert!(cache.ensure_cached(&binding).await.is_ok());
        assert_eq!(source.calls(), 1);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn s3_source_rejects_other_buckets() {
        let config = S3WeightConfig {
            endpoint: "http://localhost:9000".into(),
            bucket: "models".into(),
            region: "us-east-1".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
            session_token: Some("session-token".into()),
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("\"secret\""));
        assert!(!debug.contains("session-token"));
        assert!(debug.contains("<redacted>"));
        let source = S3WeightSource::new(&config).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(source.open("s3://other/model.bin"))
            .err()
            .unwrap();
        assert!(error.to_string().contains("configured model weight bucket"));
        assert!(error.to_string().contains("other"));
    }

    #[tokio::test]
    async fn retired_weights_are_kept_until_retention_and_active_weights_are_protected() {
        let data_a = b"weights version a";
        let data_b = b"weights version b";
        let source = Arc::new(StaticSource::new(data_a));
        let root =
            std::env::temp_dir().join(format!("sap-model-retire-test-{}", uuid::Uuid::now_v7()));
        let cache = ModelCache::new(&root, source);
        let first = binding(&checksum(data_a), data_a);
        let path = cache.ensure_cached(&first).await.unwrap();
        assert!(cache.mark_retired(&first, 1_000).await.unwrap());
        assert!(path.exists());
        assert_eq!(
            cache
                .prune_retired(std::time::Duration::from_secs(100), &[], 1_050)
                .await
                .unwrap(),
            0
        );
        assert!(path.exists());
        assert_eq!(
            cache
                .prune_retired(
                    std::time::Duration::from_secs(100),
                    std::slice::from_ref(&first),
                    2_000
                )
                .await
                .unwrap(),
            0,
            "active weights must never be pruned"
        );
        assert_eq!(
            cache
                .prune_retired(std::time::Duration::from_secs(100), &[], 2_000)
                .await
                .unwrap(),
            1
        );
        assert!(!path.exists());

        // A retired version that becomes active again clears its marker.
        let mut second = first.clone();
        second.version = "2.0.0".into();
        second.checksum = checksum(data_b);
        let cache_b = ModelCache::new(&root, Arc::new(StaticSource::new(data_b)));
        let second_path = cache_b.ensure_cached(&second).await.unwrap();
        cache_b.mark_retired(&second, 500).await.unwrap();
        cache_b.ensure_cached(&second).await.unwrap();
        assert_eq!(
            cache
                .prune_retired(std::time::Duration::from_secs(10), &[], 10_000)
                .await
                .unwrap(),
            0
        );
        assert!(second_path.exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
