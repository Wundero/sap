//! Oracle merge-ceiling study over saved run hypotheses.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::capture::SystemResult;
use crate::manifest::{
    AllowedUse, AllowedUseError, Corpus, ExcludedItems, Item, Reference, ReferenceKind, Split,
};
use crate::normalize::{
    NORMALIZATION_VERSION, ScoringUnit, normalize, normalize_mixed_for_languages, same_language,
    scoring_unit,
};
use crate::report::{ModelInfo, supports_language, system_languages};
use crate::runner::RunRecord;
use crate::score::Counts;
use crate::stats::{Interval, bootstrap_difference, bootstrap_wer};

/// Pre-registered minimum relative error reduction needed to justify #143.
pub const MIN_ERROR_REDUCTION: f64 = 0.20;
/// Label used when the data cannot choose a tuning decision.
pub const DIAGNOSTIC_ONLY: &str = "diagnostic_only";
/// Decision label when the oracle meets the pre-registered threshold.
pub const MEETS_THRESHOLD: &str = "meets_threshold";
/// Decision label when the oracle is below the pre-registered threshold.
pub const BELOW_THRESHOLD: &str = "below_threshold";

const BOOTSTRAP_ITERATIONS: usize = 1_000;

/// Error totals and operation breakdown for one scored slice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCounts {
    /// Number of normalized reference tokens.
    pub ref_tokens: u64,
    /// Total substitutions, deletions, and insertions.
    pub errors: u64,
    /// Wrong words at a reference position.
    pub substitutions: u64,
    /// Missing reference words.
    pub deletions: u64,
    /// Extra hypothesis words.
    pub insertions: u64,
}

impl ErrorCounts {
    /// Adds another count.
    pub fn add(&mut self, other: Self) {
        self.ref_tokens += other.ref_tokens;
        self.errors += other.errors;
        self.substitutions += other.substitutions;
        self.deletions += other.deletions;
        self.insertions += other.insertions;
    }

    /// Error rate over reference tokens, or `None` when there are no tokens.
    #[must_use]
    pub fn wer(&self) -> Option<f64> {
        (self.ref_tokens > 0).then_some(self.errors as f64 / self.ref_tokens as f64)
    }
}

/// Best single model for a slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BestSingleReport {
    /// Model or system label.
    pub name: String,
    /// Error counts for the best single model.
    pub counts: ErrorCounts,
    /// Error rate for the best single model.
    pub wer: f64,
}

/// Comparison of one oracle merge against the best single model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OracleComparison {
    /// Oracle system label.
    pub oracle: String,
    /// Best single model label.
    pub best_single: String,
    /// Error count of the best single model.
    pub best_single_errors: u64,
    /// Error count of the oracle merge.
    pub oracle_errors: u64,
    /// Relative error reduction versus the best single model.
    pub error_reduction: f64,
    /// Whether the reduction meets the pre-registered threshold.
    pub meets_minimum_reduction: bool,
    /// Oracle WER minus best single WER (negative is improvement).
    pub wer_difference: f64,
    /// Paired session bootstrap interval for the WER difference, when possible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difference_interval: Option<Interval>,
}

/// A system/language combination excluded because the model does not support it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsupportedGroupReport {
    /// Model or system label.
    pub system: String,
    /// Domain label.
    pub domain: String,
    /// Unsupported reference language.
    pub language: String,
    /// Number of items skipped for this system/language.
    pub items: usize,
}

/// Model disagreement counts on reference-token slots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisagreementSummary {
    /// Models compared.
    pub models: Vec<String>,
    /// Reference tokens considered.
    pub compared_reference_tokens: u64,
    /// Reference tokens where the models' choices differed.
    pub disagreement_tokens: u64,
    /// Fraction of reference tokens where models disagreed.
    pub disagreement_rate: f64,
    /// Disagreement tokens where at least one model matched the reference.
    pub oracle_correct_at_disagreement: u64,
    /// Disagreement tokens where no model matched the reference.
    pub all_wrong_at_disagreement: u64,
    /// Disagreement tokens each model got right.
    pub model_right: BTreeMap<String, u64>,
    /// Disagreement tokens each model alone got right.
    pub model_solely_right: BTreeMap<String, u64>,
}

/// One system's scores in a merge-ceiling slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeSystemReport {
    /// System label (`consensus`, a model name, or `oracle:a+b`).
    pub name: String,
    /// `single`, `consensus`, or `oracle`.
    pub kind: String,
    /// Models combined by this system.
    pub models: Vec<String>,
    /// Error counts for this system.
    pub counts: ErrorCounts,
    /// Error rate for this system.
    pub wer: f64,
    /// Session bootstrap interval for this system's WER, when possible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<Interval>,
}

/// Scores for one domain/language or language-only slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeGroupReport {
    /// Domain label, or `None` for a language rollup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Reference language tag.
    pub language: String,
    /// Word or character scoring unit.
    pub unit: ScoringUnit,
    /// Independent sessions contributing counts.
    pub sessions: usize,
    /// Systems compared in this slice.
    pub systems: Vec<MergeSystemReport>,
    /// Best single model in this slice, when a model was scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_single: Option<BestSingleReport>,
    /// Oracle comparisons against the best single model.
    pub oracle_comparisons: Vec<OracleComparison>,
    /// Disagreement summary across individual models, when there are at least two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disagreement: Option<DisagreementSummary>,
    /// Oracle used for the pre-registered decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_oracle: Option<String>,
    /// Whether this slice's contributing dev items allow tuning and have an oracle.
    #[serde(default)]
    pub tuning_eligible: bool,
    /// Contributing items whose corpus or run uses do not allow tuning.
    #[serde(default)]
    pub tuning_blocked_items: usize,
    /// `diagnostic_only`, `meets_threshold`, or `below_threshold`.
    pub decision: String,
}

/// Complete oracle merge-ceiling report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeCeilingReport {
    /// Corpus version scored.
    pub corpus_version: String,
    /// Split included, or `None` for all splits.
    pub split: Option<Split>,
    /// Version of the normalization rules.
    pub normalization_version: String,
    /// Pre-registered minimum relative error reduction.
    pub decision_threshold: f64,
    /// Whether dev split and shared allowed-use checks permit a tuning decision.
    pub tuning_eligible: bool,
    /// Items skipped because a model result was missing or failed.
    pub missing_items: usize,
    /// Items skipped because the reference had no scoreable tokens.
    pub unscoreable_items: usize,
    /// Items left out by allowed-use checks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_by_allowed_uses: Vec<ExcludedItems>,
    /// System/language combinations excluded because the model does not support them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_groups: Vec<UnsupportedGroupReport>,
    /// Contributing items whose corpus or saved-run uses do not allow tuning.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuning_blocked_items: Vec<String>,
    /// Languages whose slices could not choose a tuning decision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuning_blocked_languages: Vec<String>,
    /// Models and versions recorded with the run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelInfo>,
    /// Per-domain and language scores.
    pub groups: Vec<MergeGroupReport>,
    /// Per-language rollups used for decisions.
    pub languages: Vec<MergeGroupReport>,
}

/// Failure while producing a merge-ceiling report.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MergeCeilingError {
    /// The run was produced for a different corpus version.
    #[error("run corpus version {run:?} does not match manifest version {manifest:?}")]
    RunCorpusMismatch {
        /// Version recorded in the run.
        run: String,
        /// Version in the manifest.
        manifest: String,
    },
    /// Allowed-use filtering failed.
    #[error(transparent)]
    AllowedUse(#[from] AllowedUseError),
    /// No individual model systems are present in the run.
    #[error("run has no individual model systems to compare")]
    NoModels,
}

#[derive(Debug, Clone)]
struct ReferenceToken {
    text: String,
    language: String,
}

#[derive(Debug, Clone, Default)]
struct Alignment {
    aligned: Vec<Option<String>>,
    insertions: Vec<Vec<String>>,
    counts_by_language: BTreeMap<String, ErrorCounts>,
}

#[derive(Debug, Clone, Default)]
struct DisagreementAccumulator {
    models: Vec<String>,
    compared_reference_tokens: u64,
    disagreement_tokens: u64,
    oracle_correct_at_disagreement: u64,
    all_wrong_at_disagreement: u64,
    model_right: BTreeMap<String, u64>,
    model_solely_right: BTreeMap<String, u64>,
}

impl DisagreementAccumulator {
    fn new(models: &[String]) -> Self {
        Self {
            models: models.to_vec(),
            model_right: models.iter().map(|name| (name.clone(), 0)).collect(),
            model_solely_right: models.iter().map(|name| (name.clone(), 0)).collect(),
            ..Self::default()
        }
    }

    fn merge(&mut self, other: &Self) {
        self.compared_reference_tokens += other.compared_reference_tokens;
        self.disagreement_tokens += other.disagreement_tokens;
        self.oracle_correct_at_disagreement += other.oracle_correct_at_disagreement;
        self.all_wrong_at_disagreement += other.all_wrong_at_disagreement;
        for (name, count) in &other.model_right {
            *self.model_right.entry(name.clone()).or_default() += count;
        }
        for (name, count) in &other.model_solely_right {
            *self.model_solely_right.entry(name.clone()).or_default() += count;
        }
    }

    fn summary(&self) -> DisagreementSummary {
        let rate = if self.compared_reference_tokens == 0 {
            0.0
        } else {
            self.disagreement_tokens as f64 / self.compared_reference_tokens as f64
        };
        DisagreementSummary {
            models: self.models.clone(),
            compared_reference_tokens: self.compared_reference_tokens,
            disagreement_tokens: self.disagreement_tokens,
            disagreement_rate: rate,
            oracle_correct_at_disagreement: self.oracle_correct_at_disagreement,
            all_wrong_at_disagreement: self.all_wrong_at_disagreement,
            model_right: self.model_right.clone(),
            model_solely_right: self.model_solely_right.clone(),
        }
    }
}

struct OracleOutcome {
    counts_by_language: BTreeMap<String, ErrorCounts>,
    disagreement: Option<BTreeMap<String, DisagreementAccumulator>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SliceKey {
    domain: Option<String>,
    language: String,
}

#[derive(Debug, Default)]
struct SliceData {
    systems: BTreeMap<String, BTreeMap<String, ErrorCounts>>,
    items: BTreeSet<String>,
    blocked_items: BTreeSet<String>,
    disagreement: Option<DisagreementAccumulator>,
}

impl SliceData {
    fn add_system(
        &mut self,
        item_id: &str,
        tuning_allowed: bool,
        name: &str,
        session: &str,
        counts: ErrorCounts,
    ) {
        self.items.insert(item_id.to_owned());
        if !tuning_allowed {
            self.blocked_items.insert(item_id.to_owned());
        }
        self.systems
            .entry(name.to_owned())
            .or_default()
            .entry(session.to_owned())
            .or_default()
            .add(counts);
    }

    fn has_system(&self, name: &str) -> bool {
        self.systems
            .get(name)
            .is_some_and(|sessions| !sessions.is_empty())
    }

    fn add_disagreement(&mut self, disagreement: &DisagreementAccumulator) {
        self.disagreement
            .get_or_insert_with(|| DisagreementAccumulator::new(&disagreement.models))
            .merge(disagreement);
    }
}

struct SystemSpec {
    name: String,
    kind: &'static str,
    models: Vec<String>,
}

struct OracleSpec {
    name: String,
    models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct UnsupportedKey {
    system: String,
    domain: String,
    language: String,
}

/// Scores the oracle merge ceiling for one split.
///
/// # Errors
///
/// Returns an error when the run corpus version mismatches the manifest,
/// allowed-use filtering fails, or the run has no individual models.
pub fn merge_ceiling_split_strict(
    corpus: &Corpus,
    run: &RunRecord,
    split: Option<Split>,
    strict: bool,
) -> Result<MergeCeilingReport, MergeCeilingError> {
    if run.corpus_version != corpus.version {
        return Err(MergeCeilingError::RunCorpusMismatch {
            run: run.corpus_version.clone(),
            manifest: corpus.version.clone(),
        });
    }
    let (mut filtered_corpus, evaluation_excluded) =
        corpus.filter_allowed(AllowedUse::Evaluation, strict)?;
    let mut excluded_by_allowed_uses: Vec<ExcludedItems> =
        evaluation_excluded.into_iter().collect();
    let prior_purposes: Vec<AllowedUse> = run
        .excluded_by_allowed_uses
        .iter()
        .map(|excluded| excluded.purpose)
        .filter(|purpose| *purpose != AllowedUse::Evaluation)
        .collect();
    for purpose in prior_purposes {
        let (filtered, excluded) = run.filter_corpus_for_use(&filtered_corpus, purpose, strict)?;
        filtered_corpus = filtered;
        if let Some(excluded) = excluded {
            excluded_by_allowed_uses.push(excluded);
        }
    }
    let corpus = &filtered_corpus;
    let individual_names = individual_model_names(run);
    if individual_names.is_empty() {
        return Err(MergeCeilingError::NoModels);
    }
    let has_consensus = run.systems.contains_key("consensus");
    let capabilities = system_languages(run);
    let mut slices: BTreeMap<SliceKey, SliceData> = BTreeMap::new();
    let mut unsupported: BTreeMap<UnsupportedKey, usize> = BTreeMap::new();
    let mut missing_items = 0_usize;
    let mut unscoreable_items = 0_usize;

    for item in &corpus.items {
        if split.is_some_and(|selected| item.split != selected)
            || item.reference.kind != ReferenceKind::HumanVerified
        {
            continue;
        }
        let item_languages = reference_languages(&item.reference);
        let reference = reference_tokens(&item.reference, &item_languages);
        if reference.is_empty() {
            unscoreable_items += 1;
            continue;
        }
        let tuning_allowed = corpus.item_allows(item, AllowedUse::Tuning)
            && run.item_allows(&item.id, AllowedUse::Tuning);
        let mut alignments = BTreeMap::new();
        let mut real_missing = false;
        for name in &individual_names {
            let languages = languages_of(&capabilities, name);
            for language in &item_languages {
                if !supports_language(languages, language) {
                    *unsupported
                        .entry(UnsupportedKey {
                            system: name.clone(),
                            domain: item.domain.clone(),
                            language: language.clone(),
                        })
                        .or_default() += 1;
                }
            }
            if !item_languages
                .iter()
                .any(|language| supports_language(languages, language))
            {
                continue;
            }
            let Some(result) = run
                .systems
                .get(name)
                .and_then(|results| results.get(&item.id))
            else {
                real_missing = true;
                break;
            };
            if result.is_usable() {
                alignments.insert(name.clone(), align(&reference, &item.reference, result));
            } else if !is_unsupported_error(result) {
                real_missing = true;
                break;
            }
        }
        if real_missing {
            missing_items += 1;
            continue;
        }

        let consensus_alignment = if has_consensus {
            let languages = languages_of(&capabilities, "consensus");
            for language in &item_languages {
                if !supports_language(languages, language) {
                    *unsupported
                        .entry(UnsupportedKey {
                            system: "consensus".into(),
                            domain: item.domain.clone(),
                            language: language.clone(),
                        })
                        .or_default() += 1;
                }
            }
            let supports_any = item_languages
                .iter()
                .any(|language| supports_language(languages, language));
            if supports_any {
                match run
                    .systems
                    .get("consensus")
                    .and_then(|results| results.get(&item.id))
                {
                    Some(result) if result.is_usable() => {
                        Some(align(&reference, &item.reference, result))
                    }
                    Some(result) if is_unsupported_error(result) => None,
                    _ => {
                        missing_items += 1;
                        continue;
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        for language in &item_languages {
            let declared_supporting: Vec<String> = individual_names
                .iter()
                .filter(|name| supports_language(languages_of(&capabilities, name), language))
                .cloned()
                .collect();
            let supporting: Vec<String> = declared_supporting
                .iter()
                .filter(|name| alignments.contains_key(name.as_str()))
                .cloned()
                .collect();
            // Partial mixed-language coverage would skew per-system item sets; drop the
            // item from every system in this language slice.
            if supporting.is_empty() || supporting.len() != declared_supporting.len() {
                continue;
            }
            for name in &supporting {
                if let Some(alignment) = alignments.get(name)
                    && let Some(counts) = alignment.counts_by_language.get(language)
                {
                    add_contribution(&mut slices, item, language, name, *counts, tuning_allowed);
                }
            }
            let specs = oracle_specs(&supporting);
            let all_oracle = oracle_name(&supporting);
            for spec in &specs {
                let selected: Vec<&Alignment> = spec
                    .models
                    .iter()
                    .filter_map(|name| alignments.get(name))
                    .collect();
                if selected.len() != spec.models.len() {
                    continue;
                }
                let outcome = oracle_merge(&reference, &selected, &spec.models);
                if let Some(counts) = outcome.counts_by_language.get(language) {
                    add_contribution(
                        &mut slices,
                        item,
                        language,
                        &spec.name,
                        *counts,
                        tuning_allowed,
                    );
                }
                if all_oracle.as_deref() == Some(spec.name.as_str())
                    && let Some(disagreement) = &outcome.disagreement
                    && let Some(accumulator) = disagreement.get(language)
                {
                    for key in slice_keys(item, language) {
                        slices.entry(key).or_default().add_disagreement(accumulator);
                    }
                }
            }
            if has_consensus
                && supports_language(languages_of(&capabilities, "consensus"), language)
                && let Some(alignment) = &consensus_alignment
                && let Some(counts) = alignment.counts_by_language.get(language)
            {
                add_contribution(
                    &mut slices,
                    item,
                    language,
                    "consensus",
                    *counts,
                    tuning_allowed,
                );
            }
        }
    }

    let unsupported_groups = unsupported
        .into_iter()
        .map(|(key, items)| UnsupportedGroupReport {
            system: key.system,
            domain: key.domain,
            language: key.language,
            items,
        })
        .collect();
    let mut groups = Vec::new();
    let mut languages = Vec::new();
    for (key, data) in &slices {
        let supporting: Vec<String> = individual_names
            .iter()
            .filter(|name| {
                supports_language(languages_of(&capabilities, name), &key.language)
                    && data.has_system(name)
            })
            .cloned()
            .collect();
        let system_specs =
            system_specs_for_slice(key, data, &supporting, has_consensus, &capabilities);
        let all_oracle = oracle_name(&supporting);
        let report = build_group(key, data, &system_specs, all_oracle.as_deref(), split);
        if key.domain.is_some() {
            groups.push(report);
        } else {
            languages.push(report);
        }
    }
    let mut blocked_items = BTreeSet::new();
    for data in slices.values() {
        blocked_items.extend(data.blocked_items.iter().cloned());
    }
    let tuning_blocked_items: Vec<String> = blocked_items.into_iter().collect();
    let tuning_blocked_languages: Vec<String> = languages
        .iter()
        .filter(|group| !group.tuning_eligible)
        .map(|group| group.language.clone())
        .collect();
    let tuning_eligible = languages.iter().any(|group| group.tuning_eligible);

    Ok(MergeCeilingReport {
        corpus_version: corpus.version.clone(),
        split,
        normalization_version: NORMALIZATION_VERSION.into(),
        decision_threshold: MIN_ERROR_REDUCTION,
        tuning_eligible,
        missing_items,
        unscoreable_items,
        excluded_by_allowed_uses,
        unsupported_groups,
        tuning_blocked_items,
        tuning_blocked_languages,
        models: model_infos(run),
        groups,
        languages,
    })
}

fn languages_of<'a>(
    capabilities: &'a BTreeMap<String, Option<Vec<String>>>,
    name: &str,
) -> Option<&'a [String]> {
    capabilities.get(name).and_then(Option::as_deref)
}

fn is_unsupported_error(result: &SystemResult) -> bool {
    result
        .error
        .as_deref()
        .is_some_and(|error| error.contains("unsupported language"))
}

fn system_specs_for_slice(
    key: &SliceKey,
    data: &SliceData,
    supporting: &[String],
    has_consensus: bool,
    capabilities: &BTreeMap<String, Option<Vec<String>>>,
) -> Vec<SystemSpec> {
    let mut specs = Vec::new();
    for name in supporting {
        if data.has_system(name) {
            specs.push(SystemSpec {
                name: name.clone(),
                kind: "single",
                models: vec![name.clone()],
            });
        }
    }
    if has_consensus
        && supports_language(languages_of(capabilities, "consensus"), &key.language)
        && data.has_system("consensus")
    {
        specs.push(SystemSpec {
            name: "consensus".into(),
            kind: "consensus",
            models: supporting.to_vec(),
        });
    }
    for spec in oracle_specs(supporting) {
        if data.has_system(&spec.name) {
            specs.push(SystemSpec {
                name: spec.name,
                kind: "oracle",
                models: spec.models,
            });
        }
    }
    specs
}

fn model_infos(run: &RunRecord) -> Vec<ModelInfo> {
    run.models
        .iter()
        .map(|model| ModelInfo {
            name: model.name.clone(),
            kind: model.kind.as_str().to_owned(),
            version: model.version.clone(),
            weight: model.weight,
            languages: model.languages.clone(),
            manifest: model.manifest.clone(),
        })
        .collect()
}

fn individual_model_names(run: &RunRecord) -> Vec<String> {
    let mut names: Vec<String> = run
        .models
        .iter()
        .map(|model| model.name.clone())
        .filter(|name| name != "consensus" && run.systems.contains_key(name))
        .collect();
    for name in run.systems.keys() {
        if name != "consensus" && !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

fn oracle_name(models: &[String]) -> Option<String> {
    (models.len() >= 2).then(|| format!("oracle:{}", models.join("+")))
}

fn oracle_specs(models: &[String]) -> Vec<OracleSpec> {
    let mut specs = Vec::new();
    for left in 0..models.len() {
        for right in left + 1..models.len() {
            let combo = vec![models[left].clone(), models[right].clone()];
            specs.push(OracleSpec {
                name: oracle_name(&combo).expect("two models"),
                models: combo,
            });
        }
    }
    if models.len() > 2 {
        specs.push(OracleSpec {
            name: oracle_name(models).expect("multiple models"),
            models: models.to_vec(),
        });
    }
    specs
}

fn slice_keys(item: &Item, language: &str) -> Vec<SliceKey> {
    vec![
        SliceKey {
            domain: Some(item.domain.clone()),
            language: language.to_owned(),
        },
        SliceKey {
            domain: None,
            language: language.to_owned(),
        },
    ]
}

fn add_contribution(
    slices: &mut BTreeMap<SliceKey, SliceData>,
    item: &Item,
    language: &str,
    system: &str,
    counts: ErrorCounts,
    tuning_allowed: bool,
) {
    for key in slice_keys(item, language) {
        slices.entry(key).or_default().add_system(
            &item.id,
            tuning_allowed,
            system,
            &item.session,
            counts,
        );
    }
}

fn reference_tokens(reference: &Reference, languages: &[String]) -> Vec<ReferenceToken> {
    let mixed = languages.len() > 1;
    reference
        .segments
        .iter()
        .flat_map(|segment| {
            let language = languages
                .iter()
                .find(|language| same_language(language, &segment.language))
                .cloned()
                .unwrap_or_else(|| segment.language.clone());
            let tokens = if mixed {
                normalize_mixed_for_languages(&segment.text, languages)
            } else {
                normalize(&segment.text, &segment.language)
            };
            tokens.into_iter().map(move |text| ReferenceToken {
                text,
                language: language.clone(),
            })
        })
        .collect()
}

fn reference_languages(reference: &Reference) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    for segment in &reference.segments {
        if !languages
            .iter()
            .any(|language| same_language(language, &segment.language))
        {
            languages.push(segment.language.clone());
        }
    }
    languages
}

fn align(
    reference: &[ReferenceToken],
    item_reference: &Reference,
    result: &SystemResult,
) -> Alignment {
    let hypothesis = result.transcript.as_deref().unwrap_or_default();
    let languages = reference_languages(item_reference);
    let hypothesis_tokens = if languages.len() == 1 {
        normalize(hypothesis, &languages[0])
    } else {
        normalize_mixed_for_languages(hypothesis, &languages)
    };
    align_tokens(reference, &hypothesis_tokens)
}

// shortcut: full edit matrix; switch to linear-space alignment when long-session runs are scored.
fn align_tokens(reference: &[ReferenceToken], hypothesis: &[String]) -> Alignment {
    let rows = reference.len() + 1;
    let columns = hypothesis.len() + 1;
    let mut distance = vec![0_u32; rows * columns];
    for (row, cell) in distance.iter_mut().step_by(columns).enumerate() {
        *cell = u32::try_from(row).unwrap_or(u32::MAX);
    }
    for (column, cell) in distance.iter_mut().take(columns).enumerate() {
        *cell = u32::try_from(column).unwrap_or(u32::MAX);
    }
    for row in 1..rows {
        for column in 1..columns {
            let substitution = distance[(row - 1) * columns + column - 1]
                + u32::from(reference[row - 1].text != hypothesis[column - 1]);
            let deletion = distance[(row - 1) * columns + column] + 1;
            let insertion = distance[row * columns + column - 1] + 1;
            distance[row * columns + column] = substitution.min(deletion).min(insertion);
        }
    }

    let mut alignment = Alignment {
        aligned: vec![None; reference.len()],
        insertions: vec![Vec::new(); reference.len() + 1],
        counts_by_language: BTreeMap::new(),
    };
    let mut row = reference.len();
    let mut column = hypothesis.len();
    while row > 0 || column > 0 {
        if row > 0 && column > 0 {
            let cost = u32::from(reference[row - 1].text != hypothesis[column - 1]);
            if distance[row * columns + column] == distance[(row - 1) * columns + column - 1] + cost
            {
                let token = reference[row - 1].clone();
                let entry = alignment
                    .counts_by_language
                    .entry(token.language)
                    .or_default();
                entry.ref_tokens += 1;
                if cost == 1 {
                    entry.errors += 1;
                    entry.substitutions += 1;
                }
                alignment.aligned[row - 1] = Some(hypothesis[column - 1].clone());
                row -= 1;
                column -= 1;
                continue;
            }
        }
        if row > 0 && distance[row * columns + column] == distance[(row - 1) * columns + column] + 1
        {
            let token = reference[row - 1].clone();
            let entry = alignment
                .counts_by_language
                .entry(token.language)
                .or_default();
            entry.ref_tokens += 1;
            entry.errors += 1;
            entry.deletions += 1;
            row -= 1;
            continue;
        }
        let language = insertion_language(reference, row);
        let entry = alignment.counts_by_language.entry(language).or_default();
        entry.errors += 1;
        entry.insertions += 1;
        alignment.insertions[row].push(hypothesis[column - 1].clone());
        column -= 1;
    }
    for gap in &mut alignment.insertions {
        gap.reverse();
    }
    alignment
}

fn insertion_language(reference: &[ReferenceToken], gap: usize) -> String {
    if gap < reference.len() {
        reference[gap].language.clone()
    } else {
        reference
            .last()
            .map(|token| token.language.clone())
            .unwrap_or_default()
    }
}

fn oracle_merge(
    reference: &[ReferenceToken],
    alignments: &[&Alignment],
    models: &[String],
) -> OracleOutcome {
    let mut counts_by_language: BTreeMap<String, ErrorCounts> = BTreeMap::new();
    let track_disagreement = alignments.len() >= 2;
    let mut disagreement: Option<BTreeMap<String, DisagreementAccumulator>> = None;
    for gap in 0..=reference.len() {
        let min_insertions = alignments
            .iter()
            .map(|alignment| alignment.insertions[gap].len())
            .min()
            .unwrap_or(0);
        if min_insertions > 0 {
            let language = insertion_language(reference, gap);
            let entry = counts_by_language.entry(language).or_default();
            entry.errors += u64::try_from(min_insertions).unwrap_or(u64::MAX);
            entry.insertions += u64::try_from(min_insertions).unwrap_or(u64::MAX);
        }
        if gap == reference.len() {
            break;
        }
        let token = &reference[gap];
        let entry = counts_by_language
            .entry(token.language.clone())
            .or_default();
        entry.ref_tokens += 1;
        let alternatives: Vec<Option<&str>> = alignments
            .iter()
            .map(|alignment| alignment.aligned[gap].as_deref())
            .collect();
        let correct_any = alternatives.contains(&Some(token.text.as_str()));
        if !correct_any {
            entry.errors += 1;
            if alternatives.iter().all(Option::is_none) {
                entry.deletions += 1;
            } else {
                entry.substitutions += 1;
            }
        }
        if track_disagreement {
            let first = alternatives[0];
            let disagrees = alternatives
                .iter()
                .skip(1)
                .any(|alternative| *alternative != first);
            let map = disagreement.get_or_insert_with(BTreeMap::new);
            let accumulator = map
                .entry(token.language.clone())
                .or_insert_with(|| DisagreementAccumulator::new(models));
            accumulator.compared_reference_tokens += 1;
            if disagrees {
                accumulator.disagreement_tokens += 1;
                let correct_count = alternatives
                    .iter()
                    .filter(|alternative| **alternative == Some(token.text.as_str()))
                    .count();
                if correct_count == 0 {
                    accumulator.all_wrong_at_disagreement += 1;
                } else {
                    accumulator.oracle_correct_at_disagreement += 1;
                    for (model, alternative) in models.iter().zip(&alternatives) {
                        if *alternative == Some(token.text.as_str()) {
                            *accumulator.model_right.entry(model.clone()).or_default() += 1;
                        }
                    }
                    if correct_count == 1 {
                        for (model, alternative) in models.iter().zip(&alternatives) {
                            if *alternative == Some(token.text.as_str()) {
                                *accumulator
                                    .model_solely_right
                                    .entry(model.clone())
                                    .or_default() += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    OracleOutcome {
        counts_by_language,
        disagreement,
    }
}

fn build_group(
    key: &SliceKey,
    data: &SliceData,
    system_specs: &[SystemSpec],
    all_oracle_name: Option<&str>,
    split: Option<Split>,
) -> MergeGroupReport {
    let mut systems = Vec::new();
    for (index, spec) in system_specs.iter().enumerate() {
        let sessions = data.systems.get(&spec.name);
        let mut counts = ErrorCounts::default();
        if let Some(sessions) = sessions {
            for session_counts in sessions.values() {
                counts.add(*session_counts);
            }
        }
        let wer = counts.wer().unwrap_or(0.0);
        let interval = sessions.and_then(|sessions| {
            let values: Vec<Counts> = sessions.values().map(|counts| to_counts(*counts)).collect();
            bootstrap_wer(&values, BOOTSTRAP_ITERATIONS, seed_for(key, index))
        });
        systems.push(MergeSystemReport {
            name: spec.name.clone(),
            kind: spec.kind.to_owned(),
            models: spec.models.clone(),
            counts,
            wer,
            interval,
        });
    }
    let best_single = systems
        .iter()
        .filter(|system| system.kind == "single")
        .min_by(|left, right| {
            left.wer
                .total_cmp(&right.wer)
                .then_with(|| left.name.cmp(&right.name))
        })
        .map(|system| BestSingleReport {
            name: system.name.clone(),
            counts: system.counts,
            wer: system.wer,
        });
    let mut oracle_comparisons = Vec::new();
    for (index, system) in systems
        .iter()
        .enumerate()
        .filter(|(_, system)| system.kind == "oracle")
    {
        let Some(best) = &best_single else {
            break;
        };
        let best_errors = best.counts.errors;
        let oracle_errors = system.counts.errors;
        let error_reduction = if best_errors == 0 {
            0.0
        } else {
            (best_errors as f64 - oracle_errors as f64) / best_errors as f64
        };
        let wer_difference = system.wer - best.wer;
        let difference_interval =
            paired_difference_interval(data, &system.name, &best.name, key, index);
        oracle_comparisons.push(OracleComparison {
            oracle: system.name.clone(),
            best_single: best.name.clone(),
            best_single_errors: best_errors,
            oracle_errors,
            error_reduction,
            meets_minimum_reduction: error_reduction >= MIN_ERROR_REDUCTION,
            wer_difference,
            difference_interval,
        });
    }
    let decision_oracle = all_oracle_name
        .filter(|name| {
            systems
                .iter()
                .any(|system| system.kind == "oracle" && system.name.as_str() == *name)
        })
        .map(str::to_owned);
    let decision_comparison = decision_oracle.as_deref().and_then(|name| {
        oracle_comparisons
            .iter()
            .find(|comparison| comparison.oracle == name)
    });
    let tuning_eligible = split == Some(Split::Dev)
        && !data.items.is_empty()
        && data.blocked_items.is_empty()
        && decision_comparison.is_some();
    let decision = if !tuning_eligible {
        DIAGNOSTIC_ONLY.to_owned()
    } else if decision_comparison.is_some_and(|comparison| comparison.meets_minimum_reduction) {
        MEETS_THRESHOLD.to_owned()
    } else {
        BELOW_THRESHOLD.to_owned()
    };
    let disagreement = data
        .disagreement
        .as_ref()
        .map(DisagreementAccumulator::summary);
    let sessions = data.systems.values().next().map_or(0, BTreeMap::len);
    MergeGroupReport {
        domain: key.domain.clone(),
        language: key.language.clone(),
        unit: scoring_unit(&key.language),
        sessions,
        systems,
        best_single,
        oracle_comparisons,
        disagreement,
        decision_oracle,
        tuning_eligible,
        tuning_blocked_items: data.blocked_items.len(),
        decision,
    }
}

fn to_counts(counts: ErrorCounts) -> Counts {
    Counts {
        ref_words: counts.ref_tokens,
        errors: counts.errors,
    }
}

fn paired_difference_interval(
    data: &SliceData,
    first: &str,
    second: &str,
    key: &SliceKey,
    index: usize,
) -> Option<Interval> {
    let first_sessions = data.systems.get(first)?;
    let second_sessions = data.systems.get(second)?;
    let mut pairs = Vec::new();
    for (session, first_counts) in first_sessions {
        let Some(second_counts) = second_sessions.get(session) else {
            continue;
        };
        pairs.push((to_counts(*first_counts), to_counts(*second_counts)));
    }
    bootstrap_difference(
        &pairs,
        BOOTSTRAP_ITERATIONS,
        seed_for(key, index) ^ 0x9e37_79b9_7f4a_7c15,
    )
}

fn seed_for(key: &SliceKey, index: usize) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in key
        .domain
        .as_deref()
        .unwrap_or_default()
        .bytes()
        .chain(std::iter::once(0))
        .chain(key.language.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^ u64::try_from(index)
        .unwrap_or(0)
        .wrapping_add(1)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

impl MergeCeilingReport {
    /// Renders aggregate scores without individual transcripts.
    #[must_use]
    pub fn render_text(&self) -> String {
        let split = match self.split {
            Some(Split::Dev) => "dev",
            Some(Split::Test) => "test",
            None => "all",
        };
        let mut output = format!(
            "Merge ceiling: corpus {} split {} (normalization v{}, threshold {:.1}% fewer errors)\n",
            self.corpus_version,
            split,
            self.normalization_version,
            self.decision_threshold * 100.0
        );
        output.push_str(&format!(
            "Tuning decision eligible: {}\n",
            if self.tuning_eligible {
                "yes"
            } else {
                "no (diagnostic only)"
            }
        ));
        if self.missing_items > 0 {
            output.push_str(&format!(
                "{} item(s) skipped because a model result was missing or failed\n",
                self.missing_items
            ));
        }
        if self.unscoreable_items > 0 {
            output.push_str(&format!(
                "{} item(s) skipped because the reference was unscoreable\n",
                self.unscoreable_items
            ));
        }
        for excluded in &self.excluded_by_allowed_uses {
            output.push_str(&format!("Filtered data: {}\n", excluded.message()));
        }
        for group in &self.unsupported_groups {
            output.push_str(&format!(
                "Unsupported: {} {}/{} ({} item(s))\n",
                group.system, group.domain, group.language, group.items
            ));
        }
        if !self.tuning_blocked_items.is_empty() {
            output.push_str(&format!(
                "Tuning blocked items: {}\n",
                self.tuning_blocked_items.join(", ")
            ));
        }
        if !self.tuning_blocked_languages.is_empty() {
            output.push_str(&format!(
                "Tuning blocked languages: {}\n",
                self.tuning_blocked_languages.join(", ")
            ));
        }
        for group in &self.languages {
            render_group(&mut output, group, "language");
        }
        for group in &self.groups {
            render_group(&mut output, group, "group");
        }
        output
    }
}

fn render_group(output: &mut String, group: &MergeGroupReport, label: &str) {
    let name = match &group.domain {
        Some(domain) => format!("{domain}/{}", group.language),
        None => group.language.clone(),
    };
    let unit = match group.unit {
        ScoringUnit::Word => "words",
        ScoringUnit::Character => "characters",
    };
    output.push_str(&format!(
        "\n{label} {name} ({} session(s), decision: {}, tuning eligible: {})\n",
        group.sessions, group.decision, group.tuning_eligible
    ));
    if group.tuning_blocked_items > 0 {
        output.push_str(&format!(
            "  tuning blocked contributing items: {}\n",
            group.tuning_blocked_items
        ));
    }
    for system in &group.systems {
        let interval = system.interval.map_or_else(String::new, |interval| {
            format!(
                " [{:.2}%, {:.2}%]",
                interval.lower * 100.0,
                interval.upper * 100.0
            )
        });
        output.push_str(&format!(
            "  {} ({}) WER {:.2}%{} ({} / {} {}, sub {} del {} ins {})\n",
            system.name,
            system.kind,
            system.wer * 100.0,
            interval,
            system.counts.errors,
            system.counts.ref_tokens,
            unit,
            system.counts.substitutions,
            system.counts.deletions,
            system.counts.insertions
        ));
    }
    if let Some(best) = &group.best_single {
        output.push_str(&format!(
            "  best single: {} WER {:.2}%\n",
            best.name,
            best.wer * 100.0
        ));
    }
    if let Some(oracle) = &group.decision_oracle {
        output.push_str(&format!("  decision oracle: {oracle}\n"));
    }
    for comparison in &group.oracle_comparisons {
        let interval = comparison
            .difference_interval
            .map_or_else(String::new, |interval| {
                format!(
                    " [{:+.2}, {:+.2}] pp",
                    interval.lower * 100.0,
                    interval.upper * 100.0
                )
            });
        output.push_str(&format!(
            "  {} vs best single {}: error reduction {:.2}% ({} vs {} errors), WER delta {:+.2} pp{}, threshold met: {}\n",
            comparison.oracle,
            comparison.best_single,
            comparison.error_reduction * 100.0,
            comparison.oracle_errors,
            comparison.best_single_errors,
            comparison.wer_difference * 100.0,
            interval,
            if comparison.meets_minimum_reduction {
                "yes"
            } else {
                "no"
            }
        ));
    }
    if let Some(disagreement) = &group.disagreement {
        let model_right = disagreement
            .models
            .iter()
            .map(|model| {
                format!(
                    "{model}={}/{}",
                    disagreement.model_right.get(model).copied().unwrap_or(0),
                    disagreement
                        .model_solely_right
                        .get(model)
                        .copied()
                        .unwrap_or(0)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        output.push_str(&format!(
            "  disagreement: {:.2}% ({}/{} reference tokens); oracle right on {}; all wrong on {}; right/solely right: {model_right}\n",
            disagreement.disagreement_rate * 100.0,
            disagreement.disagreement_tokens,
            disagreement.compared_reference_tokens,
            disagreement.oracle_correct_at_disagreement,
            disagreement.all_wrong_at_disagreement,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{Access, AudioSource, License, Origin, Segment, Source, Tags};
    use crate::runner::{ModelKind, ModelSpec};
    use std::collections::BTreeMap;

    fn all_uses() -> Vec<AllowedUse> {
        vec![
            AllowedUse::Evaluation,
            AllowedUse::Tuning,
            AllowedUse::Training,
            AllowedUse::SpeakerIdentification,
        ]
    }

    fn item(id: &str, split: Split, segments: &[(&str, &str)]) -> Item {
        Item {
            id: id.into(),
            domain: "misc".into(),
            session: format!("s-{id}"),
            split,
            access: Access::Public,
            origin: Origin::Natural,
            source_id: Some("test".into()),
            allowed_uses: None,
            speaker_count: None,
            tags: Tags::default(),
            audio: AudioSource {
                path: format!("audio/{id}.wav"),
                url: Some("https://example.test/audio.wav".into()),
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
                segments: segments
                    .iter()
                    .map(|(language, text)| Segment {
                        language: (*language).into(),
                        text: (*text).into(),
                        speaker: None,
                        start_ms: None,
                        end_ms: None,
                        words: None,
                    })
                    .collect(),
                file: None,
            },
            keyterms: None,
        }
    }

    fn corpus(items: Vec<Item>, allowed: Vec<AllowedUse>) -> Corpus {
        Corpus {
            schema: 2,
            version: "v1".into(),
            sources: BTreeMap::from([(
                "test".into(),
                Source {
                    allowed_uses: allowed,
                },
            )]),
            items,
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn result(text: &str) -> SystemResult {
        SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: Vec::new(),
            latency_ms: None,
            audio_ms: None,
        }
    }

    fn run(corpus: &Corpus, models: &[(&str, &str)]) -> RunRecord {
        let mut systems = BTreeMap::new();
        for (name, text) in models {
            let mut results = BTreeMap::new();
            for item in &corpus.items {
                results.insert(item.id.clone(), result(text));
            }
            systems.insert((*name).to_owned(), results);
        }
        RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit: None,
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: crate::runner::ModelStage::Asr,
            mode: crate::runner::EvaluationMode::Consensus,
            language_mode: crate::runner::LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: models
                .iter()
                .map(|(name, _)| ModelSpec {
                    name: (*name).into(),
                    kind: ModelKind::Secondary,
                    version: "1".into(),
                    url: "http://example.test".into(),
                    weight: 1.0,
                    languages: None,
                    manifest: None,
                })
                .collect(),
            allowed_uses: corpus.recorded_uses(),
            excluded_by_allowed_uses: Vec::new(),
            systems,
            e2e_failed_items: std::collections::BTreeSet::new(),
            e2e_failed_conditions: BTreeMap::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),
        }
    }

    fn run_custom(
        corpus: &Corpus,
        specs: Vec<ModelSpec>,
        systems: BTreeMap<String, BTreeMap<String, SystemResult>>,
    ) -> RunRecord {
        RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit: None,
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: crate::runner::ModelStage::Asr,
            mode: crate::runner::EvaluationMode::Consensus,
            language_mode: crate::runner::LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: specs,
            allowed_uses: corpus.recorded_uses(),
            excluded_by_allowed_uses: Vec::new(),
            systems,
            e2e_failed_items: std::collections::BTreeSet::new(),
            e2e_failed_conditions: BTreeMap::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),
        }
    }

    fn model_spec(name: &str, languages: Option<&[&str]>) -> ModelSpec {
        ModelSpec {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "1".into(),
            url: "http://example.test".into(),
            weight: 1.0,
            languages: languages.map(|values| values.iter().map(|value| (*value).into()).collect()),
            manifest: None,
        }
    }

    fn failed_unsupported() -> SystemResult {
        SystemResult {
            transcript: None,
            error: Some("unsupported language zh".into()),
            chunks: Vec::new(),
            latency_ms: None,
            audio_ms: None,
        }
    }

    fn system<'a>(
        report: &'a MergeCeilingReport,
        domain: Option<&str>,
        language: &str,
        name: &str,
    ) -> &'a MergeSystemReport {
        report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == domain && group.language == language)
            .into_iter()
            .flat_map(|group| group.systems.iter())
            .find(|system| system.name == name)
            .or_else(|| {
                report
                    .languages
                    .iter()
                    .find(|group| group.domain.is_none() && group.language == language)
                    .into_iter()
                    .flat_map(|group| group.systems.iter())
                    .find(|system| system.name == name)
            })
            .expect("system not found")
    }

    #[test]
    fn oracle_fixes_disagreements_and_reports_who_was_right() {
        let corpus = corpus(
            vec![item("one", Split::Test, &[("en", "hello world")])],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "hello word"), ("b", "yellow world")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let oracle = system(&report, Some("misc"), "en", "oracle:a+b");
        assert_eq!(oracle.counts.ref_tokens, 2);
        assert_eq!(oracle.counts.errors, 0);
        assert_eq!(oracle.wer, 0.0);
        let group = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "en")
            .unwrap();
        assert_eq!(group.decision, "diagnostic_only");
        assert_eq!(group.best_single.as_ref().unwrap().counts.errors, 1);
        let comparison = group
            .oracle_comparisons
            .iter()
            .find(|comparison| comparison.oracle == "oracle:a+b")
            .unwrap();
        assert_eq!(comparison.error_reduction, 1.0);
        assert!(comparison.meets_minimum_reduction);
        let disagreement = group.disagreement.as_ref().unwrap();
        assert_eq!(disagreement.disagreement_tokens, 2);
        assert_eq!(disagreement.model_right["a"], 1);
        assert_eq!(disagreement.model_right["b"], 1);
        assert_eq!(disagreement.model_solely_right["a"], 1);
        assert_eq!(disagreement.model_solely_right["b"], 1);
        assert_eq!(disagreement.oracle_correct_at_disagreement, 2);
    }

    #[test]
    fn oracle_keeps_an_insertion_only_when_every_model_inserts() {
        let corpus = corpus(
            vec![item("one", Split::Test, &[("en", "hello world")])],
            all_uses(),
        );
        let omitted = run(&corpus, &[("a", "hello extra world"), ("b", "hello world")]);
        let report =
            merge_ceiling_split_strict(&corpus, &omitted, Some(Split::Test), false).unwrap();
        let oracle = system(&report, Some("misc"), "en", "oracle:a+b");
        assert_eq!(oracle.counts.errors, 0);
        assert_eq!(oracle.counts.insertions, 0);

        let all_insert = run(&corpus, &[("a", "hello um world"), ("b", "hello uh world")]);
        let report =
            merge_ceiling_split_strict(&corpus, &all_insert, Some(Split::Test), false).unwrap();
        let oracle = system(&report, Some("misc"), "en", "oracle:a+b");
        assert_eq!(oracle.counts.ref_tokens, 2);
        assert_eq!(oracle.counts.errors, 1);
        assert_eq!(oracle.counts.insertions, 1);
        assert_eq!(oracle.counts.substitutions, 0);
        assert_eq!(oracle.counts.deletions, 0);
    }

    #[test]
    fn normalization_ignores_punctuation_and_number_formatting() {
        let corpus = corpus(
            vec![item("one", Split::Test, &[("en", "Hello, 42!")])],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "hello 42"), ("b", "Hello 42.")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let oracle = system(&report, Some("misc"), "en", "oracle:a+b");
        assert_eq!(oracle.counts.ref_tokens, 2);
        assert_eq!(oracle.counts.errors, 0);
        assert_eq!(oracle.wer, 0.0);
    }

    #[test]
    fn mixed_language_item_attributes_counts_per_language() {
        let corpus = corpus(
            vec![item(
                "one",
                Split::Test,
                &[("en", "good morning"), ("fr", "bonjour")],
            )],
            all_uses(),
        );
        let run = run(
            &corpus,
            &[("a", "good day bonjour"), ("b", "good morning bonsoir")],
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let en = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "en")
            .unwrap();
        let fr = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "fr")
            .unwrap();
        let en_oracle = en
            .systems
            .iter()
            .find(|system| system.name == "oracle:a+b")
            .unwrap();
        let fr_oracle = fr
            .systems
            .iter()
            .find(|system| system.name == "oracle:a+b")
            .unwrap();
        assert_eq!(en_oracle.counts.ref_tokens, 2);
        assert_eq!(fr_oracle.counts.ref_tokens, 1);
        assert_eq!(en_oracle.counts.errors, 0);
        assert_eq!(fr_oracle.counts.errors, 0);
    }

    #[test]
    fn mixed_language_normalization_applies_language_rules_consistently() {
        let corpus = corpus(
            vec![item(
                "one",
                Split::Test,
                &[("en", "café"), ("fr", "bonjour")],
            )],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "café bonjour")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let en = system(&report, Some("misc"), "en", "a");
        let fr = system(&report, Some("misc"), "fr", "a");
        assert_eq!(en.counts.ref_tokens, 1);
        assert_eq!(en.counts.errors, 0);
        assert_eq!(fr.counts.ref_tokens, 1);
        assert_eq!(fr.counts.errors, 0);
    }

    #[test]
    fn region_variants_of_same_language_share_normalization_and_group() {
        let corpus = corpus(
            vec![item(
                "one",
                Split::Test,
                &[("en-US", "café"), ("en-GB", "hello")],
            )],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "café hello")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let languages: Vec<&str> = report
            .languages
            .iter()
            .map(|group| group.language.as_str())
            .collect();
        assert_eq!(languages, vec!["en-US"]);
        let group = report
            .languages
            .iter()
            .find(|group| group.language == "en-US")
            .unwrap();
        let system = group
            .systems
            .iter()
            .find(|system| system.name == "a")
            .unwrap();
        assert_eq!(system.counts.ref_tokens, 2);
        assert_eq!(system.counts.errors, 0);
    }

    #[test]
    fn tuning_eligible_dev_item_gets_threshold_decision() {
        let corpus = corpus(
            vec![item("one", Split::Dev, &[("en", "hello world")])],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "hello word"), ("b", "yellow world")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Dev), false).unwrap();
        assert!(report.tuning_eligible);
        let language = report
            .languages
            .iter()
            .find(|group| group.language == "en")
            .unwrap();
        assert_eq!(language.decision, "meets_threshold");
        let comparison = language
            .oracle_comparisons
            .iter()
            .find(|comparison| comparison.oracle == "oracle:a+b")
            .unwrap();
        assert!(comparison.meets_minimum_reduction);
        assert!(comparison.error_reduction >= 0.20);
    }

    #[test]
    fn test_split_and_legacy_runs_cannot_choose_a_tuning_decision() {
        let corpus_test = corpus(
            vec![item("one", Split::Test, &[("en", "hello world")])],
            all_uses(),
        );
        let run_test = run(&corpus_test, &[("a", "hello word"), ("b", "yellow world")]);
        let report =
            merge_ceiling_split_strict(&corpus_test, &run_test, Some(Split::Test), false).unwrap();
        assert!(!report.tuning_eligible);
        assert_eq!(report.languages[0].decision, "diagnostic_only");

        let corpus_dev = corpus(
            vec![item("one", Split::Dev, &[("en", "hello world")])],
            all_uses(),
        );
        let mut legacy = run(&corpus_dev, &[("a", "hello word"), ("b", "yellow world")]);
        legacy.allowed_uses.clear();
        let report =
            merge_ceiling_split_strict(&corpus_dev, &legacy, Some(Split::Dev), false).unwrap();
        assert!(!report.tuning_eligible);
        assert_eq!(report.languages[0].decision, "diagnostic_only");

        let corpus_eval_only = corpus(
            vec![item("one", Split::Dev, &[("en", "hello world")])],
            vec![AllowedUse::Evaluation],
        );
        let run_eval_only = run(
            &corpus_eval_only,
            &[("a", "hello word"), ("b", "yellow world")],
        );
        let report =
            merge_ceiling_split_strict(&corpus_eval_only, &run_eval_only, Some(Split::Dev), false)
                .unwrap();
        assert!(!report.tuning_eligible);
        assert_eq!(report.languages[0].decision, "diagnostic_only");
    }

    #[test]
    fn difference_interval_uses_oracle_minus_best_single_sign() {
        let corpus = corpus(
            vec![
                item("one", Split::Test, &[("en", "hello world")]),
                item("two", Split::Test, &[("en", "hello world")]),
            ],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "hello word"), ("b", "yellow world")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let comparison = report
            .languages
            .iter()
            .find(|group| group.language == "en")
            .unwrap()
            .oracle_comparisons
            .iter()
            .find(|comparison| comparison.oracle == "oracle:a+b")
            .unwrap();
        assert_eq!(comparison.error_reduction, 1.0);
        assert!(comparison.wer_difference < 0.0);
        let interval = comparison.difference_interval.unwrap();
        assert!(interval.lower < 0.0);
        assert!(interval.upper < 0.0);
    }

    #[test]
    fn oracle_below_twenty_percent_reduction_is_below_threshold() {
        let corpus = corpus(
            vec![item("one", Split::Dev, &[("en", "a b c d e f g h i j")])],
            all_uses(),
        );
        let run = run(
            &corpus,
            &[("a", "x x x x x x x x x x"), ("b", "x x x x x x x x x x")],
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Dev), false).unwrap();
        let language = &report.languages[0];
        let comparison = language
            .oracle_comparisons
            .iter()
            .find(|comparison| comparison.oracle == "oracle:a+b")
            .unwrap();
        assert_eq!(comparison.error_reduction, 0.0);
        assert!(!comparison.meets_minimum_reduction);
        assert_eq!(language.decision, "below_threshold");
    }

    #[test]
    fn missing_model_result_is_skipped_instead_of_changing_other_denominators() {
        let corpus = corpus(
            vec![item("one", Split::Test, &[("en", "hello world")])],
            all_uses(),
        );
        let mut run = run(&corpus, &[("a", "hello world"), ("b", "hello world")]);
        run.systems
            .get_mut("b")
            .unwrap()
            .get_mut("one")
            .unwrap()
            .error = Some("failed".into());
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        assert_eq!(report.missing_items, 1);
        assert!(report.groups.is_empty());
        assert!(report.languages.is_empty());
    }

    #[test]
    fn unsupported_language_model_is_excluded_from_group_and_not_missing() {
        let corpus = corpus(
            vec![item("zh-one", Split::Test, &[("zh", "你好")])],
            all_uses(),
        );
        let systems = BTreeMap::from([
            (
                "english_only".into(),
                BTreeMap::from([("zh-one".into(), failed_unsupported())]),
            ),
            (
                "multi_a".into(),
                BTreeMap::from([("zh-one".into(), result("你好"))]),
            ),
            (
                "multi_b".into(),
                BTreeMap::from([("zh-one".into(), result("你好"))]),
            ),
        ]);
        let run = run_custom(
            &corpus,
            vec![
                model_spec("english_only", Some(&["en"])),
                model_spec("multi_a", None),
                model_spec("multi_b", None),
            ],
            systems,
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        assert_eq!(report.missing_items, 0);
        assert!(report.unsupported_groups.iter().any(|group| {
            group.system == "english_only"
                && group.domain == "misc"
                && group.language == "zh"
                && group.items == 1
        }));
        let zh = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "zh")
            .unwrap();
        assert!(zh.systems.iter().any(|system| system.name == "multi_a"));
        assert!(zh.systems.iter().any(|system| system.name == "multi_b"));
        assert!(
            zh.systems
                .iter()
                .any(|system| system.name == "oracle:multi_a+multi_b")
        );
        assert!(
            !zh.systems
                .iter()
                .any(|system| system.name == "english_only")
        );
        assert!(
            !zh.systems
                .iter()
                .any(|system| system.name.contains("english_only"))
        );
        let oracle = zh
            .systems
            .iter()
            .find(|system| system.name == "oracle:multi_a+multi_b")
            .unwrap();
        assert_eq!(oracle.counts.errors, 0);
    }

    #[test]
    fn mixed_language_item_keeps_supported_groups_and_skips_unsupported_model() {
        let corpus = corpus(
            vec![item(
                "mixed",
                Split::Test,
                &[("en", "hello"), ("zh", "你好")],
            )],
            all_uses(),
        );
        let systems = BTreeMap::from([
            (
                "english_only".into(),
                BTreeMap::from([("mixed".into(), failed_unsupported())]),
            ),
            (
                "multilingual".into(),
                BTreeMap::from([("mixed".into(), result("hello 你好"))]),
            ),
        ]);
        let run = run_custom(
            &corpus,
            vec![
                model_spec("english_only", Some(&["en"])),
                model_spec("multilingual", None),
            ],
            systems,
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        assert_eq!(report.missing_items, 0);
        assert!(report.unsupported_groups.iter().any(|group| {
            group.system == "english_only" && group.language == "zh" && group.items == 1
        }));
        assert!(
            !report
                .groups
                .iter()
                .any(|group| group.domain.as_deref() == Some("misc") && group.language == "en")
        );
        let zh = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "zh")
            .unwrap();
        assert_eq!(zh.systems.len(), 1);
        assert_eq!(zh.systems[0].name, "multilingual");
        assert_eq!(zh.systems[0].counts.errors, 0);
    }

    #[test]
    fn partial_mixed_coverage_drops_item_consistently_and_uses_real_decision_oracle() {
        let corpus = corpus(
            vec![
                item("mixed", Split::Dev, &[("en", "hello"), ("zh", "你好")]),
                item("en-extra", Split::Dev, &[("en", "alpha beta gamma")]),
            ],
            all_uses(),
        );
        let systems = BTreeMap::from([
            (
                "english_only".into(),
                BTreeMap::from([
                    ("mixed".into(), failed_unsupported()),
                    ("en-extra".into(), result("x beta gamma")),
                ]),
            ),
            (
                "multi_a".into(),
                BTreeMap::from([
                    ("mixed".into(), result("hello 你好")),
                    ("en-extra".into(), result("alpha y gamma")),
                ]),
            ),
            (
                "multi_b".into(),
                BTreeMap::from([
                    ("mixed".into(), result("hello 你好")),
                    ("en-extra".into(), result("alpha beta z")),
                ]),
            ),
        ]);
        let run = run_custom(
            &corpus,
            vec![
                model_spec("english_only", Some(&["en"])),
                model_spec("multi_a", None),
                model_spec("multi_b", None),
            ],
            systems,
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Dev), false).unwrap();
        assert_eq!(report.missing_items, 0);

        let en = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "en")
            .unwrap();
        assert!(en.tuning_eligible);
        assert_eq!(
            en.decision_oracle.as_deref(),
            Some("oracle:english_only+multi_a+multi_b")
        );
        assert!(
            en.systems
                .iter()
                .any(|system| system.name == "oracle:english_only+multi_a+multi_b")
        );
        assert_eq!(en.decision, "meets_threshold");
        for system in &en.systems {
            assert_eq!(
                system.counts.ref_tokens, 3,
                "{} should see only en-extra, not mixed/en",
                system.name
            );
        }
        assert_eq!(
            system(
                &report,
                Some("misc"),
                "en",
                "oracle:english_only+multi_a+multi_b"
            )
            .counts
            .errors,
            0
        );

        let zh = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "zh")
            .unwrap();
        assert_eq!(
            zh.decision_oracle.as_deref(),
            Some("oracle:multi_a+multi_b")
        );
        assert!(
            zh.systems
                .iter()
                .any(|system| system.name == "oracle:multi_a+multi_b")
        );
        assert!(
            !zh.systems
                .iter()
                .any(|system| system.name == "english_only")
        );
        for system in &zh.systems {
            assert_eq!(
                system.counts.ref_tokens, 2,
                "{} should see mixed/zh consistently",
                system.name
            );
        }
        assert!(report.unsupported_groups.iter().any(|group| {
            group.system == "english_only"
                && group.domain == "misc"
                && group.language == "zh"
                && group.items == 1
        }));
    }

    #[test]
    fn single_model_dev_run_is_diagnostic_only_without_oracle() {
        let corpus = corpus(
            vec![item("one", Split::Dev, &[("en", "hello world")])],
            all_uses(),
        );
        let run = run(&corpus, &[("only", "hello word")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Dev), false).unwrap();
        assert!(!report.tuning_eligible);
        let language = &report.languages[0];
        assert!(language.oracle_comparisons.is_empty());
        assert_eq!(language.decision, "diagnostic_only");
        assert_eq!(language.systems.len(), 1);
    }

    #[test]
    fn tuning_eligibility_is_per_language_and_reports_blocked_items() {
        let mut corpus = corpus(
            vec![
                item("en-one", Split::Dev, &[("en", "hello world")]),
                item("zh-one", Split::Dev, &[("zh", "你好")]),
            ],
            all_uses(),
        );
        corpus.sources.insert(
            "eval_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Evaluation],
            },
        );
        corpus.items[1].source_id = Some("eval_only".into());
        let mut systems = BTreeMap::new();
        for (name, en_text, zh_text) in [
            ("a", "hello word", "wrong a"),
            ("b", "yellow world", "wrong b"),
        ] {
            systems.insert(
                name.into(),
                BTreeMap::from([
                    ("en-one".into(), result(en_text)),
                    ("zh-one".into(), result(zh_text)),
                ]),
            );
        }
        let run = run_custom(
            &corpus,
            vec![model_spec("a", None), model_spec("b", None)],
            systems,
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Dev), false).unwrap();
        assert!(report.tuning_eligible);
        let en = report
            .languages
            .iter()
            .find(|group| group.language == "en")
            .unwrap();
        let zh = report
            .languages
            .iter()
            .find(|group| group.language == "zh")
            .unwrap();
        assert!(en.tuning_eligible);
        assert_eq!(en.decision, "meets_threshold");
        assert!(!zh.tuning_eligible);
        assert_eq!(zh.tuning_blocked_items, 1);
        assert_eq!(zh.decision, "diagnostic_only");
        assert_eq!(report.tuning_blocked_items, vec!["zh-one".to_owned()]);
        assert!(report.tuning_blocked_languages.contains(&"zh".to_owned()));
        assert!(!report.tuning_blocked_languages.contains(&"en".to_owned()));
    }

    #[test]
    fn three_models_include_pairs_all_and_disagreement() {
        let corpus = corpus(
            vec![item(
                "one",
                Split::Test,
                &[("en", "alpha beta gamma delta")],
            )],
            all_uses(),
        );
        let run = run(
            &corpus,
            &[
                ("a", "x beta gamma delta"),
                ("b", "y beta gamma delta"),
                ("c", "alpha beta z delta"),
            ],
        );
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let group = report
            .groups
            .iter()
            .find(|group| group.domain.as_deref() == Some("misc") && group.language == "en")
            .unwrap();
        let names: Vec<&str> = group
            .systems
            .iter()
            .map(|system| system.name.as_str())
            .collect();
        for name in ["oracle:a+b", "oracle:a+c", "oracle:b+c", "oracle:a+b+c"] {
            assert!(names.contains(&name), "missing {name} in {names:?}");
        }
        assert_eq!(
            system(&report, Some("misc"), "en", "oracle:a+b")
                .counts
                .errors,
            1
        );
        assert_eq!(
            system(&report, Some("misc"), "en", "oracle:a+c")
                .counts
                .errors,
            0
        );
        assert_eq!(
            system(&report, Some("misc"), "en", "oracle:b+c")
                .counts
                .errors,
            0
        );
        assert_eq!(
            system(&report, Some("misc"), "en", "oracle:a+b+c")
                .counts
                .errors,
            0
        );
        let disagreement = group.disagreement.as_ref().unwrap();
        assert_eq!(disagreement.compared_reference_tokens, 4);
        assert_eq!(disagreement.disagreement_tokens, 2);
        assert_eq!(disagreement.oracle_correct_at_disagreement, 2);
        assert_eq!(disagreement.model_right["c"], 1);
        assert_eq!(disagreement.model_right["a"], 1);
        assert_eq!(disagreement.model_right["b"], 1);
        assert_eq!(disagreement.model_solely_right["c"], 1);
    }

    #[test]
    fn error_breakdown_totals_match_score_item() {
        use crate::score::score_item;
        let cases: [(&str, u64, u64, u64, u64); 4] = [
            ("one two three four", 0, 0, 0, 0),
            ("one wrong three four", 1, 1, 0, 0),
            ("one three four", 1, 0, 1, 0),
            ("one extra two three four", 1, 0, 0, 1),
        ];
        for (transcript, errors, substitutions, deletions, insertions) in cases {
            let corpus = corpus(
                vec![item("one", Split::Test, &[("en", "one two three four")])],
                all_uses(),
            );
            let run = run(&corpus, &[("a", transcript)]);
            let report =
                merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
            let counts = system(&report, Some("misc"), "en", "a").counts;
            assert_eq!(counts.errors, errors, "{transcript}");
            assert_eq!(counts.substitutions, substitutions, "{transcript}");
            assert_eq!(counts.deletions, deletions, "{transcript}");
            assert_eq!(counts.insertions, insertions, "{transcript}");
            let scored = score_item(&corpus.items[0].reference, transcript).unwrap();
            let en = scored.by_language.get("en").unwrap();
            assert_eq!(counts.ref_tokens, en.ref_words, "{transcript}");
            assert_eq!(
                counts.errors, en.errors,
                "{transcript} differs from score_item"
            );
            assert_eq!(
                counts.errors,
                counts.substitutions + counts.deletions + counts.insertions,
                "{transcript}"
            );
        }
    }

    #[test]
    fn render_text_includes_intervals_and_deltas() {
        let corpus = corpus(
            vec![
                item("one", Split::Test, &[("en", "hello world")]),
                item("two", Split::Test, &[("en", "hello world")]),
            ],
            all_uses(),
        );
        let run = run(&corpus, &[("a", "hello word"), ("b", "yellow world")]);
        let report = merge_ceiling_split_strict(&corpus, &run, Some(Split::Test), false).unwrap();
        let text = report.render_text();
        assert!(text.contains("WER delta"), "{text}");
        assert!(text.contains("[-50.00, -50.00]"), "{text}");
        assert!(text.contains("["), "{text}");
    }
}
