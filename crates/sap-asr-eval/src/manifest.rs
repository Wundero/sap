//! Versioned corpus manifests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::normalize::normalize;

/// Current manifest schema version.
pub const SCHEMA_VERSION: u32 = 2;

const LEGACY_USES: &[AllowedUse] = &[AllowedUse::Evaluation];

/// A versioned set of evaluation recordings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Corpus {
    /// Manifest schema version.
    pub schema: u32,
    /// Immutable corpus version.
    pub version: String,
    /// Source definitions keyed by identifier. Each source declares allowed uses.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, Source>,
    /// Recordings and their references.
    pub items: Vec<Item>,
    /// Expected domain and language combinations used to report gaps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
    /// Named subsets of item identifiers, such as `quick`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subsets: BTreeMap<String, Vec<String>>,
}

/// Expected coverage for a corpus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// Domains expected to have human-verified recordings.
    pub domains: Vec<String>,
    /// Languages expected for each domain.
    pub languages: Vec<String>,
}

/// A data source and the purposes its licence permits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Purposes allowed for items from this source.
    pub allowed_uses: Vec<AllowedUse>,
}

/// A purpose corpus data may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowedUse {
    /// Measuring systems on the corpus.
    Evaluation,
    /// Choosing weights, thresholds, and other settings.
    Tuning,
    /// Training, fine-tuning, and validation during training.
    Training,
    /// Enrolling or identifying speakers.
    SpeakerIdentification,
}

impl AllowedUse {
    /// Lower-case name used in errors, reports, and command output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Evaluation => "evaluation",
            Self::Tuning => "tuning",
            Self::Training => "training",
            Self::SpeakerIdentification => "speaker_identification",
        }
    }
}

/// Returns whether recorded allowed uses permit a purpose.
///
/// Missing recorded uses permit nothing, so older run files are refused for
/// tuning and training instead of being assumed usable.
#[must_use]
pub fn allows_use(uses: Option<&[AllowedUse]>, purpose: AllowedUse) -> bool {
    uses.is_some_and(|uses| uses.contains(&purpose))
}

/// Items excluded by an allowed-use check, grouped by corpus source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedItems {
    /// Purpose the check applied.
    pub purpose: AllowedUse,
    /// Number of items left out.
    pub items: usize,
    /// Left-out item counts keyed by source identifier.
    pub sources: BTreeMap<String, usize>,
}

impl ExcludedItems {
    fn new(purpose: AllowedUse) -> Self {
        Self {
            purpose,
            items: 0,
            sources: BTreeMap::new(),
        }
    }

    fn add(&mut self, source: Option<&str>) {
        self.items += 1;
        *self
            .sources
            .entry(source.unwrap_or("(unknown source)").to_owned())
            .or_default() += 1;
    }

    /// Returns whether no items were excluded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items == 0
    }

    /// Renders source counts as `source=count` pairs.
    #[must_use]
    pub fn sources_text(&self) -> String {
        self.sources
            .iter()
            .map(|(source, count)| format!("{source}={count}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Renders a one-line human-readable summary.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "excluded {} item(s) not allowed for {} use from source(s): {}",
            self.items,
            self.purpose.as_str(),
            self.sources_text()
        )
    }
}

/// Failure while filtering items by allowed use.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AllowedUseError {
    /// Strict mode refused items whose uses do not include the purpose.
    #[error("strict allowed-use check failed: {}", .0.message())]
    Excluded(ExcludedItems),
    /// No item permitted for the purpose remains.
    #[error(
        "no items remain allowed for {} use{}",
        .purpose.as_str(),
        .excluded.as_ref().map_or_else(String::new, |excluded| format!("; {}", excluded.message()))
    )]
    Empty {
        /// Purpose requested.
        purpose: AllowedUse,
        /// Items left out before the check, when any.
        excluded: Option<ExcludedItems>,
    },
}

/// Allowed uses recorded for one item in a saved run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedUses {
    /// Source identifier the item declared, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Effective allowed uses for the item when the run was recorded.
    #[serde(default)]
    pub allowed_uses: Vec<AllowedUse>,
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
    /// Shared source definition this item belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Purposes allowed for this item. Narrows `source_id`'s list; never widens it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_uses: Option<Vec<AllowedUse>>,
    /// Number of distinct speakers in the recording, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_count: Option<u32>,
    /// Open content tags used for filtering.
    #[serde(default, skip_serializing_if = "Tags::is_empty")]
    pub tags: Tags,
    /// Media location and source.
    pub audio: AudioSource,
    /// How the media was obtained when the download is not a direct audio URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Provenance>,
    /// License evidence for the media and reference.
    pub license: License,
    /// Language-labelled reference turns.
    pub reference: Reference,
    /// Optional key-term evaluation metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyterms: Option<KeytermMetadata>,
}

/// Whether a key-term item speaks its terms or is a distractor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeytermKind {
    /// The reference speaks the declared terms.
    Term,
    /// The reference does not speak the declared terms.
    Distractor,
}

/// One expected key term and its optional alternate spellings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeytermTerm {
    /// Canonical spelling expected for a spoken term.
    pub term: String,
    /// Alternate spellings accepted only when evaluation policy permits them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternates: Vec<String>,
}

/// Key-term metadata for one corpus item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeytermMetadata {
    /// Term-containing clip or distractor.
    pub kind: KeytermKind,
    /// Terms spoken (term clips) or hinted but not spoken (distractors).
    pub terms: Vec<KeytermTerm>,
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

/// Open labels used to filter items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tags {
    /// Additional language tags. Reference segment languages are always included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub language: Vec<String>,
    /// Length bucket such as `short`, `medium`, or `long`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<String>,
    /// Noise condition such as `clean`, `noisy`, or `distant`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise: Option<String>,
    /// Additional audio format tags. The primary and variant formats are always included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub format: Vec<String>,
    /// Other open tag dimensions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Vec<String>>,
}

impl Tags {
    /// Returns whether no tags are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.language.is_empty()
            && self.length.is_none()
            && self.noise.is_none()
            && self.format.is_empty()
            && self.extra.is_empty()
    }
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
    /// Derived recordings generated from the primary file, keyed by variant name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variants: BTreeMap<String, AudioVariant>,
}

/// One derived audio variant generated from the primary file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioVariant {
    /// Path relative to the corpus data directory.
    pub path: String,
    /// Download location, when the variant is not generated locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Lower-case hexadecimal SHA-256 digest of the file.
    pub sha256: String,
    /// Format label such as `webm_opus`, `mp3`, or `wav`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Sample rate in hertz, when relevant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate_hz: Option<u32>,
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
    /// Inline reference turns. Empty when the text lives in `file`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<Segment>,
    /// Fetchable reference file used instead of committing restricted text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ReferenceFile>,
}

/// A reference text file fetched alongside the audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceFile {
    /// Path relative to the corpus data directory.
    pub path: String,
    /// Download location, when the file is not generated locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Lower-case hexadecimal SHA-256 digest of the file.
    pub sha256: String,
}

impl Reference {
    /// Returns whether the reference has inline text.
    #[must_use]
    pub fn has_inline_text(&self) -> bool {
        !self.segments.is_empty()
    }
}

/// One contiguous reference turn in a single language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// BCP 47-style language tag.
    pub language: String,
    /// Reference words for the turn.
    pub text: String,
    /// Speaker label for the turn, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// Turn start offset in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<u64>,
    /// Turn end offset in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
    /// Optional word-level timings for the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<WordTiming>>,
}

/// One reference word with its timing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordTiming {
    /// Reference word text.
    pub text: String,
    /// Word start offset in milliseconds.
    pub start_ms: u64,
    /// Word end offset in milliseconds.
    pub end_ms: u64,
}

/// Filter selecting a subset of corpus items.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemFilter {
    /// Match any reference or item language tag.
    pub language: Option<String>,
    /// Match the `length` tag.
    pub length: Option<String>,
    /// Match the known speaker count.
    pub speaker_count: Option<u32>,
    /// Match the `noise` tag.
    pub noise: Option<String>,
    /// Match any audio format tag, including variants.
    pub format: Option<String>,
    /// Restrict to a named subset such as `quick`.
    pub subset: Option<String>,
    /// Match any tag dimension by key and value.
    pub extra: BTreeMap<String, String>,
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
        Self::load_with_commit(path).map(|(corpus, _)| corpus)
    }

    /// Loads and validates a manifest, returning its content commit digest.
    ///
    /// The commit is the SHA-256 of the exact manifest bytes. Saved runs record
    /// it so evaluation gates can require both sides to use the same immutable
    /// golden-set commit even if the manifest version is reused accidentally.
    pub fn load_with_commit(path: impl AsRef<Path>) -> Result<(Self, String), ManifestError> {
        let bytes = std::fs::read(path)?;
        let commit = sha256_hex(&bytes);
        let corpus: Self = serde_json::from_slice(&bytes)?;
        corpus.validate()?;
        Ok((corpus, commit))
    }

    /// Validates that this manifest is a golden evaluation set.
    ///
    /// Golden sets may contain only permissively licensed or clearly synthetic
    /// audio. Every item must name its provenance and attribution, must be
    /// allowed for evaluation, and clinical/therapy items must be synthetic or
    /// acted rather than real patient recordings.
    pub fn validate_golden(&self) -> Result<(), ManifestError> {
        self.validate()?;
        if self.schema != SCHEMA_VERSION {
            return Err(invalid(format!(
                "golden set manifest must use schema {SCHEMA_VERSION}"
            )));
        }
        for item in &self.items {
            if !self.item_allows(item, AllowedUse::Evaluation) {
                return Err(invalid(format!(
                    "golden item {:?} must allow evaluation use",
                    item.id
                )));
            }
            let synthetic = synthetic_item(item);
            if !is_permissive_license(&item.license.spdx) {
                return Err(invalid(format!(
                    "golden item {:?} must use a permissive license or synthetic audio, got {:?}",
                    item.id, item.license.spdx
                )));
            }
            if item.license.attribution.trim().is_empty() {
                return Err(invalid(format!(
                    "golden item {:?} must include attribution",
                    item.id
                )));
            }
            if !synthetic && item.license.url.trim().is_empty() {
                return Err(invalid(format!(
                    "golden item {:?} must include a license URL",
                    item.id
                )));
            }
            let source = item.source.as_ref().ok_or_else(|| {
                invalid(format!(
                    "golden item {:?} must include a source record",
                    item.id
                ))
            })?;
            if source.description.trim().is_empty() {
                return Err(invalid(format!(
                    "golden item {:?} source description must not be empty",
                    item.id
                )));
            }
            if !synthetic && source.url.trim().is_empty() && item.audio.url.is_none() {
                return Err(invalid(format!(
                    "golden item {:?} must include a source URL",
                    item.id
                )));
            }
            if matches!(item.domain.as_str(), "therapy" | "clinical" | "medical")
                && !acted_or_synthetic_item(item)
            {
                return Err(invalid(format!(
                    "golden item {:?} clinical audio must be synthetic or acted, never real patient data",
                    item.id
                )));
            }
        }
        Ok(())
    }

    /// Returns the manifest content commit digest for this in-memory corpus.
    pub fn commit_hex(&self) -> Result<String, ManifestError> {
        let bytes = serde_json::to_vec(self)?;
        Ok(sha256_hex(&bytes))
    }

    /// Loads fetchable reference files into their items.
    pub fn resolve_references(&self, data_dir: impl AsRef<Path>) -> Result<Self, ManifestError> {
        let data_dir = data_dir.as_ref();
        let mut resolved = self.clone();
        for item in &mut resolved.items {
            let Some(file) = &item.reference.file else {
                continue;
            };
            if item.reference.has_inline_text() {
                continue;
            }
            let path = data_dir.join(&file.path);
            let bytes = std::fs::read(&path).map_err(|error| {
                invalid(format!(
                    "item {:?} cannot read reference file {:?}: {error}",
                    item.id, file.path
                ))
            })?;
            let actual = sha256_hex(&bytes);
            if actual != file.sha256 {
                return Err(invalid(format!(
                    "item {:?} reference checksum mismatch: expected {}, got {actual}",
                    item.id, file.sha256
                )));
            }
            let content: ReferenceFileContent = serde_json::from_slice(&bytes)?;
            item.reference.segments = content.segments;
            item.reference.file = None;
        }
        resolved.validate()?;
        Ok(resolved)
    }

    /// Returns the effective allowed uses for an item.
    #[must_use]
    pub fn allowed_uses<'a>(&'a self, item: &'a Item) -> &'a [AllowedUse] {
        if let Some(uses) = &item.allowed_uses {
            return uses;
        }
        if let Some(id) = &item.source_id
            && let Some(source) = self.sources.get(id)
        {
            return &source.allowed_uses;
        }
        if self.schema == 1 { LEGACY_USES } else { &[] }
    }

    /// Returns whether an item is permitted for a purpose.
    #[must_use]
    pub fn item_allows(&self, item: &Item, purpose: AllowedUse) -> bool {
        allows_use(Some(self.allowed_uses(item)), purpose)
    }

    /// Captures effective allowed uses for every item in the corpus.
    #[must_use]
    pub fn recorded_uses(&self) -> BTreeMap<String, RecordedUses> {
        self.items
            .iter()
            .map(|item| {
                (
                    item.id.clone(),
                    RecordedUses {
                        source_id: item.source_id.clone(),
                        allowed_uses: self.allowed_uses(item).to_vec(),
                    },
                )
            })
            .collect()
    }

    /// Returns a copy containing only items permitted for a purpose.
    ///
    /// Excluded items are summarized by source. In strict mode any excluded
    /// item fails; always fails when no item remains.
    pub fn filter_allowed(
        &self,
        purpose: AllowedUse,
        strict: bool,
    ) -> Result<(Self, Option<ExcludedItems>), AllowedUseError> {
        let (items, excluded) =
            filter_items(self.items.iter().cloned(), purpose, strict, |item| {
                (self.item_allows(item, purpose), item.source_id.clone())
            })?;
        Ok((
            Self {
                items,
                ..self.clone()
            },
            excluded,
        ))
    }

    /// Returns a filtered copy of the corpus.
    pub fn filtered(&self, filter: &ItemFilter) -> Result<Self, ManifestError> {
        self.validate()?;
        let subset = match &filter.subset {
            Some(name) => Some(
                self.subsets
                    .get(name)
                    .ok_or_else(|| invalid(format!("unknown corpus subset {name:?}")))?,
            ),
            None => None,
        };
        let items: Vec<Item> = self
            .items
            .iter()
            .filter(|item| subset.is_none_or(|ids| ids.contains(&item.id)))
            .filter(|item| filter.matches(item))
            .cloned()
            .collect();
        let retained: BTreeSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        let subsets = self
            .subsets
            .iter()
            .filter_map(|(name, ids)| {
                let kept: Vec<String> = ids
                    .iter()
                    .filter(|id| retained.contains(id.as_str()))
                    .cloned()
                    .collect();
                (!kept.is_empty()).then(|| (name.clone(), kept))
            })
            .collect();
        let filtered = Self {
            items,
            subsets,
            ..self.clone()
        };
        filtered.validate()?;
        Ok(filtered)
    }

    /// Checks manifest rules independent of whether media has been fetched.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema != 1 && self.schema != SCHEMA_VERSION {
            return Err(invalid(format!(
                "unsupported schema {}; expected 1 or {SCHEMA_VERSION}",
                self.schema
            )));
        }
        if self.version.trim().is_empty() {
            return Err(invalid("version must not be empty"));
        }
        if self.items.is_empty() {
            return Err(invalid("corpus must contain at least one item"));
        }
        for (id, source) in &self.sources {
            if id.trim().is_empty() {
                return Err(invalid("source id must not be empty"));
            }
            if source.allowed_uses.is_empty() {
                return Err(invalid(format!("source {id:?} must list allowed_uses")));
            }
            if !all_unique(&source.allowed_uses) {
                return Err(invalid(format!("source {id:?} repeats an allowed use")));
            }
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
            self.validate_item(item)?;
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
        for (name, item_ids) in &self.subsets {
            if name.trim().is_empty() {
                return Err(invalid("subset name must not be empty"));
            }
            if item_ids.is_empty() {
                return Err(invalid(format!("subset {name:?} must not be empty")));
            }
            let mut seen = BTreeSet::new();
            for id in item_ids {
                if !ids.contains(id) {
                    return Err(invalid(format!(
                        "subset {name:?} references unknown item {id:?}"
                    )));
                }
                if !seen.insert(id) {
                    return Err(invalid(format!("subset {name:?} repeats item {id:?}")));
                }
            }
        }
        Ok(())
    }

    fn validate_item(&self, item: &Item) -> Result<(), ManifestError> {
        item.validate()?;
        if let Some(uses) = &item.allowed_uses
            && !all_unique(uses)
        {
            return Err(invalid(format!(
                "item {:?} repeats an allowed use",
                item.id
            )));
        }
        match &item.source_id {
            Some(source_id) => {
                if source_id.trim().is_empty() {
                    return Err(invalid(format!(
                        "item {:?} source_id must not be empty",
                        item.id
                    )));
                }
                let source = self.sources.get(source_id).ok_or_else(|| {
                    invalid(format!(
                        "item {:?} references unknown source {source_id:?}",
                        item.id
                    ))
                })?;
                if let Some(uses) = &item.allowed_uses
                    && let Some(widened) =
                        uses.iter().find(|use_| !source.allowed_uses.contains(use_))
                {
                    return Err(invalid(format!(
                        "item {:?} allowed_uses widens source {source_id:?} with {widened:?}",
                        item.id
                    )));
                }
            }
            None if self.schema == SCHEMA_VERSION => {
                return Err(invalid(format!(
                    "item {:?} needs a source_id in schema {SCHEMA_VERSION}",
                    item.id
                )));
            }
            None => {}
        }
        if let Some(count) = item.speaker_count
            && count == 0
        {
            return Err(invalid(format!(
                "item {:?} speaker_count must be positive",
                item.id
            )));
        }
        let speakers: BTreeSet<&str> = item
            .reference
            .segments
            .iter()
            .filter_map(|segment| segment.speaker.as_deref())
            .collect();
        if let Some(count) = item.speaker_count
            && u32::try_from(speakers.len()).unwrap_or(u32::MAX) > count
        {
            return Err(invalid(format!(
                "item {:?} has {} speaker labels but speaker_count is {count}",
                item.id,
                speakers.len()
            )));
        }
        Ok(())
    }
}

impl Item {
    /// Effective language tags for this item.
    #[must_use]
    pub fn languages(&self) -> BTreeSet<String> {
        self.reference
            .segments
            .iter()
            .map(|segment| segment.language.clone())
            .chain(self.tags.language.iter().cloned())
            .collect()
    }

    /// Effective audio format tags, including variants and sample rates.
    #[must_use]
    pub fn formats(&self) -> BTreeSet<String> {
        let mut formats: BTreeSet<String> = self.tags.format.iter().cloned().collect();
        insert_format(&mut formats, &self.audio.path);
        for (name, variant) in &self.audio.variants {
            formats.insert(name.clone());
            if let Some(format) = &variant.format {
                formats.insert(format.clone());
            }
            insert_format(&mut formats, &variant.path);
            if let Some(rate) = variant.sample_rate_hz {
                formats.insert(format!("{rate}hz"));
                if rate % 1000 == 0 {
                    formats.insert(format!("{}khz", rate / 1000));
                }
            }
        }
        formats
    }

    /// Values of a tag dimension used for generic filtering.
    #[must_use]
    pub fn tag_values(&self, key: &str) -> Vec<String> {
        match key {
            "language" => self.languages().into_iter().collect(),
            "length" => self.tags.length.iter().cloned().collect(),
            "speaker_count" => self
                .speaker_count
                .map(|count| count.to_string())
                .into_iter()
                .collect(),
            "noise" => self.tags.noise.iter().cloned().collect(),
            "format" => self.formats().into_iter().collect(),
            other => self.tags.extra.get(other).cloned().unwrap_or_default(),
        }
    }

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
        validate_audio_path(&self.id, "audio", &self.audio.path)?;
        validate_sha256(&self.id, "audio", &self.audio.sha256)?;
        if let Some(url) = &self.audio.url {
            validate_url(&self.id, "audio", url)?;
        }
        for (name, variant) in &self.audio.variants {
            if name.trim().is_empty() {
                return Err(invalid(format!(
                    "item {:?} has an unnamed audio variant",
                    self.id
                )));
            }
            validate_audio_path(&self.id, &format!("variant {name:?}"), &variant.path)?;
            validate_sha256(&self.id, &format!("variant {name:?}"), &variant.sha256)?;
            if let Some(url) = &variant.url {
                validate_url(&self.id, &format!("variant {name:?}"), url)?;
            }
            if variant.sample_rate_hz == Some(0) {
                return Err(invalid(format!(
                    "item {:?} variant {name:?} sample_rate_hz must be positive",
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
        if self.reference.segments.is_empty() && self.reference.file.is_none() {
            return Err(invalid(format!(
                "item {:?} needs at least one reference segment or a reference file",
                self.id
            )));
        }
        if let Some(file) = &self.reference.file {
            validate_audio_path(&self.id, "reference", &file.path)?;
            validate_sha256(&self.id, "reference", &file.sha256)?;
            if let Some(url) = &file.url {
                validate_url(&self.id, "reference", url)?;
            }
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
            validate_segment_timing(&self.id, segment)?;
        }
        validate_tags(&self.id, &self.tags)?;
        if let Some(keyterms) = &self.keyterms {
            validate_keyterms_metadata(&self.id, keyterms, &self.reference)?;
        }
        if matches!(self.domain.as_str(), "therapy" | "clinical" | "medical")
            && !therapy_source_permitted(&self.tags)
        {
            return Err(invalid(format!(
                "item {:?} therapy-style audio must be synthetic, acted, or explicitly permitted",
                self.id
            )));
        }
        Ok(())
    }
}

fn therapy_source_permitted(tags: &Tags) -> bool {
    const ALLOWED: &[&str] = &[
        "synthetic",
        "acted",
        "acted_mock",
        "permitted",
        "explicit_permission",
    ];
    ["recording_source", "audio_origin", "consent"]
        .iter()
        .any(|key| {
            tags.extra
                .get(*key)
                .is_some_and(|values| values.iter().any(|value| ALLOWED.contains(&value.as_str())))
        })
}

/// Permissive content/data licenses accepted for golden-set audio.
pub const PERMISSIVE_GOLDEN_LICENSES: &[&str] = &[
    "CC0-1.0",
    "CC-BY-3.0",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "LicenseRef-synthetic",
];

/// Returns whether an SPDX identifier is accepted for golden-set audio.
#[must_use]
pub fn is_permissive_license(spdx: &str) -> bool {
    let trimmed = spdx.trim();
    PERMISSIVE_GOLDEN_LICENSES.contains(&trimmed) || trimmed.starts_with("LicenseRef-synthetic-")
}

fn synthetic_item(item: &Item) -> bool {
    item.license.spdx.trim().starts_with("LicenseRef-synthetic")
        || item
            .tags
            .extra
            .get("synthetic")
            .is_some_and(|values| !values.is_empty())
        || acted_or_synthetic_item(item)
}

fn acted_or_synthetic_item(item: &Item) -> bool {
    const ALLOWED: &[&str] = &["synthetic", "acted", "acted_mock"];
    ["recording_source", "audio_origin", "consent"]
        .iter()
        .any(|key| {
            item.tags
                .extra
                .get(*key)
                .is_some_and(|values| values.iter().any(|value| ALLOWED.contains(&value.as_str())))
        })
        || item
            .tags
            .extra
            .get("synthetic")
            .is_some_and(|values| !values.is_empty())
}

impl ItemFilter {
    /// Returns whether an item matches every set filter field.
    #[must_use]
    pub fn matches(&self, item: &Item) -> bool {
        self.language
            .as_ref()
            .is_none_or(|language| item.languages().contains(language))
            && self
                .length
                .as_ref()
                .is_none_or(|length| item.tags.length.as_ref() == Some(length))
            && self
                .speaker_count
                .is_none_or(|count| item.speaker_count == Some(count))
            && self
                .noise
                .as_ref()
                .is_none_or(|noise| item.tags.noise.as_ref() == Some(noise))
            && self
                .format
                .as_ref()
                .is_none_or(|format| item.formats().contains(format))
            && self.extra.iter().all(|(key, value)| {
                item.tag_values(key)
                    .iter()
                    .any(|candidate| candidate == value)
            })
    }
}

#[derive(Debug, Deserialize)]
struct ReferenceFileContent {
    #[serde(default)]
    segments: Vec<Segment>,
}

fn validate_segment_timing(id: &str, segment: &Segment) -> Result<(), ManifestError> {
    match (segment.start_ms, segment.end_ms) {
        (Some(start), Some(end)) if start > end => {
            return Err(invalid(format!(
                "item {id:?} has a reference turn ending before it starts"
            )));
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(invalid(format!(
                "item {id:?} has a reference turn with only one of start_ms and end_ms"
            )));
        }
        _ => {}
    }
    if let Some(words) = &segment.words {
        if words.is_empty() {
            return Err(invalid(format!(
                "item {id:?} has an empty word timing list"
            )));
        }
        for word in words {
            if word.text.trim().is_empty() {
                return Err(invalid(format!(
                    "item {id:?} has a timed word without text"
                )));
            }
            if word.start_ms > word.end_ms {
                return Err(invalid(format!(
                    "item {id:?} has a word ending before it starts"
                )));
            }
            if let (Some(start), Some(end)) = (segment.start_ms, segment.end_ms)
                && (word.start_ms < start || word.end_ms > end)
            {
                return Err(invalid(format!(
                    "item {id:?} has a word outside its reference turn"
                )));
            }
        }
    }
    Ok(())
}

fn validate_keyterms_metadata(
    id: &str,
    keyterms: &KeytermMetadata,
    reference: &Reference,
) -> Result<(), ManifestError> {
    if keyterms.terms.is_empty() {
        return Err(invalid(format!(
            "item {id:?} keyterms.terms must not be empty"
        )));
    }
    if keyterms.terms.len() > sap_domain::MAX_KEYTERMS {
        return Err(invalid(format!(
            "item {id:?} has more than {} keyterms",
            sap_domain::MAX_KEYTERMS
        )));
    }
    let mut seen = BTreeSet::new();
    let mut total_chars = 0_usize;
    for entry in &keyterms.terms {
        let term = entry.term.trim();
        if term.is_empty() {
            return Err(invalid(format!("item {id:?} has an empty keyterm")));
        }
        let length = entry.term.chars().count();
        if length > sap_domain::MAX_KEYTERM_CHARS {
            return Err(invalid(format!(
                "item {id:?} keyterm exceeds character limit"
            )));
        }
        total_chars += length;
        let normalized = term.to_lowercase();
        if !seen.insert(normalized.clone()) {
            return Err(invalid(format!("item {id:?} repeats a keyterm")));
        }
        let mut alternates_seen = BTreeSet::new();
        for alternate in &entry.alternates {
            let alternate_trimmed = alternate.trim();
            if alternate_trimmed.is_empty() {
                return Err(invalid(format!(
                    "item {id:?} has an empty alternate keyterm spelling"
                )));
            }
            let length = alternate.chars().count();
            if length > sap_domain::MAX_KEYTERM_CHARS {
                return Err(invalid(format!(
                    "item {id:?} alternate keyterm spelling exceeds character limit"
                )));
            }
            total_chars += length;
            let normalized_alternate = alternate_trimmed.to_lowercase();
            if normalized_alternate == normalized {
                return Err(invalid(format!(
                    "item {id:?} repeats a keyterm as its alternate spelling"
                )));
            }
            if !alternates_seen.insert(normalized_alternate) {
                return Err(invalid(format!(
                    "item {id:?} repeats an alternate keyterm spelling"
                )));
            }
        }
        if total_chars > sap_domain::MAX_KEYTERMS_TOTAL_CHARS {
            return Err(invalid(format!(
                "item {id:?} keyterms total length exceeds {} characters",
                sap_domain::MAX_KEYTERMS_TOTAL_CHARS
            )));
        }
        if keyterms.kind == KeytermKind::Distractor
            && (reference_contains_term(reference, &entry.term)
                || entry
                    .alternates
                    .iter()
                    .any(|alternate| reference_contains_term(reference, alternate)))
        {
            return Err(invalid(format!(
                "item {id:?} is a distractor but its reference speaks keyterm {:?}",
                entry.term
            )));
        }
    }
    Ok(())
}

fn reference_contains_term(reference: &Reference, term: &str) -> bool {
    reference.segments.iter().any(|segment| {
        let haystack = normalize(&segment.text, &segment.language);
        let needle = normalize(term, &segment.language);
        !needle.is_empty()
            && haystack.len() >= needle.len()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle.as_slice())
    })
}

fn validate_tags(id: &str, tags: &Tags) -> Result<(), ManifestError> {
    for (name, values) in [("language", &tags.language), ("format", &tags.format)] {
        if values.iter().any(|value| value.trim().is_empty()) {
            return Err(invalid(format!("item {id:?} has an empty {name} tag")));
        }
        let unique: BTreeSet<&str> = values.iter().map(String::as_str).collect();
        if unique.len() != values.len() {
            return Err(invalid(format!("item {id:?} repeats a {name} tag")));
        }
    }
    for (name, value) in [("length", &tags.length), ("noise", &tags.noise)] {
        if value.as_ref().is_some_and(|value| value.trim().is_empty()) {
            return Err(invalid(format!("item {id:?} has an empty {name} tag")));
        }
    }
    for (key, values) in &tags.extra {
        if key.trim().is_empty() || values.is_empty() || values.iter().any(|v| v.trim().is_empty())
        {
            return Err(invalid(format!(
                "item {id:?} has an invalid extra tag {key:?}"
            )));
        }
    }
    Ok(())
}

fn validate_audio_path(id: &str, kind: &str, path: &str) -> Result<(), ManifestError> {
    let parsed = Path::new(path);
    if parsed.as_os_str().is_empty()
        || !parsed.is_relative()
        || parsed
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(invalid(format!(
            "item {id:?} has unsafe {kind} path {path:?}"
        )));
    }
    Ok(())
}

fn validate_sha256(id: &str, kind: &str, digest: &str) -> Result<(), ManifestError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(format!(
            "item {id:?} {kind} sha256 must be 64 lower-case hexadecimal characters"
        )));
    }
    Ok(())
}

fn validate_url(id: &str, kind: &str, url: &str) -> Result<(), ManifestError> {
    let parsed = url::Url::parse(url)
        .map_err(|error| invalid(format!("item {id:?} has invalid {kind} URL: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid(format!(
            "item {id:?} {kind} URL must use http or https"
        )));
    }
    Ok(())
}

fn insert_format(formats: &mut BTreeSet<String>, path: &str) {
    if let Some(extension) = Path::new(path).extension().and_then(|ext| ext.to_str()) {
        formats.insert(extension.to_ascii_lowercase());
    }
}

fn all_unique<T: Eq + std::hash::Hash>(values: &[T]) -> bool {
    let unique: std::collections::HashSet<&T> = values.iter().collect();
    unique.len() == values.len()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

pub(crate) fn filter_items<T>(
    items: impl Iterator<Item = T>,
    purpose: AllowedUse,
    strict: bool,
    mut classify: impl FnMut(&T) -> (bool, Option<String>),
) -> Result<(Vec<T>, Option<ExcludedItems>), AllowedUseError> {
    let mut excluded = ExcludedItems::new(purpose);
    let mut kept = Vec::new();
    for item in items {
        let (allowed, source) = classify(&item);
        if allowed {
            kept.push(item);
        } else {
            excluded.add(source.as_deref());
        }
    }
    if strict && !excluded.is_empty() {
        return Err(AllowedUseError::Excluded(excluded));
    }
    if kept.is_empty() {
        return Err(AllowedUseError::Empty {
            purpose,
            excluded: (!excluded.is_empty()).then_some(excluded),
        });
    }
    Ok((kept, (!excluded.is_empty()).then_some(excluded)))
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
            source_id: None,
            allowed_uses: None,
            speaker_count: None,
            tags: Tags::default(),
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: Some("https://example.test/one.wav".into()),
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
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
                    speaker: None,
                    start_ms: None,
                    end_ms: None,
                    words: None,
                }],
                file: None,
            },

            keyterms: None,
        }
    }

    fn corpus(items: Vec<Item>) -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items,
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn sourced_item() -> Item {
        let mut item = item();
        item.source_id = Some("fleurs".into());
        item
    }

    fn sourced_corpus(items: Vec<Item>) -> Corpus {
        Corpus {
            schema: SCHEMA_VERSION,
            version: "v2".into(),
            sources: BTreeMap::from([(
                "fleurs".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            )]),
            items,
            coverage: None,
            subsets: BTreeMap::new(),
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

    #[test]
    fn legacy_schema_one_manifests_still_validate() {
        let mut item = item();
        item.source_id = None;
        let corpus = corpus(vec![item.clone()]);
        corpus.validate().unwrap();
        assert_eq!(corpus.allowed_uses(&item), LEGACY_USES);
        assert!(corpus.item_allows(&item, AllowedUse::Evaluation));
        assert!(!corpus.item_allows(&item, AllowedUse::Tuning));
    }

    #[test]
    fn speaker_turns_timings_count_and_word_times_are_optional_but_validated() {
        let mut timed = sourced_item();
        timed.speaker_count = Some(1);
        timed.reference.segments[0] = Segment {
            language: "en".into(),
            text: "hello world".into(),
            speaker: Some("spk-a".into()),
            start_ms: Some(100),
            end_ms: Some(500),
            words: Some(vec![
                WordTiming {
                    text: "hello".into(),
                    start_ms: 100,
                    end_ms: 250,
                },
                WordTiming {
                    text: "world".into(),
                    start_ms: 300,
                    end_ms: 500,
                },
            ]),
        };
        sourced_corpus(vec![timed.clone()]).validate().unwrap();

        let mut bad_turn = timed.clone();
        bad_turn.reference.segments[0].end_ms = Some(50);
        assert!(sourced_corpus(vec![bad_turn]).validate().is_err());

        let mut bad_word = timed.clone();
        bad_word.reference.segments[0].words = Some(vec![WordTiming {
            text: "hello".into(),
            start_ms: 200,
            end_ms: 900,
        }]);
        assert!(sourced_corpus(vec![bad_word]).validate().is_err());

        let mut too_few_speakers = timed;
        too_few_speakers.speaker_count = Some(0);
        assert!(sourced_corpus(vec![too_few_speakers]).validate().is_err());
    }

    #[test]
    fn missing_speaker_details_are_allowed() {
        sourced_corpus(vec![sourced_item()]).validate().unwrap();
    }

    #[test]
    fn sources_require_allowed_uses_and_items_only_narrow_them() {
        let mut no_list = sourced_corpus(vec![sourced_item()]);
        no_list
            .sources
            .get_mut("fleurs")
            .unwrap()
            .allowed_uses
            .clear();
        let error = no_list.validate().unwrap_err();
        assert!(error.to_string().contains("allowed_uses"));

        let mut missing_source = sourced_corpus(vec![sourced_item()]);
        missing_source.items[0].source_id = Some("unknown".into());
        assert!(missing_source.validate().is_err());

        let mut narrow = sourced_item();
        narrow.allowed_uses = Some(vec![AllowedUse::Evaluation]);
        let corpus = sourced_corpus(vec![narrow.clone()]);
        corpus.validate().unwrap();
        assert_eq!(corpus.allowed_uses(&narrow), &[AllowedUse::Evaluation]);
        assert!(!corpus.item_allows(&narrow, AllowedUse::Tuning));

        let mut widen = sourced_item();
        widen.allowed_uses = Some(vec![AllowedUse::Training]);
        let error = sourced_corpus(vec![widen]).validate().unwrap_err();
        assert!(error.to_string().contains("widens"));
    }

    #[test]
    fn allowed_use_check_covers_every_purpose_and_missing_values() {
        let all = [
            AllowedUse::Evaluation,
            AllowedUse::Tuning,
            AllowedUse::Training,
            AllowedUse::SpeakerIdentification,
        ];
        for purpose in all {
            assert!(allows_use(Some(&all), purpose));
            assert_eq!(
                allows_use(Some(&[AllowedUse::Evaluation]), purpose),
                purpose == AllowedUse::Evaluation
            );
            assert!(!allows_use(None, purpose));
            assert!(!allows_use(Some(&[]), purpose));
        }
        let mut corpus = sourced_corpus(vec![sourced_item()]);
        corpus.sources.get_mut("fleurs").unwrap().allowed_uses = all.to_vec();
        let recorded = corpus.recorded_uses();
        assert_eq!(recorded["one"].allowed_uses, all);
    }

    #[test]
    fn filtering_allowed_uses_counts_sources_supports_strict_and_refuses_empty_results() {
        let mut open = sourced_item();
        open.id = "open".into();
        open.session = "s1".into();
        let mut eval_only = sourced_item();
        eval_only.id = "eval-only".into();
        eval_only.session = "s2".into();
        let mut tuning_only = sourced_item();
        tuning_only.id = "tuning-only".into();
        tuning_only.session = "s3".into();
        let mut narrowed = sourced_item();
        narrowed.id = "narrowed".into();
        narrowed.session = "s4".into();
        narrowed.allowed_uses = Some(Vec::new());
        let mut corpus = sourced_corpus(vec![open, eval_only, tuning_only, narrowed]);
        corpus.sources.get_mut("fleurs").unwrap().allowed_uses = vec![
            AllowedUse::Evaluation,
            AllowedUse::Tuning,
            AllowedUse::Training,
            AllowedUse::SpeakerIdentification,
        ];
        corpus.sources.insert(
            "eval_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Evaluation],
            },
        );
        corpus.sources.insert(
            "tuning_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Tuning],
            },
        );
        corpus.items[1].source_id = Some("eval_only".into());
        corpus.items[2].source_id = Some("tuning_only".into());
        corpus.validate().unwrap();

        let (evaluation, excluded) = corpus
            .filter_allowed(AllowedUse::Evaluation, false)
            .unwrap();
        assert_eq!(
            evaluation
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["open", "eval-only"]
        );
        let excluded = excluded.unwrap();
        assert_eq!(excluded.purpose, AllowedUse::Evaluation);
        assert_eq!(excluded.items, 2);
        assert_eq!(excluded.sources["tuning_only"], 1);
        assert_eq!(excluded.sources["fleurs"], 1);
        assert!(excluded.message().contains("tuning_only=1"));

        let error = corpus
            .filter_allowed(AllowedUse::Evaluation, true)
            .unwrap_err();
        assert!(matches!(error, AllowedUseError::Excluded(_)));
        assert!(error.to_string().contains("strict"));
        assert!(error.to_string().contains("tuning_only"));

        for (purpose, expected) in [
            (AllowedUse::Tuning, vec!["open", "tuning-only"]),
            (AllowedUse::Training, vec!["open"]),
            (AllowedUse::SpeakerIdentification, vec!["open"]),
        ] {
            let (filtered, _) = corpus.filter_allowed(purpose, false).unwrap();
            assert_eq!(
                filtered
                    .items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>(),
                expected,
                "{}",
                purpose.as_str()
            );
        }

        let mut only_tuning = sourced_corpus(vec![sourced_item()]);
        only_tuning.sources.get_mut("fleurs").unwrap().allowed_uses = vec![AllowedUse::Tuning];
        let error = only_tuning
            .filter_allowed(AllowedUse::Evaluation, false)
            .unwrap_err();
        assert!(matches!(error, AllowedUseError::Empty { .. }));
        assert!(error.to_string().contains("evaluation"));
        assert!(error.to_string().contains("fleurs"));
    }

    #[test]
    fn legacy_manifests_allow_evaluation_only() {
        let corpus = corpus(vec![item()]);
        let (filtered, excluded) = corpus.filter_allowed(AllowedUse::Evaluation, true).unwrap();
        assert_eq!(filtered.items.len(), 1);
        assert!(excluded.is_none());
        let error = corpus
            .filter_allowed(AllowedUse::Tuning, false)
            .unwrap_err();
        assert!(matches!(error, AllowedUseError::Empty { .. }));
        assert!(error.to_string().contains("tuning"));
    }

    #[test]
    fn schema_two_requires_a_source_reference() {
        let mut item = item();
        item.source_id = None;
        let corpus = sourced_corpus(vec![item]);
        assert!(corpus.validate().is_err());
    }

    #[test]
    fn tags_and_filters_select_items_and_named_subsets() {
        let mut short_clean = sourced_item();
        short_clean.id = "short".into();
        short_clean.speaker_count = Some(1);
        short_clean.tags = Tags {
            length: Some("short".into()),
            noise: Some("clean".into()),
            ..Tags::default()
        };
        let mut long_noisy = sourced_item();
        long_noisy.id = "long".into();
        long_noisy.session = "s2".into();
        long_noisy.speaker_count = Some(3);
        long_noisy.audio.path = "audio/two.webm".into();
        long_noisy.audio.variants = BTreeMap::from([(
            "mp3".into(),
            AudioVariant {
                path: "audio/two.mp3".into(),
                url: None,
                sha256: "b".repeat(64),
                format: Some("mp3".into()),
                sample_rate_hz: None,
            },
        )]);
        long_noisy.tags = Tags {
            length: Some("long".into()),
            noise: Some("noisy".into()),
            ..Tags::default()
        };
        let mut corpus = sourced_corpus(vec![short_clean, long_noisy]);
        corpus.subsets.insert("quick".into(), vec!["short".into()]);
        corpus.validate().unwrap();

        let quick = corpus
            .filtered(&ItemFilter {
                subset: Some("quick".into()),
                ..ItemFilter::default()
            })
            .unwrap();
        assert_eq!(quick.items.len(), 1);
        assert_eq!(quick.items[0].id, "short");

        assert_eq!(
            corpus
                .filtered(&ItemFilter {
                    language: Some("en".into()),
                    length: Some("long".into()),
                    speaker_count: Some(3),
                    noise: Some("noisy".into()),
                    format: Some("webm".into()),
                    ..ItemFilter::default()
                })
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            corpus
                .filtered(&ItemFilter {
                    format: Some("mp3".into()),
                    ..ItemFilter::default()
                })
                .unwrap()
                .items[0]
                .id,
            "long"
        );
        assert_eq!(
            corpus
                .filtered(&ItemFilter {
                    extra: BTreeMap::from([("length".into(), "short".into())]),
                    ..ItemFilter::default()
                })
                .unwrap()
                .items[0]
                .id,
            "short"
        );
        assert!(
            corpus
                .filtered(&ItemFilter {
                    subset: Some("missing".into()),
                    ..ItemFilter::default()
                })
                .is_err()
        );

        let mut bad_subset = corpus.clone();
        bad_subset
            .subsets
            .insert("broken".into(), vec!["missing".into()]);
        assert!(bad_subset.validate().is_err());
    }

    #[test]
    fn filtered_corpus_prunes_subsets_to_retained_items() {
        let mut short = sourced_item();
        short.id = "short".into();
        short.tags.length = Some("short".into());
        let mut long = sourced_item();
        long.id = "long".into();
        long.session = "s2".into();
        long.tags.length = Some("long".into());
        let mut corpus = sourced_corpus(vec![short, long]);
        corpus
            .subsets
            .insert("quick".into(), vec!["short".into(), "long".into()]);
        corpus
            .subsets
            .insert("long_only".into(), vec!["long".into()]);

        let filtered = corpus
            .filtered(&ItemFilter {
                length: Some("short".into()),
                ..ItemFilter::default()
            })
            .unwrap();
        filtered.validate().unwrap();
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.subsets["quick"], vec!["short"]);
        assert!(!filtered.subsets.contains_key("long_only"));

        let quick = corpus
            .filtered(&ItemFilter {
                subset: Some("quick".into()),
                length: Some("short".into()),
                ..ItemFilter::default()
            })
            .unwrap();
        quick.validate().unwrap();
        assert_eq!(quick.items[0].id, "short");
        assert_eq!(quick.subsets["quick"], vec!["short"]);
    }

    #[test]
    fn variants_and_fetchable_references_are_validated() {
        let mut item = sourced_item();
        item.audio.variants.insert(
            "webm_opus".into(),
            AudioVariant {
                path: "audio/one.webm".into(),
                url: Some("https://example.test/one.webm".into()),
                sha256: "c".repeat(64),
                format: Some("webm_opus".into()),
                sample_rate_hz: Some(48_000),
            },
        );
        item.reference.segments.clear();
        item.reference.file = Some(ReferenceFile {
            path: "references/one.json".into(),
            url: Some("https://example.test/references/one.json".into()),
            sha256: "d".repeat(64),
        });
        sourced_corpus(vec![item]).validate().unwrap();

        let mut unsafe_variant = sourced_item();
        unsafe_variant.audio.variants.insert(
            "webm_opus".into(),
            AudioVariant {
                path: "../one.webm".into(),
                url: None,
                sha256: "c".repeat(64),
                format: None,
                sample_rate_hz: None,
            },
        );
        assert!(sourced_corpus(vec![unsafe_variant]).validate().is_err());
    }

    #[test]
    fn reference_file_resolves_and_checks_digest() {
        let directory = tempfile::tempdir().unwrap();
        let content = br#"{"segments":[{"language":"en","text":"fetched words"}]}"#;
        let path = directory.path().join("references/one.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        let mut item = sourced_item();
        item.reference.segments.clear();
        item.reference.file = Some(ReferenceFile {
            path: "references/one.json".into(),
            url: None,
            sha256: sha256_hex(content),
        });
        let corpus = sourced_corpus(vec![item]);
        let resolved = corpus.resolve_references(directory.path()).unwrap();
        assert_eq!(
            resolved.items[0].reference.segments[0].text,
            "fetched words"
        );
        assert!(resolved.items[0].reference.file.is_none());

        let mut mismatch = corpus;
        mismatch.items[0].reference.file.as_mut().unwrap().sha256 = "0".repeat(64);
        assert!(mismatch.resolve_references(directory.path()).is_err());
    }

    #[test]
    fn checked_in_keyterm_manifest_validates_with_all_three_languages() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../eval/corpus/keyterms-v1.json");
        let corpus = Corpus::load(&path).unwrap();
        assert_eq!(corpus.version, "keyterms-v1");
        let mut languages = BTreeSet::new();
        let mut kinds = BTreeSet::new();
        let mut noises = BTreeSet::new();
        for item in &corpus.items {
            for segment in &item.reference.segments {
                languages.insert(segment.language.clone());
            }
            assert_eq!(item.reference.kind, ReferenceKind::ModelGenerated);
            assert!(item.tags.extra.contains_key("placeholder_audio"));
            let metadata = item.keyterms.as_ref().unwrap();
            kinds.insert(metadata.kind);
            if let Some(noise) = &item.tags.noise {
                noises.insert(noise.clone());
            }
            assert!(corpus.item_allows(item, AllowedUse::Evaluation));
        }
        assert_eq!(
            languages.into_iter().collect::<Vec<_>>(),
            vec!["en".to_owned(), "es".to_owned(), "fr".to_owned()]
        );
        assert!(kinds.contains(&KeytermKind::Term));
        assert!(kinds.contains(&KeytermKind::Distractor));
        assert!(noises.contains("clean"));
        assert!(noises.contains("noisy"));
        assert!(noises.contains("silence"));
    }

    #[test]
    fn keyterm_metadata_validates_terms_alternates_and_kind() {
        let mut term = item();
        term.reference.segments[0].text = "take metformin".into();
        term.keyterms = Some(KeytermMetadata {
            kind: KeytermKind::Term,
            terms: vec![KeytermTerm {
                term: "metformin".into(),
                alternates: vec!["metformine".into()],
            }],
        });
        corpus(vec![term.clone()]).validate().unwrap();

        let mut distractor = item();
        distractor.keyterms = Some(KeytermMetadata {
            kind: KeytermKind::Distractor,
            terms: vec![KeytermTerm {
                term: "metformin".into(),
                alternates: Vec::new(),
            }],
        });
        corpus(vec![distractor]).validate().unwrap();

        let mut empty = term.clone();
        empty.keyterms = Some(KeytermMetadata {
            kind: KeytermKind::Term,
            terms: Vec::new(),
        });
        assert!(corpus(vec![empty]).validate().is_err());

        let mut empty_term = term.clone();
        empty_term.keyterms.as_mut().unwrap().terms[0].term = " ".into();
        assert!(corpus(vec![empty_term]).validate().is_err());

        let mut repeated = term.clone();
        repeated.keyterms.as_mut().unwrap().terms.push(KeytermTerm {
            term: "METFORMIN".into(),
            alternates: Vec::new(),
        });
        assert!(corpus(vec![repeated]).validate().is_err());

        let mut repeated_alternate = term.clone();
        repeated_alternate.keyterms.as_mut().unwrap().terms[0]
            .alternates
            .push("Metformin".into());
        assert!(corpus(vec![repeated_alternate]).validate().is_err());

        let mut empty_alternate = term.clone();
        empty_alternate.keyterms.as_mut().unwrap().terms[0]
            .alternates
            .push(" ".into());
        assert!(corpus(vec![empty_alternate]).validate().is_err());

        let mut too_long = term.clone();
        too_long.keyterms.as_mut().unwrap().terms[0].term = "a".repeat(129);
        assert!(corpus(vec![too_long]).validate().is_err());

        let mut duplicate_alternate = term.clone();
        duplicate_alternate.keyterms.as_mut().unwrap().terms[0]
            .alternates
            .push("METFORMINE".into());
        assert!(corpus(vec![duplicate_alternate]).validate().is_err());

        let mut over_total = term.clone();
        over_total.keyterms = Some(KeytermMetadata {
            kind: KeytermKind::Term,
            terms: (0..20)
                .map(|index| KeytermTerm {
                    term: format!("{index:02}{}", "x".repeat(118)),
                    alternates: Vec::new(),
                })
                .collect(),
        });
        assert!(corpus(vec![over_total]).validate().is_err());

        let mut spoken_distractor = item();
        spoken_distractor.reference.segments[0].text = "take metformin now".into();
        spoken_distractor.keyterms = Some(KeytermMetadata {
            kind: KeytermKind::Distractor,
            terms: vec![KeytermTerm {
                term: "metformin".into(),
                alternates: Vec::new(),
            }],
        });
        let error = corpus(vec![spoken_distractor]).validate().unwrap_err();
        assert!(error.to_string().contains("distractor"));
    }

    #[test]
    fn therapy_style_items_require_acted_synthetic_or_permitted_provenance() {
        let mut item = sourced_item();
        item.domain = "therapy".into();
        assert!(sourced_corpus(vec![item.clone()]).validate().is_err());
        item.tags
            .extra
            .insert("recording_source".into(), vec!["acted_mock".into()]);
        sourced_corpus(vec![item]).validate().unwrap();
    }
}
