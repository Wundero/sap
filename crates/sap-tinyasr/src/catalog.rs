//! Pinned tinyasr model-pack catalog and checksum metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

const BUNDLED_CATALOG: &str = include_str!("../../../config/tinyasr-models.json");

/// Upstream source and licence metadata for the pinned tinyasr models.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSource {
    /// Upstream source repository URL.
    pub repository: String,
    /// Pinned upstream commit containing the Apache-2.0 source and model files.
    pub commit: String,
    /// Pinned Hugging Face repository hosting the model files.
    #[serde(default)]
    pub model_repository: String,
    /// Pinned Hugging Face commit containing the Apache-2.0 model files.
    #[serde(default)]
    pub model_commit: String,
    /// SPDX licence identifier for the source and model packs.
    pub license: String,
    /// URL of the upstream licence text.
    pub license_url: String,
    /// Required attribution text for the source and model weights.
    pub attribution: String,
}

/// A shared file required by every tinyasr pack (VAD or optional paragraph model).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedArtifact {
    /// Runtime file name placed next to the packs.
    pub name: String,
    /// Upstream gzip archive file name.
    pub archive: String,
    /// Pinned download URL for the gzip archive.
    pub url: String,
    /// SHA-256 of the downloaded gzip archive.
    pub sha256: String,
    /// Byte size of the downloaded gzip archive.
    pub size_bytes: u64,
    /// SHA-256 of the uncompressed runtime file.
    pub runtime_sha256: String,
    /// Byte size of the uncompressed runtime file.
    pub runtime_size_bytes: u64,
    /// SPDX licence override for a shared component (for example MIT Silero VAD).
    #[serde(default)]
    pub license: Option<String>,
    /// Attribution override for a shared component.
    #[serde(default)]
    pub attribution: Option<String>,
}

/// One language pack with its pinned files, checksums, and language/script codes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackArtifact {
    /// Pack identifier used in configuration and fetch commands.
    pub id: String,
    /// Uncompressed runtime model file name.
    pub file: String,
    /// Upstream gzip archive file name.
    pub archive: String,
    /// Pinned download URL for the gzip archive.
    pub url: String,
    /// Language codes accepted by this pack, including script variants.
    pub languages: Vec<String>,
    /// SHA-256 of the downloaded gzip archive.
    pub sha256: String,
    /// Byte size of the downloaded gzip archive.
    pub size_bytes: u64,
    /// SHA-256 of the uncompressed runtime model file.
    pub runtime_sha256: String,
    /// Byte size of the uncompressed runtime model file.
    pub runtime_size_bytes: u64,
    /// SPDX licence override for this asset when it differs from the source.
    #[serde(default)]
    pub license: Option<String>,
    /// Attribution override for this asset.
    #[serde(default)]
    pub attribution: Option<String>,
}

/// Pinned catalog of available tinyasr packs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackCatalog {
    /// Catalog schema version.
    pub schema: u32,
    /// Upstream source and licence metadata.
    pub source: ModelSource,
    /// Alternate language tags mapped to a catalog language code.
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// Shared files downloaded with any configured pack.
    pub shared: Vec<SharedArtifact>,
    /// Language packs in deterministic order.
    pub packs: Vec<PackArtifact>,
}

impl PackCatalog {
    /// Loads the built-in catalog pinned to the Apache-2.0 tinyasr commit.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the catalog is malformed.
    pub fn bundled() -> Result<Self, String> {
        Self::parse(BUNDLED_CATALOG)
    }

    /// Parses and validates a catalog JSON document.
    ///
    /// # Errors
    ///
    /// Returns an error when the JSON is invalid or violates the catalog policy.
    pub fn parse(source: &str) -> Result<Self, String> {
        let catalog: Self = serde_json::from_str(source)
            .map_err(|error| format!("invalid catalog JSON: {error}"))?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// Validates the catalog is Apache-2.0, pinned, and internally consistent.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first invalid field.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != 1 {
            return Err(format!(
                "unsupported tinyasr catalog schema {}",
                self.schema
            ));
        }
        if self.source.license != "Apache-2.0" {
            return Err(format!(
                "tinyasr catalog must be Apache-2.0, found '{}'",
                self.source.license
            ));
        }
        if !is_commit(&self.source.commit) {
            return Err(format!(
                "tinyasr catalog commit '{}' must be a full 40-hex upstream commit",
                self.source.commit
            ));
        }
        if self.source.repository.trim().is_empty()
            || self.source.license_url.trim().is_empty()
            || self.source.attribution.trim().is_empty()
        {
            return Err("tinyasr catalog source metadata is incomplete".into());
        }
        if self.source.model_repository.trim().is_empty() || !is_commit(&self.source.model_commit) {
            return Err(
                "tinyasr catalog model_repository/model_commit must pin a full upstream commit"
                    .into(),
            );
        }
        if !self
            .shared
            .iter()
            .any(|file| file.name == "silero_vad.onnx")
        {
            return Err("tinyasr catalog must include shared silero_vad.onnx".into());
        }
        let mut shared_names = BTreeSet::new();
        for file in &self.shared {
            validate_file(
                &file.name,
                &file.archive,
                &file.url,
                &file.sha256,
                file.size_bytes,
                &file.runtime_sha256,
                file.runtime_size_bytes,
            )?;
            if !shared_names.insert(file.name.as_str()) {
                return Err(format!("duplicate shared tinyasr file '{}'", file.name));
            }
        }
        let mut pack_ids = BTreeSet::new();
        let mut all_languages = BTreeSet::new();
        for pack in &self.packs {
            if !is_safe_component(&pack.id) {
                return Err(format!("unsafe tinyasr pack id '{}'", pack.id));
            }
            if !pack_ids.insert(pack.id.as_str()) {
                return Err(format!("duplicate tinyasr pack id '{}'", pack.id));
            }
            if !pack.file.ends_with(".tzf") || !pack.archive.ends_with(".tzf.gz") {
                return Err(format!(
                    "tinyasr pack '{}' must name .tzf and .tzf.gz files",
                    pack.id
                ));
            }
            validate_file(
                &pack.file,
                &pack.archive,
                &pack.url,
                &pack.sha256,
                pack.size_bytes,
                &pack.runtime_sha256,
                pack.runtime_size_bytes,
            )?;
            if pack.languages.is_empty() {
                return Err(format!("tinyasr pack '{}' has no languages", pack.id));
            }
            let mut pack_languages = BTreeSet::new();
            for language in &pack.languages {
                if language.trim().is_empty() || language.contains([',', ';', ' ']) {
                    return Err(format!(
                        "tinyasr pack '{}' has invalid language code '{language}'",
                        pack.id
                    ));
                }
                let normalized = language.to_ascii_lowercase().replace('_', "-");
                if !pack_languages.insert(normalized) {
                    return Err(format!(
                        "tinyasr pack '{}' repeats language '{language}'",
                        pack.id
                    ));
                }
                all_languages.insert(language.to_ascii_lowercase().replace('_', "-"));
            }
        }
        if self.packs.is_empty() {
            return Err("tinyasr catalog has no packs".into());
        }
        for (alias, target) in &self.aliases {
            let normalized = target.to_ascii_lowercase().replace('_', "-");
            if !all_languages.contains(&normalized) {
                return Err(format!(
                    "tinyasr alias '{alias}' targets unknown language '{target}'"
                ));
            }
        }
        Ok(())
    }

    /// Returns a pack entry by id.
    #[must_use]
    pub fn pack(&self, id: &str) -> Option<&PackArtifact> {
        self.packs.iter().find(|pack| pack.id == id)
    }

    /// Verifies a runtime file against its pinned uncompressed SHA-256.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or its digest differs.
    pub fn verify_runtime_file(path: &Path, expected_sha256: &str) -> Result<(), String> {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("cannot read tinyasr file {}: {error}", path.display()))?;
        let actual = hex_digest(&Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(format!(
                "tinyasr checksum mismatch for {}: expected {expected_sha256}, got {actual}",
                path.display()
            ));
        }
        Ok(())
    }
}

fn validate_file(
    name: &str,
    archive: &str,
    url: &str,
    sha256: &str,
    size_bytes: u64,
    runtime_sha256: &str,
    runtime_size_bytes: u64,
) -> Result<(), String> {
    if !is_safe_component(name) || !is_safe_component(archive) {
        return Err(format!("unsafe tinyasr file name '{name}' or '{archive}'"));
    }
    if !url.starts_with("https://") {
        return Err(format!("tinyasr file '{name}' must use an https URL"));
    }
    if !is_sha256(sha256) || !is_sha256(runtime_sha256) {
        return Err(format!(
            "tinyasr file '{name}' sha256 must be 64 lowercase hexadecimal characters"
        ));
    }
    if size_bytes == 0 || runtime_size_bytes == 0 {
        return Err(format!(
            "tinyasr file '{name}' size_bytes must be greater than zero"
        ));
    }
    Ok(())
}

fn is_commit(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn is_safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::PackCatalog;

    #[test]
    fn bundled_catalog_is_pinned_apache_2_and_complete() {
        let catalog = PackCatalog::bundled().unwrap();
        catalog.validate().unwrap();
        assert_eq!(catalog.packs.len(), 38);
        assert_eq!(catalog.source.license, "Apache-2.0");
        assert!(catalog.source.commit.starts_with("ded454f"));
        assert_eq!(
            catalog.source.model_repository,
            "https://huggingface.co/TelegramMessenger/TinyASR"
        );
        assert!(catalog.source.model_commit.starts_with("0b8ad96"));
        assert!(catalog.source.attribution.contains("YODAS v3"));
        assert!(catalog.source.attribution.contains("CC BY 3.0"));
        assert!(catalog.source.attribution.contains("kotib.ai"));
        assert!(
            catalog
                .shared
                .iter()
                .any(|file| file.name == "silero_vad.onnx")
        );
        assert!(catalog.shared.iter().any(|file| file.name == "tinylid.bin"));
        assert!(catalog.packs.iter().all(|pack| {
            pack.url
                .starts_with("https://huggingface.co/TelegramMessenger/TinyASR/resolve/0b8ad96")
        }));
        let serbian = catalog.pack("bg-sr-hr-bs-sl-mk").unwrap();
        assert!(serbian.languages.iter().any(|code| code == "sr"));
        assert!(serbian.languages.iter().any(|code| code == "sr-Latn"));
        let uzbek = catalog.pack("uz").unwrap();
        assert!(uzbek.languages.iter().any(|code| code == "uz-Latn"));
        assert!(uzbek.languages.iter().any(|code| code == "uz-Cyrl"));
        assert_eq!(
            catalog.aliases.get("nn").map(String::as_str),
            Some("no-Nynorsk")
        );
    }

    #[test]
    fn parse_rejects_non_apache_or_malformed_checksums() {
        let source = include_str!("../../../config/tinyasr-models.json");
        let bad = source.replacen("\"license\": \"Apache-2.0\"", "\"license\": \"GPL-3.0\"", 1);
        let error = PackCatalog::parse(&bad).unwrap_err();
        assert!(error.contains("Apache-2.0"), "{error}");

        let bad = source.replacen("\"sha256\": \"", "\"sha256\": \"nothex", 1);
        let error = PackCatalog::parse(&bad).unwrap_err();
        assert!(error.contains("sha256"), "{error}");
    }
}
