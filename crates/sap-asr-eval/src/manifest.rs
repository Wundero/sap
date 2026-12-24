//! Versioned corpus manifests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

/// A versioned set of evaluation recordings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Corpus {
    /// Manifest schema version.
    pub schema: u32,
    /// Immutable corpus version.
    pub version: String,
    /// Recordings and their references.
    pub items: Vec<Item>,
    /// Expected domain and language combinations used to report gaps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
}

/// Expected coverage for a corpus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// Domains expected to have human-verified recordings.
    pub domains: Vec<String>,
    /// Languages expected for each domain.
    pub languages: Vec<String>,
}

/// One recording and its reference text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// Stable identifier within the corpus.
    pub id: String,
    /// Open grouping such as `meetings` or `classrooms`.
    pub domain: String,
    /// Recording or person grouping used for splits and uncertainty estimates.
    pub session: String,
    /// Development or test role.
    pub split: Split,
    /// Whether the media may be redistributed.
    pub access: Access,
    /// Whether the audio was recorded together or assembled from clips.
    pub origin: Origin,
    /// Media location and source.
    pub audio: AudioSource,
    /// How the media was obtained when the download is not a direct audio URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Provenance>,
    /// License evidence for the media and reference.
    pub license: License,
    /// Language-labelled reference turns.
    pub reference: Reference,
}

/// Corpus split role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    /// Used to choose settings and baselines.
    Dev,
    /// Held back for comparisons.
    Test,
}

/// Who can obtain the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Openly licensed and obtainable by anyone.
    Public,
    /// Consented or licensed material with controlled access.
    Restricted,
}

/// How the recording was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Recorded as one continuous piece.
    Natural,
    /// Joined from separately recorded clips.
    Composed,
}

/// Media location and integrity information.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSource {
    /// Path relative to the corpus data directory.
    pub path: String,
    /// Original download location, when available.
    #[serde(default)]
    pub url: Option<String>,
    /// Lower-case hexadecimal SHA-256 digest of the audio file.
    pub sha256: String,
}

/// Human-readable origin for archived or composed media.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// Dataset, archive member, row, or composition description.
    pub description: String,
    /// Reference page for the origin.
    #[serde(default)]
    pub url: String,
}

/// License and attribution evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct License {
    /// Identifier such as an SPDX license expression.
    pub spdx: String,
    /// Where the terms were published.
    #[serde(default)]
    pub url: String,
    /// Required attribution text.
    #[serde(default)]
    pub attribution: String,
}

/// Provenance of reference text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// Checked by a person and usable for quality scores.
    HumanVerified,
    /// Produced by a model and usable only for wiring checks.
    ModelGenerated,
}

/// Reference transcript split into language-labelled turns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    /// How the text was produced.
    pub kind: ReferenceKind,
    /// Ordered reference turns.
    pub segments: Vec<Segment>,
}

/// One contiguous reference turn in a single language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// BCP 47-style language tag.
    pub language: String,
    /// Reference words for the turn.
    pub text: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The manifest could not be read.
    #[error("cannot read corpus manifest: {0}")]
    Io(#[from] std::io::Error),
    /// The manifest is not valid JSON.
    #[error("invalid corpus manifest JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The manifest violates a corpus rule.
    #[error("invalid corpus manifest: {0}")]
    Invalid(String),
}

impl Corpus {
    /// Loads and validates a manifest.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ManifestError> {
        let bytes = std::fs::read(path)?;
        let corpus: Self = serde_json::from_slice(&bytes)?;
        corpus.validate()?;
        Ok(corpus)
    }

    /// Checks manifest rules independent of whether media has been fetched.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema != 1 {
            return Err(invalid(format!(
                "unsupported schema {}; expected 1",
                self.schema
            )));
        }
        if self.version.trim().is_empty() {
            return Err(invalid("version must not be empty"));
        }
        if self.items.is_empty() {
            return Err(invalid("corpus must contain at least one item"));
        }
        if let Some(coverage) = &self.coverage {
            for (name, values) in [
                ("coverage domains", &coverage.domains),
                ("coverage languages", &coverage.languages),
            ] {
                if values.is_empty() || values.iter().any(|value| value.trim().is_empty()) {
                    return Err(invalid(format!("{name} must contain non-empty values")));
                }
                let unique: BTreeSet<&str> = values.iter().map(String::as_str).collect();
                if unique.len() != values.len() {
                    return Err(invalid(format!("{name} must not contain duplicates")));
                }
            }
        }
        let mut ids = BTreeSet::new();
        let mut session_splits = BTreeMap::new();
        for item in &self.items {
            item.validate()?;
            if !ids.insert(&item.id) {
                return Err(invalid(format!("duplicate item id {:?}", item.id)));
            }
            if let Some(existing) = session_splits.insert(item.session.as_str(), item.split)
                && existing != item.split
            {
                return Err(invalid(format!(
                    "session {:?} appears in both dev and test",
                    item.session
                )));
            }
        }
        Ok(())
    }
}

impl Item {
    fn validate(&self) -> Result<(), ManifestError> {
        for (name, value) in [
            ("id", &self.id),
            ("domain", &self.domain),
            ("session", &self.session),
        ] {
            if value.trim().is_empty() {
                return Err(invalid(format!("{name} must not be empty")));
            }
        }
        let audio_path = Path::new(&self.audio.path);
        if audio_path.as_os_str().is_empty()
            || !audio_path.is_relative()
            || audio_path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(invalid(format!(
                "item {:?} has unsafe audio path {:?}",
                self.id, self.audio.path
            )));
        }
        if self.audio.sha256.len() != 64
            || !self
                .audio
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(invalid(format!(
                "item {:?} sha256 must be 64 lower-case hexadecimal characters",
                self.id
            )));
        }
        if let Some(url) = &self.audio.url {
            let parsed = url::Url::parse(url).map_err(|error| {
                invalid(format!("item {:?} has invalid audio URL: {error}", self.id))
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(invalid(format!(
                    "item {:?} audio URL must use http or https",
                    self.id
                )));
            }
        }
        if let Some(source) = &self.source {
            if source.description.trim().is_empty() {
                return Err(invalid(format!(
                    "item {:?} provenance needs a description",
                    self.id
                )));
            }
            if self.access == Access::Public
                && source.url.trim().is_empty()
                && self.audio.url.is_none()
            {
                return Err(invalid(format!(
                    "public item {:?} needs a provenance URL or direct audio URL",
                    self.id
                )));
            }
        } else if self.access == Access::Public && self.audio.url.is_none() {
            return Err(invalid(format!(
                "public item {:?} needs an audio URL or provenance record",
                self.id
            )));
        }
        if self.license.spdx.trim().is_empty() {
            return Err(invalid(format!("item {:?} must name its license", self.id)));
        }
        if self.access == Access::Public {
            if self.license.url.trim().is_empty() || self.license.attribution.trim().is_empty() {
                return Err(invalid(format!(
                    "public item {:?} needs a license URL and attribution",
                    self.id
                )));
            }
            if matches!(
                self.license.spdx.trim(),
                "NOASSERTION" | "UNKNOWN" | "proprietary" | "Proprietary"
            ) {
                return Err(invalid(format!(
                    "public item {:?} cannot use license {:?}",
                    self.id, self.license.spdx
                )));
            }
        }
        if self.reference.segments.is_empty() {
            return Err(invalid(format!(
                "item {:?} needs at least one reference segment",
                self.id
            )));
        }
        for segment in &self.reference.segments {
            if segment.language.trim().is_empty() {
                return Err(invalid(format!(
                    "item {:?} has a reference segment without a language",
                    self.id
                )));
            }
            if segment.text.trim().is_empty() {
                return Err(invalid(format!(
                    "item {:?} has an empty reference segment",
                    self.id
                )));
            }
        }
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> ManifestError {
    ManifestError::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Item {
        Item {
            id: "one".into(),
            domain: "meetings".into(),
            session: "s1".into(),
            split: Split::Test,
            access: Access::Public,
            origin: Origin::Natural,
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: Some("https://example.test/one.wav".into()),
                sha256: "a".repeat(64),
            },
            source: None,
            license: License {
                spdx: "CC-BY-4.0".into(),
                url: "https://example.test/terms".into(),
                attribution: "Example".into(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments: vec![Segment {
                    language: "en".into(),
                    text: "hello".into(),
                }],
            },
        }
    }

    fn corpus(items: Vec<Item>) -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            items,
            coverage: None,
        }
    }

    #[test]
    fn accepts_model_generated_references_for_wiring() {
        let mut item = item();
        item.reference.kind = ReferenceKind::ModelGenerated;
        corpus(vec![item]).validate().unwrap();
    }

    #[test]
    fn rejects_duplicate_ids() {
        let error = corpus(vec![item(), item()]).validate().unwrap_err();
        assert!(error.to_string().contains("duplicate item id"));
    }

    #[test]
    fn rejects_a_session_across_dev_and_test() {
        let first = item();
        let mut second = item();
        second.id = "two".into();
        second.split = Split::Dev;
        let error = corpus(vec![first, second]).validate().unwrap_err();
        assert!(error.to_string().contains("both dev and test"));
    }

    #[test]
    fn rejects_paths_that_escape_the_data_directory() {
        for path in ["../one.wav", "/tmp/one.wav", "a/../../one.wav"] {
            let mut item = item();
            item.audio.path = path.into();
            assert!(corpus(vec![item]).validate().is_err(), "{path}");
        }
    }

    #[test]
    fn public_items_need_reviewable_license_terms() {
        let mut missing_url = item();
        missing_url.license.url.clear();
        assert!(corpus(vec![missing_url]).validate().is_err());

        let mut unknown_license = item();
        unknown_license.license.spdx = "NOASSERTION".into();
        assert!(corpus(vec![unknown_license]).validate().is_err());
    }

    #[test]
    fn archived_public_media_need_a_traceable_source() {
        let mut archived = item();
        archived.audio.url = None;
        archived.source = Some(Provenance {
            description: "dataset row 1".into(),
            url: "https://example.test/dataset".into(),
        });
        corpus(vec![archived.clone()]).validate().unwrap();

        archived.source = Some(Provenance {
            description: "dataset row 1".into(),
            url: String::new(),
        });
        assert!(corpus(vec![archived]).validate().is_err());
    }

    #[test]
    fn restricted_items_may_omit_public_terms() {
        let mut item = item();
        item.access = Access::Restricted;
        item.license.spdx = "LicenseRef-private-consent".into();
        item.license.url.clear();
        item.license.attribution.clear();
        corpus(vec![item]).validate().unwrap();
    }
}
