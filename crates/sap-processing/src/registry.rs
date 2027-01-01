//! TOML model manifests, immutable registry snapshots, and licence policy.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::compliance::{ComplianceDeclaration, ComplianceLevel, ModelCompliance};

/// Current model manifest schema version.
pub const MANIFEST_SCHEMA: u32 = 1;

/// A stage that a model can fill in a processing pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    /// Speech recognition.
    Asr,
    /// Whole diarization stage.
    Diarization,
    /// Diarization speech segmentation.
    Segmentation,
    /// Diarization speaker embedding.
    #[serde(alias = "embedding", alias = "diarization_embedding")]
    SpeakerEmbedding,
    /// Diarization clustering.
    Clustering,
    /// Forced word alignment.
    Alignment,
}

impl StageKind {
    /// Lower-case stage name used in manifests and errors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asr => "asr",
            Self::Diarization => "diarization",
            Self::Segmentation => "segmentation",
            Self::SpeakerEmbedding => "speaker_embedding",
            Self::Clustering => "clustering",
            Self::Alignment => "alignment",
        }
    }
}

impl std::fmt::Display for StageKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// How a model version is executed by a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// In-process Rust inference.
    Native,
    /// In-process ONNX runtime inference.
    Onnx,
    /// HTTP model service running beside SAP.
    Sidecar,
    /// GPU speech model hosted by the crash-isolated `sap-gpu-worker` child.
    TranscribeCpp,
    /// Vendor-provided runtime adapter.
    Vendor,
}

impl BackendKind {
    /// Lower-case backend name used in manifests and errors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Onnx => "onnx",
            Self::Sidecar => "sidecar",
            Self::TranscribeCpp => "transcribe_cpp",
            Self::Vendor => "vendor",
        }
    }
}

impl std::fmt::Display for BackendKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Wire protocol spoken by an HTTP sidecar model service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarProtocol {
    /// OpenAI-compatible chat completions with base64 audio.
    QwenChat,
    /// `POST /asr` and `POST /asr/source`.
    OnnxAsr,
    /// `POST /diarize` and `POST /embed`.
    OnnxDiarization,
}

impl SidecarProtocol {
    /// Lower-case protocol name used in manifests and errors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QwenChat => "qwen_chat",
            Self::OnnxAsr => "onnx_asr",
            Self::OnnxDiarization => "onnx_diarization",
        }
    }
}

impl std::fmt::Display for SidecarProtocol {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Capability declaration for a model version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    /// Pipeline stages this model can serve.
    pub stages: Vec<StageKind>,
    /// Supported BCP 47-style language tags; empty means all or unspecified.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Whether the model accepts streaming input.
    #[serde(default)]
    pub streaming: bool,
    /// Whether the model returns word timestamps.
    #[serde(default)]
    pub word_timestamps: bool,
    /// Whether the model detects language itself.
    #[serde(default)]
    pub language_detection: bool,
    /// Whether the model service accepts storage source URLs.
    #[serde(default)]
    pub source_url: bool,
    /// Whether the backend/runtime returns calibrated per-word confidence values.
    #[serde(default)]
    pub word_confidence: bool,
}

/// Whether a model licence permits commercial use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialUse {
    /// Commercial use is permitted under the licence.
    Allowed,
    /// Commercial use is restricted or prohibited.
    #[serde(alias = "not_allowed", alias = "non_commercial", alias = "restricted")]
    NotAllowed,
}

/// Licence metadata for a model version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelLicense {
    /// SPDX expression or licence identifier.
    pub spdx: String,
    /// Where the licence terms are published.
    #[serde(default)]
    pub url: Option<String>,
    /// Required attribution text.
    #[serde(default)]
    pub attribution: Option<String>,
    /// Whether commercial use is allowed.
    pub commercial_use: CommercialUse,
}

/// Immutable model weight artifact location and checksum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WeightArtifact {
    /// Weight object URI, currently `s3://bucket/key`.
    pub uri: String,
    /// Lower-case hexadecimal SHA-256 digest of the object.
    pub sha256: String,
    /// Expected byte size, when known.
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Optional safe cache file name; defaults to the URI's last path segment.
    #[serde(default)]
    pub filename: Option<String>,
}

impl WeightArtifact {
    /// Returns the safe file name used in the local weight cache.
    #[must_use]
    pub fn filename(&self) -> String {
        self.filename.clone().unwrap_or_else(|| {
            self.uri
                .rsplit('/')
                .next()
                .filter(|name| is_safe_component(name))
                .unwrap_or("weights")
                .to_owned()
        })
    }
}

/// One immutable model version manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelManifest {
    /// Manifest schema version.
    pub schema: u32,
    /// Stable model identifier.
    pub id: String,
    /// Immutable model version.
    pub version: String,
    /// Optional human-readable name.
    #[serde(default)]
    pub name: Option<String>,
    /// Optional architecture label used by model discovery and evaluation.
    #[serde(default)]
    pub architecture: Option<String>,
    /// Optional quantization/precision label (for example `bf16`, `q4_k_m`).
    #[serde(default)]
    pub precision: Option<String>,
    /// Optional runtime host memory requirement in MiB for cluster placement.
    #[serde(default)]
    pub memory_mb: Option<u64>,
    /// Optional accelerator memory requirement in MiB; zero or absent means CPU-capable.
    #[serde(default)]
    pub gpu_memory_mb: Option<u64>,
    /// Execution backend kind.
    pub backend: BackendKind,
    /// Optional sidecar wire protocol override.
    #[serde(default)]
    pub protocol: Option<SidecarProtocol>,
    /// Declared capabilities.
    pub capabilities: Capabilities,
    /// Licence and commercial-use metadata.
    pub license: ModelLicense,
    /// Compliance level and retention/residency qualifiers.
    #[serde(default)]
    pub compliance: ComplianceDeclaration,
    /// Immutable weight object.
    pub weights: WeightArtifact,
}

/// Lightweight immutable model identity passed to stages and audit records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelBinding {
    /// Stable model identifier.
    pub id: String,
    /// Immutable model version.
    pub version: String,
    /// Optional architecture label used by in-process backends.
    #[serde(default)]
    pub architecture: Option<String>,
    /// Optional quantization/precision label.
    #[serde(default)]
    pub precision: Option<String>,
    /// Optional runtime host memory requirement in MiB for cluster placement.
    #[serde(default)]
    pub memory_mb: Option<u64>,
    /// Optional accelerator memory requirement in MiB for cluster placement.
    #[serde(default)]
    pub gpu_memory_mb: Option<u64>,
    /// SHA-256 digest of the weight object.
    pub checksum: String,
    /// Execution backend kind.
    pub backend: BackendKind,
    /// Sidecar wire protocol, when applicable.
    pub protocol: Option<SidecarProtocol>,
    /// Resolved compliance profile for this backend.
    pub compliance: ModelCompliance,
    /// SPDX licence identifier.
    pub spdx: String,
    /// Commercial-use permission declared by the manifest.
    pub commercial_use: CommercialUse,
    /// Capability declaration.
    pub capabilities: Capabilities,
    /// Weight object location and checksum.
    pub weights: WeightArtifact,
}

impl From<&ModelManifest> for ModelBinding {
    fn from(manifest: &ModelManifest) -> Self {
        Self {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            architecture: manifest.architecture.clone(),
            precision: manifest.precision.clone(),
            memory_mb: manifest.memory_mb,
            gpu_memory_mb: manifest.gpu_memory_mb,
            checksum: manifest.weights.sha256.clone(),
            backend: manifest.backend,
            protocol: manifest.protocol,
            compliance: manifest.compliance.resolve(manifest.backend),
            spdx: manifest.license.spdx.clone(),
            commercial_use: manifest.license.commercial_use,
            capabilities: manifest.capabilities.clone(),
            weights: manifest.weights.clone(),
        }
    }
}

/// Deployment licence policy used when loading a registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompliancePolicy {
    /// Whether this deployment requires commercial-use permission.
    pub commercial_use: bool,
}

impl Default for CompliancePolicy {
    fn default() -> Self {
        Self {
            commercial_use: true,
        }
    }
}

/// A model registry validation or weight failure.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// A manifest file could not be read.
    #[error("cannot read model manifest {path}: {source}")]
    ManifestIo {
        /// Manifest path.
        path: String,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// A manifest file was not valid TOML.
    #[error("invalid model manifest {path}: {source}")]
    ManifestToml {
        /// Manifest path.
        path: String,
        /// TOML parse error.
        source: toml::de::Error,
    },
    /// A manifest violated schema or immutability rules.
    #[error("invalid model manifest: {0}")]
    InvalidManifest(String),
    /// Two manifests declared the same model id.
    #[error("duplicate model id '{0}' in the model registry")]
    DuplicateModel(String),
    /// An existing model version was changed in place.
    #[error(
        "model '{id}' version '{version}' is immutable and already exists with checksum {existing}; publish a new version instead of replacing version '{version}' (requested checksum {requested})"
    )]
    ImmutableVersion {
        /// Model id.
        id: String,
        /// Model version.
        version: String,
        /// Already registered checksum.
        existing: String,
        /// Requested checksum.
        requested: String,
    },
    /// A restricted licence was configured for commercial use.
    #[error(
        "model '{id}' version '{version}' uses licence {spdx}, which does not allow commercial use. This deployment has commercial use enabled. Choose a model whose manifest allows commercial use, or only disable commercial use for a genuinely non-commercial deployment."
    )]
    CommercialUseRestricted {
        /// Model id.
        id: String,
        /// Model version.
        version: String,
        /// SPDX licence identifier.
        spdx: String,
    },
    /// The pipeline configuration is invalid.
    #[error("invalid model pipeline: {0}")]
    InvalidPipeline(String),
    /// Downloaded weights did not match the manifest checksum.
    #[error(
        "refusing model weights for '{id}' version '{version}': checksum mismatch (expected {expected}, got {actual})"
    )]
    ChecksumMismatch {
        /// Model id.
        id: String,
        /// Model version.
        version: String,
        /// Expected checksum.
        expected: String,
        /// Actual checksum.
        actual: String,
    },
    /// Downloaded weights did not match the declared size.
    #[error(
        "refusing model weights for '{id}' version '{version}': expected {expected} bytes but received {actual} bytes"
    )]
    SizeMismatch {
        /// Model id.
        id: String,
        /// Model version.
        version: String,
        /// Expected size.
        expected: u64,
        /// Actual size.
        actual: u64,
    },
    /// Weight download failed.
    #[error("cannot fetch weights for model '{id}' version '{version}' from {uri}: {message}")]
    WeightFetch {
        /// Model id.
        id: String,
        /// Model version.
        version: String,
        /// Weight URI.
        uri: String,
        /// Failure message.
        message: String,
    },
    /// Weight source configuration is invalid.
    #[error("invalid model weight source: {0}")]
    WeightSource(String),
    /// A selected model is not permitted by the session's compliance requirements.
    #[error(
        "model '{id}' version '{version}' is not permitted at compliance level '{level}': {reason}"
    )]
    ComplianceDenied {
        /// Model id.
        id: String,
        /// Model version.
        version: String,
        /// Session compliance level.
        level: ComplianceLevel,
        /// Plain-language denial reason.
        reason: String,
    },
    /// No configured backend is permitted for a required pipeline stage.
    #[error(
        "no permitted backend for required stage '{stage}' at compliance level '{level}': {details}"
    )]
    NoPermittedBackend {
        /// Session compliance level.
        level: ComplianceLevel,
        /// Stage that would otherwise be dropped.
        stage: String,
        /// Rejected models and why.
        details: String,
    },
    /// A backend cannot build a stage in this server build.
    #[error("model backend '{backend}' cannot build stage '{stage}' for model '{id}': {message}")]
    BackendUnavailable {
        /// Backend kind.
        backend: BackendKind,
        /// Stage kind.
        stage: StageKind,
        /// Model id.
        id: String,
        /// Plain-language explanation.
        message: String,
    },
}

impl ModelManifest {
    /// Parses and validates a manifest from TOML text.
    pub fn parse(source: &str) -> Result<Self, ModelError> {
        let mut manifest: Self = toml::from_str(source)
            .map_err(|error| ModelError::InvalidManifest(format!("parse TOML: {error}")))?;
        manifest.weights.sha256 = manifest.weights.sha256.to_ascii_lowercase();
        manifest.validate()?;
        Ok(manifest)
    }

    /// Loads and validates one manifest file.
    pub fn load(path: &Path) -> Result<Self, ModelError> {
        let source = std::fs::read_to_string(path).map_err(|source| ModelError::ManifestIo {
            path: path.display().to_string(),
            source,
        })?;
        toml::from_str::<Self>(&source)
            .map_err(|source| ModelError::ManifestToml {
                path: path.display().to_string(),
                source,
            })
            .and_then(|mut manifest| {
                manifest.weights.sha256 = manifest.weights.sha256.to_ascii_lowercase();
                manifest.validate()?;
                Ok(manifest)
            })
    }

    /// Checks manifest invariants independent of the filesystem and network.
    pub fn validate(&self) -> Result<(), ModelError> {
        let invalid = |message: String| ModelError::InvalidManifest(message);
        if self.schema != MANIFEST_SCHEMA {
            return Err(invalid(format!(
                "unsupported manifest schema {}; expected {MANIFEST_SCHEMA}",
                self.schema
            )));
        }
        if !is_safe_component(&self.id) {
            return Err(invalid(format!(
                "model id '{}' must be a non-empty safe identifier",
                self.id
            )));
        }
        if !is_safe_component(&self.version) {
            return Err(invalid(format!(
                "model '{}' version '{}' must be a non-empty safe version string",
                self.id, self.version
            )));
        }
        if let Some(precision) = &self.precision
            && !is_safe_component(precision)
        {
            return Err(invalid(format!(
                "model '{}' version '{}' precision must be a non-empty safe label",
                self.id, self.version
            )));
        }
        if self.backend == BackendKind::TranscribeCpp {
            if self.precision.is_none() {
                return Err(invalid(format!(
                    "model '{}' version '{}' uses the transcribe_cpp backend and must declare precision (for example bf16 or q4_k_m)",
                    self.id, self.version
                )));
            }
            let filename = self.weights.filename();
            if !filename.to_ascii_lowercase().ends_with(".gguf") {
                return Err(invalid(format!(
                    "model '{}' version '{}' uses the transcribe_cpp backend and requires a .gguf weight file, got '{filename}'",
                    self.id, self.version
                )));
            }
            if !matches!(self.gpu_memory_mb, Some(mb) if mb > 0) {
                return Err(invalid(format!(
                    "model '{}' version '{}' uses the transcribe_cpp backend and must declare gpu_memory_mb greater than zero",
                    self.id, self.version
                )));
            }
        }
        if self.capabilities.stages.is_empty() {
            return Err(invalid(format!(
                "model '{}' version '{}' must declare at least one capability stage",
                self.id, self.version
            )));
        }
        if self.memory_mb == Some(0) {
            return Err(invalid(format!(
                "model '{}' version '{}' memory_mb must be greater than zero",
                self.id, self.version
            )));
        }
        if self.license.spdx.trim().is_empty() {
            return Err(invalid(format!(
                "model '{}' version '{}' must declare its licence",
                self.id, self.version
            )));
        }
        if !is_sha256_hex(&self.weights.sha256) {
            return Err(invalid(format!(
                "model '{}' version '{}' weights must declare a 64-character hexadecimal SHA-256 checksum",
                self.id, self.version
            )));
        }
        if let Some(size) = self.weights.size_bytes
            && size == 0
        {
            return Err(invalid(format!(
                "model '{}' version '{}' weight size_bytes must be greater than zero",
                self.id, self.version
            )));
        }
        parse_s3_uri(&self.weights.uri).map_err(|message| {
            invalid(format!(
                "model '{}' version '{}' weights: {message}",
                self.id, self.version
            ))
        })?;
        if let Some(filename) = &self.weights.filename
            && !is_safe_component(filename)
        {
            return Err(invalid(format!(
                "model '{}' version '{}' weights.filename '{}' must be a safe file name",
                self.id, self.version, filename
            )));
        }
        if self.weights.filename.is_none() {
            let derived = self.weights.uri.rsplit('/').next().unwrap_or_default();
            if !is_safe_component(derived) {
                return Err(invalid(format!(
                    "model '{}' version '{}' weight URI '{}' must end in a safe file name or set weights.filename",
                    self.id, self.version, self.weights.uri
                )));
            }
        }
        Ok(())
    }

    /// Returns the immutable binding for this manifest.
    #[must_use]
    pub fn binding(&self) -> ModelBinding {
        ModelBinding::from(self)
    }
}

/// An immutable snapshot of validated model manifests keyed by model id.
#[derive(Debug, Clone, Default)]
pub struct ModelRegistry {
    models: BTreeMap<String, ModelManifest>,
    policy: CompliancePolicy,
}

impl ModelRegistry {
    /// Loads all `.toml` manifests in a directory.
    pub fn load_dir(dir: &Path, policy: CompliancePolicy) -> Result<Self, ModelError> {
        let entries = std::fs::read_dir(dir).map_err(|source| ModelError::ManifestIo {
            path: dir.display().to_string(),
            source,
        })?;
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| ModelError::ManifestIo {
                path: dir.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                paths.push(path);
            }
        }
        paths.sort();
        if paths.is_empty() {
            return Err(ModelError::InvalidManifest(format!(
                "no .toml model manifests found in {}",
                dir.display()
            )));
        }
        Self::load_paths(&paths, policy)
    }

    /// Loads manifests from explicit file paths.
    pub fn load_paths(paths: &[PathBuf], policy: CompliancePolicy) -> Result<Self, ModelError> {
        let manifests = read_paths(paths)?;
        Self::from_manifests(manifests, policy)
    }

    /// Builds a registry from already parsed manifests.
    pub fn from_manifests(
        manifests: Vec<ModelManifest>,
        policy: CompliancePolicy,
    ) -> Result<Self, ModelError> {
        let mut models = BTreeMap::new();
        for manifest in manifests {
            manifest.validate()?;
            let id = manifest.id.clone();
            if models.insert(id.clone(), manifest).is_some() {
                return Err(ModelError::DuplicateModel(id));
            }
        }
        Ok(Self { models, policy })
    }

    /// Reloads manifests while enforcing that existing model versions are immutable.
    ///
    /// A model id may move to a new version, which takes effect for new sessions.
    /// Reusing an existing version with different content is rejected.
    pub fn refresh(&self, paths: &[PathBuf]) -> Result<Self, ModelError> {
        let manifests = read_paths(paths)?;
        for manifest in &manifests {
            if let Some(existing) = self.models.get(&manifest.id)
                && existing.version == manifest.version
                && existing != manifest
            {
                return Err(ModelError::ImmutableVersion {
                    id: manifest.id.clone(),
                    version: manifest.version.clone(),
                    existing: existing.weights.sha256.clone(),
                    requested: manifest.weights.sha256.clone(),
                });
            }
        }
        Self::from_manifests(manifests, self.policy)
    }

    /// Returns the compliance policy attached to this snapshot.
    #[must_use]
    pub const fn policy(&self) -> CompliancePolicy {
        self.policy
    }

    /// Finds a manifest by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ModelManifest> {
        self.models.get(id)
    }

    /// Returns all manifests in deterministic id order.
    pub fn iter(&self) -> impl Iterator<Item = &ModelManifest> {
        self.models.values()
    }

    /// Returns the number of registered models.
    #[must_use]
    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Returns whether the registry has no models.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Rejects every registered model that does not permit commercial use.
    ///
    /// Pipeline validation enforces this for the models a pipeline actually uses,
    /// so a catalog may still hold unused restricted candidates.
    pub fn validate_commercial_use(&self) -> Result<(), ModelError> {
        if !self.policy.commercial_use {
            return Ok(());
        }
        for model in self.models.values() {
            ensure_commercial_use(model)?;
        }
        Ok(())
    }

    /// Rejects one model when the deployment requires commercial use and its licence does not allow it.
    pub fn ensure_commercial_use(&self, model: &ModelManifest) -> Result<(), ModelError> {
        if self.policy.commercial_use {
            ensure_commercial_use(model)?;
        }
        Ok(())
    }
}

fn ensure_commercial_use(model: &ModelManifest) -> Result<(), ModelError> {
    if model.license.commercial_use != CommercialUse::Allowed {
        return Err(ModelError::CommercialUseRestricted {
            id: model.id.clone(),
            version: model.version.clone(),
            spdx: model.license.spdx.clone(),
        });
    }
    Ok(())
}

fn read_paths(paths: &[PathBuf]) -> Result<Vec<ModelManifest>, ModelError> {
    let mut manifests = Vec::with_capacity(paths.len());
    for path in paths {
        manifests.push(ModelManifest::load(path)?);
    }
    Ok(manifests)
}

/// Parses an `s3://bucket/key` URI into bucket and object key.
pub(crate) fn parse_s3_uri(uri: &str) -> Result<(&str, &str), String> {
    let Some(rest) = uri.strip_prefix("s3://") else {
        return Err(format!(
            "unsupported weight URI '{uri}'; expected s3://bucket/key"
        ));
    };
    let Some((bucket, key)) = rest.split_once('/') else {
        return Err(format!(
            "invalid weight URI '{uri}'; expected s3://bucket/key"
        ));
    };
    let key_has_unsafe_component = key
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..");
    if bucket.is_empty()
        || bucket == "."
        || bucket == ".."
        || key.is_empty()
        || key.ends_with('/')
        || key.starts_with('/')
        || key.contains('\\')
        || key.contains('\0')
        || key_has_unsafe_component
    {
        return Err(format!(
            "invalid weight URI '{uri}'; expected s3://bucket/key"
        ));
    }
    Ok((bucket, key))
}

/// Validates a safe path or cache component.
#[must_use]
pub fn is_safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_toml(id: &str, version: &str, checksum: &str) -> String {
        format!(
            r#"
schema = 1
id = "{id}"
version = "{version}"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]
languages = ["en"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://sap-models/{id}/{version}/model.tar"
sha256 = "{checksum}"
size_bytes = 12
"#
        )
    }

    #[test]
    fn parses_and_validates_manifest() {
        let manifest =
            ModelManifest::parse(&manifest_toml("whisper", "1.0.0", &"a".repeat(64))).unwrap();
        assert_eq!(manifest.id, "whisper");
        assert_eq!(manifest.binding().checksum, "a".repeat(64));
        assert_eq!(manifest.weights.filename(), "model.tar");
    }

    #[test]
    fn parses_word_confidence_capability() {
        let default_manifest =
            ModelManifest::parse(&manifest_toml("whisper", "1.0.0", &"a".repeat(64))).unwrap();
        assert!(!default_manifest.binding().capabilities.word_confidence);
        let with_confidence = manifest_toml("qwen", "1.0.0", &"b".repeat(64)).replace(
            "[capabilities]\nstages = [\"asr\"]",
            "[capabilities]\nstages = [\"asr\"]\nword_confidence = true",
        );
        let manifest = ModelManifest::parse(&with_confidence).unwrap();
        assert!(manifest.binding().capabilities.word_confidence);
    }

    #[test]
    fn rejects_missing_checksum_and_unsafe_ids() {
        let bad_hash = manifest_toml("whisper", "1.0.0", "abc");
        assert!(ModelManifest::parse(&bad_hash).is_err());
        let bad_id = manifest_toml("../escape", "1.0.0", &"a".repeat(64));
        assert!(ModelManifest::parse(&bad_id).is_err());
        let bad_uri = manifest_toml("whisper", "1.0.0", &"a".repeat(64)).replace(
            "s3://sap-models/whisper/1.0.0/model.tar",
            "https://example.test/model.tar",
        );
        assert!(ModelManifest::parse(&bad_uri).is_err());
        for bad_key in [
            "s3://sap-models/../escape/model.tar",
            "s3://sap-models/whisper/./model.tar",
            "s3://sap-models/whisper\\model.tar",
            "s3://sap-models//whisper/model.tar",
        ] {
            let manifest = manifest_toml("whisper", "1.0.0", &"a".repeat(64))
                .replace("s3://sap-models/whisper/1.0.0/model.tar", bad_key);
            assert!(
                ModelManifest::parse(&manifest).is_err(),
                "expected invalid weight URI for {bad_key:?}"
            );
        }
    }

    #[test]
    fn alignment_stage_manifest_parses() {
        let source = manifest_toml("aligner", "1.0.0", &"a".repeat(64))
            .replace("stages = [\"asr\"]", "stages = [\"alignment\"]");
        let manifest = ModelManifest::parse(&source).unwrap();
        assert!(manifest.capabilities.stages.contains(&StageKind::Alignment));
    }

    #[test]
    fn commercial_policy_has_plain_language_error() {
        let source = manifest_toml("nc-model", "1.0.0", &"b".repeat(64))
            .replace("Apache-2.0", "CC-BY-NC-4.0")
            .replace("allowed", "not_allowed");
        let manifest = ModelManifest::parse(&source).unwrap();
        let registry =
            ModelRegistry::from_manifests(vec![manifest.clone()], CompliancePolicy::default())
                .unwrap();
        let error = registry.validate_commercial_use().unwrap_err().to_string();
        assert!(error.contains("does not allow commercial use"));
        assert!(error.contains("CC-BY-NC-4.0"));
        let non_commercial = ModelRegistry::from_manifests(
            vec![manifest],
            CompliancePolicy {
                commercial_use: false,
            },
        )
        .unwrap();
        assert!(non_commercial.validate_commercial_use().is_ok());
    }

    #[test]
    fn refresh_rejects_changed_checksum_for_same_version_but_allows_new_version() {
        let directory =
            std::env::temp_dir().join(format!("sap-registry-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("model.toml");
        std::fs::write(&path, manifest_toml("model", "1.0.0", &"a".repeat(64))).unwrap();
        let paths = vec![path.clone()];
        let registry = ModelRegistry::load_paths(&paths, CompliancePolicy::default()).unwrap();

        std::fs::write(&path, manifest_toml("model", "1.0.0", &"b".repeat(64))).unwrap();
        let error = registry.refresh(&paths).unwrap_err();
        assert!(matches!(error, ModelError::ImmutableVersion { .. }));
        assert!(error.to_string().contains("publish a new version"));

        std::fs::write(&path, manifest_toml("model", "1.1.0", &"b".repeat(64))).unwrap();
        let refreshed = registry.refresh(&paths).unwrap();
        assert_eq!(refreshed.get("model").unwrap().version, "1.1.0");
        assert_eq!(registry.get("model").unwrap().version, "1.0.0");
        let _ = std::fs::remove_dir_all(directory);
    }
    #[test]
    fn transcribe_cpp_manifest_requires_precision_gguf_and_gpu_memory() {
        let valid = r#"
schema = 1
id = "qwen3-asr"
version = "1.7.0"
name = "Qwen3-ASR 1.7B"
architecture = "qwen3_asr"
precision = "q4_k_m"
gpu_memory_mb = 8192
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]
languages = ["en"]
word_timestamps = false

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[compliance]
level = "local"
zero_retention = true
foreign_residency = false

[weights]
uri = "s3://sap-models/qwen3-asr/1.7.0/model.gguf"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
size_bytes = 1024
"#;
        let manifest = ModelManifest::parse(valid).unwrap();
        let binding = manifest.binding();
        assert_eq!(binding.backend, BackendKind::TranscribeCpp);
        assert_eq!(binding.precision.as_deref(), Some("q4_k_m"));

        let missing_precision = valid.replace("precision = \"q4_k_m\"\n", "");
        let error = ModelManifest::parse(&missing_precision)
            .unwrap_err()
            .to_string();
        assert!(error.contains("must declare precision"), "{error}");

        let non_gguf = valid.replace("model.gguf", "model.bin");
        let error = ModelManifest::parse(&non_gguf).unwrap_err().to_string();
        assert!(error.contains(".gguf"), "{error}");

        let missing_memory = valid.replace("gpu_memory_mb = 8192\n", "");
        let error = ModelManifest::parse(&missing_memory)
            .unwrap_err()
            .to_string();
        assert!(error.contains("gpu_memory_mb"), "{error}");

        let legacy = manifest_toml("legacy", "1.0.0", &"c".repeat(64));
        let legacy = ModelManifest::parse(&legacy).unwrap();
        assert!(legacy.precision.is_none());
    }
}
