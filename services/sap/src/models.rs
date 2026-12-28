//! Server-side model manifest and verified download proxy.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use sap_domain::RecordingId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};

/// A configured model manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelManifest {
    /// Available model entries.
    #[serde(default)]
    pub models: Vec<ModelDescriptor>,
}

/// One model offered by the proxy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDescriptor {
    /// Stable model id used by the SDK registry.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Model revision or version.
    #[serde(default)]
    pub version: String,
    /// Supported language codes.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Whether the model performs language detection.
    #[serde(default)]
    pub detects_language: bool,
    /// Approximate memory requirement in bytes.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// License identifier for the model weights (for example `Apache-2.0`).
    #[serde(default)]
    pub license: Option<String>,
    /// Attribution and upstream provenance text for the model weights.
    #[serde(default)]
    pub attribution: Option<String>,
    /// File entries served by the proxy.
    #[serde(default)]
    pub files: Vec<ModelFileDescriptor>,
}

/// One immutable model asset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelFileDescriptor {
    /// File name within the model directory.
    pub name: String,
    /// Upstream URL downloaded by the server.
    pub url: String,
    /// Expected SHA-256 hex digest.
    pub sha256: String,
    /// Media type served to clients.
    #[serde(default = "default_media_type")]
    pub media_type: String,
    /// Expected byte size, when known.
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

fn default_media_type() -> String {
    "application/octet-stream".into()
}

/// Verified model cache and proxy state.
pub struct ModelStore {
    manifest: ModelManifest,
    by_id: HashMap<String, usize>,
    cache_dir: PathBuf,
    download_lock: tokio::sync::Mutex<()>,
}

impl ModelStore {
    /// Loads the manifest named by `SAP_MODEL_MANIFEST` and cache directory
    /// `SAP_MODEL_CACHE_DIR`.
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("SAP_MODEL_MANIFEST")?;
        let cache_dir = std::env::var_os("SAP_MODEL_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("sap-models"));
        match Self::from_path(Path::new(&path), cache_dir) {
            Ok(store) => Some(store),
            Err(error) => {
                tracing::warn!(%error, "model manifest could not be loaded");
                None
            }
        }
    }

    /// Loads and validates a manifest from disk.
    pub fn from_path(path: &Path, cache_dir: PathBuf) -> Result<Self, String> {
        let contents = std::fs::read_to_string(path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let manifest: ModelManifest = serde_json::from_str(&contents)
            .map_err(|error| format!("parse {}: {error}", path.display()))?;
        let mut by_id = HashMap::new();
        for (index, model) in manifest.models.iter().enumerate() {
            if !is_safe_path_component(&model.id) {
                return Err(format!("invalid model id '{}'", model.id));
            }
            if by_id.insert(model.id.clone(), index).is_some() {
                return Err(format!("duplicate model id '{}'", model.id));
            }
            for file in &model.files {
                if !is_safe_path_component(&file.name) {
                    return Err(format!("invalid model file name '{}'", file.name));
                }
                if !is_sha256_hex(&file.sha256) {
                    return Err(format!(
                        "model {}/{} must declare a 64-character sha256",
                        model.id, file.name
                    ));
                }
            }
        }
        Ok(Self {
            manifest,
            by_id,
            cache_dir,
            download_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Returns the public manifest.
    #[must_use]
    pub fn manifest(&self) -> &ModelManifest {
        &self.manifest
    }

    /// Finds a model by id.
    #[must_use]
    pub fn model(&self, id: &str) -> Option<&ModelDescriptor> {
        self.by_id
            .get(id)
            .map(|index| &self.manifest.models[*index])
    }

    /// Finds one file in an existing model.
    #[must_use]
    pub fn file(&self, id: &str, name: &str) -> Option<&ModelFileDescriptor> {
        self.model(id)?.files.iter().find(|file| file.name == name)
    }

    /// Ensures a verified copy exists in the cache and returns its path.
    pub(crate) async fn ensure_cached(
        &self,
        model_id: &str,
        file_name: &str,
    ) -> Result<PathBuf, ApiError> {
        if !is_safe_path_component(model_id) || !is_safe_path_component(file_name) {
            return Err(ApiError::BadRequest("invalid model path component".into()));
        }
        let file = self
            .file(model_id, file_name)
            .ok_or_else(|| ApiError::NotFound("model file not found".into()))?;
        let directory = self.cache_dir.join(model_id);
        let destination = directory.join(file_name);
        let marker = directory.join(format!("{file_name}.sha256"));
        if verified_marker(&destination, &marker, &file.sha256).await {
            return Ok(destination);
        }
        let _guard = self.download_lock.lock().await;
        if verified_marker(&destination, &marker, &file.sha256).await {
            return Ok(destination);
        }
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        let temporary = directory.join(format!("{file_name}.download-{}", RecordingId::new()));
        let response = reqwest::get(&file.url)
            .await
            .map_err(|error| ApiError::Upstream(format!("model download failed: {error}")))?;
        if !response.status().is_success() {
            return Err(ApiError::Upstream(format!(
                "model upstream returned {}",
                response.status()
            )));
        }
        let mut stream = response.bytes_stream();
        let mut output = tokio::fs::File::create(&temporary)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|error| ApiError::Upstream(format!("model download failed: {error}")))?;
            size += chunk.len() as u64;
            if let Some(expected) = file.size_bytes
                && size > expected
            {
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(ApiError::Upstream(
                    "model download exceeded declared size".into(),
                ));
            }
            hasher.update(&chunk);
            output
                .write_all(&chunk)
                .await
                .map_err(|error| ApiError::Internal(error.to_string()))?;
        }
        output
            .flush()
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        drop(output);
        let actual = hex_digest(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(&file.sha256) {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(ApiError::Upstream(format!(
                "model checksum mismatch: expected {}, got {actual}",
                file.sha256
            )));
        }
        if let Some(expected) = file.size_bytes
            && size != expected
        {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(ApiError::Upstream(format!(
                "model size mismatch: expected {expected}, got {size}"
            )));
        }
        tokio::fs::rename(&temporary, &destination)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        tokio::fs::write(&marker, &file.sha256)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        Ok(destination)
    }
}

async fn verified_marker(path: &Path, marker: &Path, expected: &str) -> bool {
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    match tokio::fs::read_to_string(marker).await {
        Ok(actual) => actual.trim().eq_ignore_ascii_case(expected),
        Err(_) => false,
    }
}

/// Serves the configured manifest.
#[utoipa::path(
    get,
    path = "/v1/models",
    operation_id = "listModels",
    tag = "models",
    summary = "List model downloads",
    responses((status = 200, description = "Successful response", body = crate::wire::ModelManifest))
)]
pub(crate) async fn manifest(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<Value>, ApiError> {
    caller.require_delegated(Action::ModelsRead)?;
    let Some(store) = &state.models else {
        return Ok(Json(json!({"models": []})));
    };
    Ok(Json(json!({
        "models": store.manifest().models,
    })))
}

/// Serves one verified model file, including single byte ranges.
#[utoipa::path(
    get,
    path = "/v1/models/{model_id}/files/{file_name}",
    operation_id = "getModelFile",
    tag = "models",
    summary = "Download a model file",
    params(("model_id" = String, Path), ("file_name" = String, Path)),
    responses((status = 200, description = "Successful response", body = inline(crate::wire::BinaryBody), content_type = "application/octet-stream"))
)]
pub(crate) async fn serve_file(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    AxumPath((model_id, file_name)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require_delegated(Action::ModelsRead)?;
    let store = state
        .models
        .as_ref()
        .ok_or_else(|| ApiError::NotFound("model proxy is not configured".into()))?;
    let file = store
        .file(&model_id, &file_name)
        .ok_or_else(|| ApiError::NotFound("model file not found".into()))?
        .clone();
    let etag = format!("\"{}\"", file.sha256);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        == Some(etag.as_str())
    {
        return Ok(StatusCode::NOT_MODIFIED.into_response());
    }
    let path = store.ensure_cached(&model_id, &file_name).await?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let size = metadata.len();
    let range = parse_range(
        headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok()),
        size,
    )?;
    let (start, end) = range.unwrap_or((0, size.saturating_sub(1)));
    let length = if size == 0 {
        0
    } else {
        end.saturating_sub(start) + 1
    };
    let mut reader = tokio::fs::File::open(&path)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let body_stream: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>,
    > = Box::pin(async_stream::try_stream! {
        if start > 0 {
            use tokio::io::AsyncReadExt as _;
            let mut remaining = start;
            let mut discard = vec![0_u8; 64 * 1024];
            while remaining > 0 {
                let want = usize::try_from(remaining.min(64 * 1024)).unwrap_or(64 * 1024);
                let read = reader.read(&mut discard[..want]).await?;
                if read == 0 {
                    break;
                }
                remaining -= read as u64;
            }
        }
        use tokio::io::AsyncReadExt as _;
        let mut remaining = length;
        let mut buffer = vec![0_u8; 64 * 1024];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(64 * 1024)).unwrap_or(64 * 1024);
            let read = reader.read(&mut buffer[..want]).await?;
            if read == 0 {
                break;
            }
            remaining -= read as u64;
            yield bytes::Bytes::copy_from_slice(&buffer[..read]);
        }
    });
    let status = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, file.media_type)
        .header(header::CONTENT_LENGTH, length)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, etag);
    if range.is_some() {
        response = response.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    response
        .body(Body::from_stream(body_stream))
        .map_err(|error| ApiError::Internal(error.to_string()))
}

fn parse_range(value: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(spec) = value.strip_prefix("bytes=") else {
        return Err(ApiError::BadRequest("unsupported range unit".into()));
    };
    let Some((start, end)) = spec.split_once('-') else {
        return Err(ApiError::BadRequest("invalid byte range".into()));
    };
    if size == 0 {
        return Err(ApiError::BadRequest("empty file has no byte range".into()));
    }
    let start = if start.is_empty() {
        let suffix = end
            .parse::<u64>()
            .map_err(|_| ApiError::BadRequest("invalid byte range".into()))?;
        size.saturating_sub(suffix)
    } else {
        start
            .parse::<u64>()
            .map_err(|_| ApiError::BadRequest("invalid byte range".into()))?
    };
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>()
            .map_err(|_| ApiError::BadRequest("invalid byte range".into()))?
    };
    if start >= size || end < start {
        return Err(ApiError::BadRequest(
            "byte range is outside the file".into(),
        ));
    }
    Ok(Some((start, end.min(size - 1))))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_safe_path_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

/// Builds a model store from a manifest file for tests or embedded setup.
pub fn store_from_manifest(path: &Path, cache_dir: PathBuf) -> Result<Arc<ModelStore>, String> {
    ModelStore::from_path(path, cache_dir).map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_model_ids_and_file_names() {
        for id in ["../escape", "a/b", "a\\b", ".", "..", "bad id", ""] {
            let manifest = json!({
                "models": [{
                    "id": id,
                    "name": "Bad",
                    "files": []
                }]
            });
            let path = std::env::temp_dir()
                .join(format!("sap-model-manifest-{}.json", RecordingId::new()));
            std::fs::write(&path, manifest.to_string()).unwrap();
            let result = ModelStore::from_path(&path, std::env::temp_dir());
            let _ = std::fs::remove_file(&path);
            assert!(result.is_err(), "expected {id:?} to be rejected");
        }
        let manifest = json!({
            "models": [{
                "id": "valid-model",
                "name": "Valid",
                "files": [{
                    "name": "../escape.bin",
                    "url": "https://example.test/file",
                    "sha256": "0".repeat(64)
                }]
            }]
        });
        let path =
            std::env::temp_dir().join(format!("sap-model-manifest-{}.json", RecordingId::new()));
        std::fs::write(&path, manifest.to_string()).unwrap();
        let result = ModelStore::from_path(&path, std::env::temp_dir());
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
    }

    #[test]
    fn shipped_manifest_pins_all_built_in_models_with_licenses() {
        let manifest: ModelManifest =
            serde_json::from_str(include_str!("../../../config/on-device-models.json"))
                .expect("shipped manifest parses");
        let mut ids = Vec::new();
        for model in &manifest.models {
            ids.push(model.id.as_str());
            assert!(
                model
                    .license
                    .as_deref()
                    .is_some_and(|value| !value.is_empty())
            );
            assert!(!model.version.is_empty());
            assert!(!model.files.is_empty(), "{} has no files", model.id);
            for file in &model.files {
                assert!(
                    is_sha256_hex(&file.sha256),
                    "{}/{} sha256",
                    model.id,
                    file.name
                );
                assert!(
                    file.url.starts_with("https://"),
                    "{}/{} url",
                    model.id,
                    file.name
                );
                assert!(file.size_bytes.is_some_and(|size| size > 0));
            }
        }
        assert_eq!(
            ids,
            vec![
                "cactus-whistle",
                "moonshine-tiny",
                "moonshine-small",
                "parakeet-v3"
            ]
        );
    }
}
