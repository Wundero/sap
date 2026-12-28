//! Per-language and per-domain scoring reports.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::manifest::{AllowedUse, AllowedUseError, Corpus, ExcludedItems, ReferenceKind, Split};
use crate::normalize::{NORMALIZATION_VERSION, ScoringUnit, same_language, scoring_unit};
use crate::runner::{LanguageMode, RunRecord};
use crate::score::{Counts, score_item};
use crate::stats::{Interval, bootstrap_difference, bootstrap_wer};

const BOOTSTRAP_ITERATIONS: usize = 1_000;

/// Comparison verdict against a baseline system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// The interval is entirely below the allowed regression band.
    Improved,
    /// The interval is entirely above the allowed regression band.
    Regressed,
    /// The interval overlaps the allowed regression band or is unavailable.
    Unclear,
}

/// Paired score comparison for one group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    /// System being compared with.
    pub other_system: String,
    /// Current WER minus the other system's WER on common items.
    pub difference: f64,
    /// Paired session bootstrap interval for the difference.
    pub interval: Option<Interval>,
    /// Verdict after applying tolerance.
    pub change: Change,
    /// Number of common items included.
    pub items_compared: usize,
    /// Number of seeded sessions included.
    pub sessions_compared: usize,
}

/// Scores for one domain and language.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupReport {
    /// Audio domain.
    pub domain: String,
    /// Reference language tag.
    pub language: String,
    /// Unit scored for this language (words or characters).
    #[serde(default)]
    pub unit: ScoringUnit,
    /// Seeded sessions contributing words.
    pub sessions: usize,
    /// Reference-word and error totals.
    pub counts: Counts,
    /// Word error rate over the group.
    pub wer: f64,
    /// Session bootstrap interval for WER.
    pub interval: Option<Interval>,
    /// Comparison with the same system in the baseline run.
    pub baseline: Option<Comparison>,
    /// Comparisons with every individual model in this run (consensus only).
    #[serde(default)]
    pub individual_models: Vec<Comparison>,
    /// Comparison with the best individual model in this run (consensus only).
    pub best_model: Option<Comparison>,
}

/// Scores for one model or consensus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemReport {
    /// Model label or `consensus`.
    pub name: String,
    /// Results by domain and language.
    pub groups: Vec<GroupReport>,
    /// Human-referenced items with a failed or absent system result.
    pub missing_items: usize,
    /// Human-referenced items whose reference had no scoreable words.
    pub unscoreable_items: usize,
    /// Groups this system does not support, excluded from scoring.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_groups: Vec<UnsupportedGroup>,
    /// Speed, real-time factor, and GPU memory measurements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance: Option<Performance>,
    /// Language detection accuracy for auto-detected runs, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_detection: Option<LanguageDetection>,
}

/// A domain and language a model does not support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsupportedGroup {
    /// Audio domain.
    pub domain: String,
    /// Unsupported reference language tag.
    pub language: String,
    /// Human-referenced items with this unsupported language.
    pub items: usize,
}

/// Latency, real-time factor, and GPU memory summary for one system in a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Performance {
    /// Items with measured latency and audio duration.
    pub timed_items: usize,
    /// Total audio duration of timed items in milliseconds.
    pub audio_ms: u64,
    /// Total transcription latency of timed items in milliseconds.
    pub latency_ms: u64,
    /// Processing latency divided by audio duration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_time_factor: Option<f64>,
    /// Mean per-item latency in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_latency_ms: Option<f64>,
    /// Median per-item latency in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_latency_ms: Option<f64>,
    /// 95th percentile per-item latency in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95_latency_ms: Option<f64>,
    /// Peak GPU memory observed during the run, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_gpu_memory_mb: Option<u64>,
}

/// Counts used to report language detection accuracy for one reference language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageDetectionCounts {
    /// Eligible single-language items with a usable result.
    pub items: usize,
    /// Items where the model reported a detected language.
    pub detected: usize,
    /// Items where the detected language matched the reference.
    pub correct: usize,
}

/// Language detection accuracy for single-language corpus items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LanguageDetection {
    /// Eligible single-language items with a usable result.
    pub items: usize,
    /// Items where the model reported a detected language.
    pub detected: usize,
    /// Items where the detected language matched the reference.
    pub correct: usize,
    /// Correct items divided by eligible items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<f64>,
    /// Accuracy counts by reference language.
    #[serde(default)]
    pub by_language: BTreeMap<String, LanguageDetectionCounts>,
}

/// An expected domain and language combination with no scored corpus item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageGap {
    /// Missing domain.
    pub domain: String,
    /// Missing language.
    pub language: String,
}

/// Complete aggregate report; contains no hypotheses or restricted text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// Corpus version scored.
    pub corpus_version: String,
    /// Split included, or `None` when dev and test were scored together.
    pub split: Option<Split>,
    /// Version of the text normalization rules.
    pub normalization_version: String,
    /// Allowed regression band for comparisons.
    pub tolerance: f64,
    /// Items excluded because their reference was model-generated.
    pub excluded_model_references: usize,
    /// Items left out by allowed-use checks applied to this report.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_by_allowed_uses: Vec<ExcludedItems>,
    /// Missing expected groups when the manifest declares coverage.
    pub coverage_gaps: Option<Vec<CoverageGap>>,
    /// System results in display order.
    pub systems: Vec<SystemReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    domain: String,
    language: String,
}

#[derive(Debug, Clone)]
struct Contribution {
    item_id: String,
    session: String,
    group: GroupKey,
    counts: Counts,
}

#[derive(Debug, Default)]
struct Evidence {
    contributions: Vec<Contribution>,
    missing_items: usize,
    unscoreable_items: usize,
    unsupported: BTreeMap<GroupKey, usize>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReportError {
    /// The run was produced for a different corpus version.
    #[error("run corpus version {run:?} does not match manifest version {manifest:?}")]
    RunCorpusMismatch {
        /// Version recorded in the run.
        run: String,
        /// Version in the manifest.
        manifest: String,
    },
    /// The baseline was produced for a different corpus version.
    #[error("baseline corpus version {baseline:?} does not match manifest version {manifest:?}")]
    BaselineCorpusMismatch {
        /// Version recorded in the baseline.
        baseline: String,
        /// Version in the manifest.
        manifest: String,
    },
    /// A requested system name is missing from one saved run.
    #[error("run {run:?} has no system {system:?}")]
    SystemNotFound {
        /// Run label.
        run: String,
        /// Requested system.
        system: String,
    },
    /// A multi-model run has no consensus system and no single obvious system.
    #[error("run {run:?} has multiple systems {systems:?}; pass --system to select one")]
    AmbiguousSystem {
        /// Run label.
        run: String,
        /// Systems present in the run.
        systems: Vec<String>,
    },
    /// Allowed-use filtering failed.
    #[error(transparent)]
    AllowedUse(#[from] AllowedUseError),
}

/// Scores all items in a run, optionally comparing with a baseline.
pub fn report(
    corpus: &Corpus,
    run: &RunRecord,
    baseline: Option<&RunRecord>,
    tolerance: f64,
) -> Result<Report, ReportError> {
    report_split(corpus, run, baseline, tolerance, None)
}

/// Scores one split, or both when `split` is `None`.
pub fn report_split(
    corpus: &Corpus,
    run: &RunRecord,
    baseline: Option<&RunRecord>,
    tolerance: f64,
    split: Option<Split>,
) -> Result<Report, ReportError> {
    report_split_strict(corpus, run, baseline, tolerance, split, false)
}

/// Scores one split, failing in strict mode when allowed-use filtering excludes items.
pub fn report_split_strict(
    corpus: &Corpus,
    run: &RunRecord,
    baseline: Option<&RunRecord>,
    tolerance: f64,
    split: Option<Split>,
    strict: bool,
) -> Result<Report, ReportError> {
    if run.corpus_version != corpus.version {
        return Err(ReportError::RunCorpusMismatch {
            run: run.corpus_version.clone(),
            manifest: corpus.version.clone(),
        });
    }
    if let Some(baseline) = baseline
        && baseline.corpus_version != corpus.version
    {
        return Err(ReportError::BaselineCorpusMismatch {
            baseline: baseline.corpus_version.clone(),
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
    let tolerance = tolerance.max(0.0);
    let excluded_model_references = corpus
        .items
        .iter()
        .filter(|item| {
            split.is_none_or(|split| item.split == split)
                && item.reference.kind == ReferenceKind::ModelGenerated
        })
        .count();
    let coverage_gaps = corpus.coverage.as_ref().map(|coverage| {
        let present: BTreeSet<(String, String)> = corpus
            .items
            .iter()
            .filter(|item| split.is_none_or(|split| item.split == split))
            .filter(|item| item.reference.kind == ReferenceKind::HumanVerified)
            .flat_map(|item| {
                item.reference
                    .segments
                    .iter()
                    .map(|segment| (item.domain.clone(), segment.language.clone()))
            })
            .collect();
        coverage
            .domains
            .iter()
            .flat_map(|domain| {
                coverage
                    .languages
                    .iter()
                    .filter(|language| !present.contains(&(domain.clone(), (*language).clone())))
                    .map(move |language| CoverageGap {
                        domain: domain.clone(),
                        language: language.clone(),
                    })
            })
            .collect()
    });
    let names = system_order(run);

    let capabilities = system_languages(run);
    let current: BTreeMap<&str, Evidence> = names
        .iter()
        .map(|name| {
            (
                name.as_str(),
                collect_evidence(
                    corpus,
                    run,
                    name,
                    split,
                    capabilities.get(name.as_str()).and_then(Option::as_deref),
                ),
            )
        })
        .collect();
    let previous: BTreeMap<&str, Evidence> = baseline
        .map(|baseline| {
            let baseline_capabilities = system_languages(baseline);
            names
                .iter()
                .filter(|name| baseline.systems.contains_key(*name))
                .map(|name| {
                    (
                        name.as_str(),
                        collect_evidence(
                            corpus,
                            baseline,
                            name,
                            split,
                            baseline_capabilities
                                .get(name.as_str())
                                .and_then(Option::as_deref),
                        ),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let mut systems = Vec::new();
    for (system_index, name) in names.iter().enumerate() {
        let evidence = &current[name.as_str()];
        let grouped = by_group(&evidence.contributions);
        let mut groups = Vec::new();
        for (group_index, (group, sessions)) in grouped.iter().enumerate() {
            let counts = sessions
                .values()
                .fold(Counts::default(), |mut total, counts| {
                    total.add(*counts);
                    total
                });
            let Some(wer) = counts.wer() else {
                continue;
            };
            let seed = group_seed(group, system_index, group_index);
            let baseline_comparison = previous.get(name.as_str()).and_then(|baseline| {
                compare(
                    &evidence.contributions,
                    &baseline.contributions,
                    group,
                    name.clone(),
                    tolerance,
                    seed ^ 0x9e37_79b9_7f4a_7c15,
                )
            });
            let individual_models = if name == "consensus" {
                names
                    .iter()
                    .filter(|model| model.as_str() != "consensus")
                    .enumerate()
                    .filter_map(|(model_index, model)| {
                        let other = &current[model.as_str()];
                        compare(
                            &evidence.contributions,
                            &other.contributions,
                            group,
                            model.clone(),
                            tolerance,
                            seed ^ 0x517c_c1b7_2722_0a95
                                ^ u64::try_from(model_index)
                                    .unwrap_or(0)
                                    .wrapping_mul(0x9e37_79b9_7f4a_7c15),
                        )
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let best_model = (name == "consensus")
                .then(|| {
                    let best_name = names
                        .iter()
                        .filter(|model| model.as_str() != "consensus")
                        .filter_map(|model| {
                            let other = &current[model.as_str()];
                            let other_counts = group_total(&other.contributions, group)?;
                            Some((model.as_str(), other_counts.wer()?))
                        })
                        .min_by(|left, right| left.1.total_cmp(&right.1))
                        .map(|(model, _)| model.to_owned())?;
                    individual_models
                        .iter()
                        .find(|comparison| comparison.other_system == best_name)
                        .cloned()
                })
                .flatten();
            groups.push(GroupReport {
                domain: group.domain.clone(),
                language: group.language.clone(),
                unit: scoring_unit(&group.language),
                sessions: sessions.len(),
                counts,
                wer,
                interval: session_counts(sessions)
                    .and_then(|entries| bootstrap_wer(&entries, BOOTSTRAP_ITERATIONS, seed)),
                baseline: baseline_comparison,
                individual_models,
                best_model,
            });
        }
        let capabilities_for_system = capabilities.get(name.as_str()).and_then(Option::as_deref);
        systems.push(SystemReport {
            name: name.clone(),
            groups,
            missing_items: evidence.missing_items,
            unscoreable_items: evidence.unscoreable_items,
            unsupported_groups: evidence
                .unsupported
                .iter()
                .map(|(group, items)| UnsupportedGroup {
                    domain: group.domain.clone(),
                    language: group.language.clone(),
                    items: *items,
                })
                .collect(),
            performance: performance_summary(corpus, run, name, split),
            language_detection: language_detection(
                corpus,
                run,
                name,
                split,
                capabilities_for_system,
            ),
        });
    }

    Ok(Report {
        corpus_version: corpus.version.clone(),
        split,
        normalization_version: NORMALIZATION_VERSION.into(),
        tolerance,
        excluded_model_references,
        excluded_by_allowed_uses,
        coverage_gaps,
        systems,
    })
}

fn system_order(run: &RunRecord) -> Vec<String> {
    let mut names: Vec<String> = run
        .models
        .iter()
        .map(|model| model.name.clone())
        .filter(|name| run.systems.contains_key(name))
        .collect();
    if run.systems.contains_key("consensus") {
        names.push("consensus".into());
    }
    for name in run.systems.keys() {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

fn system_languages(run: &RunRecord) -> BTreeMap<String, Option<Vec<String>>> {
    let mut languages = BTreeMap::new();
    let mut unrestricted = false;
    let mut consensus: Vec<String> = Vec::new();
    for model in &run.models {
        languages.insert(model.name.clone(), model.languages.clone());
        match &model.languages {
            None => unrestricted = true,
            Some(supported) => {
                for language in supported {
                    if !consensus
                        .iter()
                        .any(|candidate| same_language(candidate, language))
                    {
                        consensus.push(language.clone());
                    }
                }
            }
        }
    }
    languages.insert(
        "consensus".into(),
        if unrestricted || run.models.is_empty() {
            None
        } else {
            Some(consensus)
        },
    );
    languages
}

fn supports_language(languages: Option<&[String]>, language: &str) -> bool {
    languages.is_none_or(|languages| {
        languages
            .iter()
            .any(|supported| same_language(supported, language))
    })
}

fn collect_evidence(
    corpus: &Corpus,
    run: &RunRecord,
    system: &str,
    split: Option<Split>,
    languages: Option<&[String]>,
) -> Evidence {
    let mut evidence = Evidence::default();
    let results = run.systems.get(system);
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split)
            || item.reference.kind != ReferenceKind::HumanVerified
        {
            continue;
        }
        let mut seen = BTreeSet::new();
        let mut supported = false;
        for segment in &item.reference.segments {
            if !seen.insert(segment.language.as_str()) {
                continue;
            }
            if supports_language(languages, &segment.language) {
                supported = true;
            } else {
                *evidence
                    .unsupported
                    .entry(GroupKey {
                        domain: item.domain.clone(),
                        language: segment.language.clone(),
                    })
                    .or_default() += 1;
            }
        }
        if !supported {
            continue;
        }
        let Some(result) = results.and_then(|results| results.get(&item.id)) else {
            evidence.missing_items += 1;
            continue;
        };
        if !result.is_usable() {
            evidence.missing_items += 1;
            continue;
        }
        let hypothesis = result.transcript.as_deref().unwrap_or_default();
        let Ok(mut score) = score_item(&item.reference, hypothesis) else {
            evidence.unscoreable_items += 1;
            continue;
        };
        score
            .by_language
            .retain(|language, _| supports_language(languages, language));
        for (language, counts) in score.by_language {
            evidence.contributions.push(Contribution {
                item_id: item.id.clone(),
                session: item.session.clone(),
                group: GroupKey {
                    domain: item.domain.clone(),
                    language,
                },
                counts,
            });
        }
    }
    evidence
}

fn by_group(contributions: &[Contribution]) -> BTreeMap<GroupKey, BTreeMap<String, Counts>> {
    let mut groups: BTreeMap<GroupKey, BTreeMap<String, Counts>> = BTreeMap::new();
    for contribution in contributions {
        groups
            .entry(contribution.group.clone())
            .or_default()
            .entry(contribution.session.clone())
            .or_default()
            .add(contribution.counts);
    }
    groups
}

fn session_counts(sessions: &BTreeMap<String, Counts>) -> Option<Vec<Counts>> {
    (sessions.len() >= 2).then(|| sessions.values().copied().collect())
}

fn group_total(contributions: &[Contribution], group: &GroupKey) -> Option<Counts> {
    let mut total = Counts::default();
    let mut found = false;
    for contribution in contributions {
        if &contribution.group == group {
            total.add(contribution.counts);
            found = true;
        }
    }
    found.then_some(total)
}

fn compare(
    current: &[Contribution],
    other: &[Contribution],
    group: &GroupKey,
    other_system: String,
    tolerance: f64,
    seed: u64,
) -> Option<Comparison> {
    let current_items: BTreeMap<&str, &Contribution> = current
        .iter()
        .filter(|contribution| &contribution.group == group)
        .map(|contribution| (contribution.item_id.as_str(), contribution))
        .collect();
    let other_items: BTreeMap<&str, &Contribution> = other
        .iter()
        .filter(|contribution| &contribution.group == group)
        .map(|contribution| (contribution.item_id.as_str(), contribution))
        .collect();
    let common: Vec<(&Contribution, &Contribution)> = current_items
        .iter()
        .filter_map(|(id, left)| other_items.get(id).map(|right| (*left, *right)))
        .collect();
    if common.is_empty() {
        return None;
    }

    let mut sessions: BTreeMap<&str, (Counts, Counts)> = BTreeMap::new();
    let mut total_current = Counts::default();
    let mut total_other = Counts::default();
    for (left, right) in &common {
        total_current.add(left.counts);
        total_other.add(right.counts);
        let entry = sessions.entry(left.session.as_str()).or_default();
        entry.0.add(left.counts);
        entry.1.add(right.counts);
    }
    let difference = total_current.wer()? - total_other.wer()?;
    let session_values: Vec<(Counts, Counts)> = sessions.values().copied().collect();
    let interval = bootstrap_difference(&session_values, BOOTSTRAP_ITERATIONS, seed);
    let change = classify(interval, tolerance);
    Some(Comparison {
        other_system,
        difference,
        interval,
        change,
        items_compared: common.len(),
        sessions_compared: sessions.len(),
    })
}

fn classify(interval: Option<Interval>, tolerance: f64) -> Change {
    match interval {
        Some(interval) if interval.upper < -tolerance => Change::Improved,
        Some(interval) if interval.lower > tolerance => Change::Regressed,
        _ => Change::Unclear,
    }
}

fn group_seed(group: &GroupKey, system: usize, index: usize) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in group
        .domain
        .bytes()
        .chain(std::iter::once(0))
        .chain(group.language.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash ^ (u64::try_from(system).unwrap_or(0) << 32) ^ u64::try_from(index).unwrap_or(0)
}

/// Side-by-side comparison of one selected system from each saved run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideBySideReport {
    /// Corpus version scored.
    pub corpus_version: String,
    /// Split included, or `None` when dev and test were scored together.
    pub split: Option<Split>,
    /// Version of the text normalization rules.
    pub normalization_version: String,
    /// Items left out by allowed-use checks applied to this comparison.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_by_allowed_uses: Vec<ExcludedItems>,
    /// One entry per saved run in command order.
    pub runs: Vec<SideBySideRun>,
    /// Per-group WER side by side for all runs.
    pub groups: Vec<SideBySideGroup>,
}

/// One saved run in a side-by-side comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideBySideRun {
    /// Run label, usually the saved file stem.
    pub label: String,
    /// Selected system name within the run.
    pub system: String,
    /// Human-referenced items with a failed or absent system result.
    pub missing_items: usize,
    /// Human-referenced items whose reference had no scoreable words.
    pub unscoreable_items: usize,
    /// Scored groups for this run.
    pub groups: Vec<GroupReport>,
    /// Groups this system does not support.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_groups: Vec<UnsupportedGroup>,
    /// Speed, real-time factor, and GPU memory measurements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance: Option<Performance>,
    /// Language detection accuracy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_detection: Option<LanguageDetection>,
}

/// One group in a side-by-side comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideBySideGroup {
    /// Audio domain.
    pub domain: String,
    /// Reference language tag.
    pub language: String,
    /// Unit scored for this language (words or characters).
    pub unit: ScoringUnit,
    /// Values per run in command order.
    pub runs: Vec<SideBySideValue>,
}

/// One run's score for one side-by-side group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideBySideValue {
    /// Run label.
    pub label: String,
    /// Selected system name.
    pub system: String,
    /// Word or character error rate, when scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer: Option<f64>,
    /// Reference-token and error totals, when scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<Counts>,
    /// Seeded sessions contributing tokens.
    pub sessions: usize,
}

/// Compares two or more saved runs side by side by selecting one system per run.
pub fn compare_runs(
    corpus: &Corpus,
    runs: &[(String, &RunRecord)],
    system: Option<&str>,
    tolerance: f64,
    split: Option<Split>,
) -> Result<SideBySideReport, ReportError> {
    compare_runs_strict(corpus, runs, system, tolerance, split, false)
}

/// Compares saved runs side by side, failing in strict mode when items are excluded.
pub fn compare_runs_strict(
    corpus: &Corpus,
    runs: &[(String, &RunRecord)],
    system: Option<&str>,
    tolerance: f64,
    split: Option<Split>,
    strict: bool,
) -> Result<SideBySideReport, ReportError> {
    let (mut filtered_corpus, evaluation_excluded) =
        corpus.filter_allowed(AllowedUse::Evaluation, strict)?;
    let mut excluded_by_allowed_uses: Vec<ExcludedItems> =
        evaluation_excluded.into_iter().collect();
    let prior_purposes: BTreeSet<AllowedUse> = runs
        .iter()
        .flat_map(|(_, run)| run.excluded_by_allowed_uses.iter())
        .map(|excluded| excluded.purpose)
        .filter(|purpose| *purpose != AllowedUse::Evaluation)
        .collect();
    for purpose in prior_purposes {
        for (_, run) in runs.iter().filter(|(_, run)| {
            run.excluded_by_allowed_uses
                .iter()
                .any(|excluded| excluded.purpose == purpose)
        }) {
            let (filtered, excluded) =
                run.filter_corpus_for_use(&filtered_corpus, purpose, strict)?;
            filtered_corpus = filtered;
            if let Some(excluded) = excluded {
                excluded_by_allowed_uses.push(excluded);
            }
        }
    }
    let corpus = &filtered_corpus;
    let mut side_by_side_runs = Vec::new();
    let mut selected_by_run = Vec::new();
    let mut group_order = Vec::<(String, String, ScoringUnit)>::new();
    let mut group_values: BTreeMap<(String, String), Vec<SideBySideValue>> = BTreeMap::new();
    for (label, run) in runs {
        let selected = select_system(run, system, label)?;
        selected_by_run.push(selected.clone());
        let report = report_split(corpus, run, None, tolerance, split)?;
        let system_report = report
            .systems
            .iter()
            .find(|candidate| candidate.name == selected)
            .cloned()
            .ok_or_else(|| ReportError::SystemNotFound {
                run: label.clone(),
                system: selected.clone(),
            })?;
        for group in &system_report.groups {
            let key = (group.domain.clone(), group.language.clone());
            if !group_order
                .iter()
                .any(|(domain, language, _)| domain == &group.domain && language == &group.language)
            {
                group_order.push((group.domain.clone(), group.language.clone(), group.unit));
            }
            group_values.entry(key).or_default().push(SideBySideValue {
                label: label.clone(),
                system: selected.clone(),
                wer: Some(group.wer),
                counts: Some(group.counts),
                sessions: group.sessions,
            });
        }
        side_by_side_runs.push(SideBySideRun {
            label: label.clone(),
            system: selected,
            missing_items: system_report.missing_items,
            unscoreable_items: system_report.unscoreable_items,
            groups: system_report.groups,
            unsupported_groups: system_report.unsupported_groups,
            performance: system_report.performance,
            language_detection: system_report.language_detection,
        });
    }
    let groups = group_order
        .into_iter()
        .map(|(domain, language, unit)| {
            let values = group_values
                .remove(&(domain.clone(), language.clone()))
                .unwrap_or_default();
            SideBySideGroup {
                domain,
                language,
                unit,
                runs: runs
                    .iter()
                    .zip(&selected_by_run)
                    .map(|((label, _), selected)| {
                        values
                            .iter()
                            .find(|value| &value.label == label)
                            .cloned()
                            .unwrap_or_else(|| SideBySideValue {
                                label: label.clone(),
                                system: selected.clone(),
                                wer: None,
                                counts: None,
                                sessions: 0,
                            })
                    })
                    .collect(),
            }
        })
        .collect();
    Ok(SideBySideReport {
        corpus_version: corpus.version.clone(),
        split,
        normalization_version: NORMALIZATION_VERSION.into(),
        excluded_by_allowed_uses,
        runs: side_by_side_runs,
        groups,
    })
}

fn select_system(
    run: &RunRecord,
    requested: Option<&str>,
    label: &str,
) -> Result<String, ReportError> {
    if let Some(name) = requested {
        if run.systems.contains_key(name) {
            return Ok(name.to_owned());
        }
        return Err(ReportError::SystemNotFound {
            run: label.to_owned(),
            system: name.to_owned(),
        });
    }
    if run.systems.contains_key("consensus") {
        return Ok("consensus".into());
    }
    if run.models.len() == 1 && run.systems.contains_key(&run.models[0].name) {
        return Ok(run.models[0].name.clone());
    }
    if run.systems.len() == 1
        && let Some(name) = run.systems.keys().next()
    {
        return Ok(name.clone());
    }
    Err(ReportError::AmbiguousSystem {
        run: label.to_owned(),
        systems: run.systems.keys().cloned().collect(),
    })
}

impl SideBySideReport {
    /// Renders a human-readable side-by-side comparison without transcripts.
    #[must_use]
    pub fn render_text(&self) -> String {
        let split = match self.split {
            Some(Split::Dev) => "dev",
            Some(Split::Test) => "test",
            None => "all",
        };
        let mut output = format!(
            "Corpus {} split {} side-by-side (normalization v{})\n",
            self.corpus_version, split, self.normalization_version
        );
        for excluded in &self.excluded_by_allowed_uses {
            output.push_str(&format!("Filtered data: {}\n", excluded.message()));
        }
        let columns: Vec<String> = self
            .runs
            .iter()
            .map(|run| format!("{} ({})", run.label, run.system))
            .collect();
        output.push_str(&format!("Group\t{}\n", columns.join("\t")));
        for group in &self.groups {
            let values = group
                .runs
                .iter()
                .map(|value| {
                    value
                        .wer
                        .map_or_else(|| "-".to_owned(), |wer| format!("{:.2}%", wer * 100.0))
                })
                .collect::<Vec<_>>();
            output.push_str(&format!(
                "{}/{}\t{}\n",
                group.domain,
                group.language,
                values.join("\t")
            ));
        }
        for run in &self.runs {
            output.push_str(&format!("\n{} ({})\n", run.label, run.system));
            if run.missing_items > 0 {
                output.push_str(&format!(
                    "  {} item(s) missing or failed\n",
                    run.missing_items
                ));
            }
            if let Some(detection) = &run.language_detection {
                output.push_str(&format!(
                    "  language detection: {}/{} correct ({:.2}%)\n",
                    detection.correct,
                    detection.items,
                    detection.accuracy.unwrap_or(0.0) * 100.0
                ));
            }
            if let Some(performance) = &run.performance {
                render_performance(&mut output, performance);
            }
        }
        output
    }
}

fn performance_summary(
    corpus: &Corpus,
    run: &RunRecord,
    system: &str,
    split: Option<Split>,
) -> Option<Performance> {
    let Some(results) = run.systems.get(system) else {
        return run
            .peak_gpu_memory_mb
            .map(|peak_gpu_memory_mb| Performance {
                timed_items: 0,
                audio_ms: 0,
                latency_ms: 0,
                real_time_factor: None,
                mean_latency_ms: None,
                median_latency_ms: None,
                p95_latency_ms: None,
                peak_gpu_memory_mb: Some(peak_gpu_memory_mb),
            });
    };
    let mut latencies = Vec::new();
    let mut audio_ms = 0_u64;
    let mut latency_ms = 0_u64;
    let mut timed_items = 0_usize;
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split) {
            continue;
        }
        let Some(result) = results.get(&item.id) else {
            continue;
        };
        if let (Some(latency), Some(audio)) = (result.latency_ms, result.audio_ms) {
            latencies.push(latency as f64);
            latency_ms = latency_ms.saturating_add(latency);
            audio_ms = audio_ms.saturating_add(audio);
            timed_items += 1;
        }
    }
    if latencies.is_empty() && run.peak_gpu_memory_mb.is_none() {
        return None;
    }
    latencies.sort_by(f64::total_cmp);
    let mean =
        (!latencies.is_empty()).then(|| latencies.iter().sum::<f64>() / latencies.len() as f64);
    let median = (!latencies.is_empty()).then(|| {
        let middle = latencies.len() / 2;
        if latencies.len() % 2 == 0 {
            (latencies[middle - 1] + latencies[middle]) / 2.0
        } else {
            latencies[middle]
        }
    });
    let p95 = (!latencies.is_empty()).then(|| {
        let index = ((latencies.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
        latencies[index.min(latencies.len() - 1)]
    });
    let real_time_factor =
        (timed_items > 0 && audio_ms > 0).then_some(latency_ms as f64 / audio_ms as f64);
    Some(Performance {
        timed_items,
        audio_ms,
        latency_ms,
        real_time_factor,
        mean_latency_ms: mean,
        median_latency_ms: median,
        p95_latency_ms: p95,
        peak_gpu_memory_mb: run.peak_gpu_memory_mb,
    })
}

fn language_detection(
    corpus: &Corpus,
    run: &RunRecord,
    system: &str,
    split: Option<Split>,
    languages: Option<&[String]>,
) -> Option<LanguageDetection> {
    let results = run.systems.get(system);
    let mut detection = LanguageDetection {
        items: 0,
        detected: 0,
        correct: 0,
        accuracy: None,
        by_language: BTreeMap::new(),
    };
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split)
            || item.reference.kind != ReferenceKind::HumanVerified
        {
            continue;
        }
        let languages_in_item: BTreeSet<&str> = item
            .reference
            .segments
            .iter()
            .map(|segment| segment.language.as_str())
            .collect();
        if languages_in_item.len() != 1 {
            continue;
        }
        let reference_language = *languages_in_item.iter().next().expect("one language");
        if !supports_language(languages, reference_language) {
            continue;
        }
        let Some(result) = results.and_then(|results| results.get(&item.id)) else {
            continue;
        };
        if !result.is_usable() {
            continue;
        }
        detection.items += 1;
        let counts = detection
            .by_language
            .entry(reference_language.to_owned())
            .or_default();
        counts.items += 1;
        if let Some(detected_language) = result.detected_language() {
            detection.detected += 1;
            counts.detected += 1;
            if same_language(detected_language, reference_language) {
                detection.correct += 1;
                counts.correct += 1;
            }
        }
    }
    if detection.items == 0 || run.language_mode != LanguageMode::Auto {
        return None;
    }
    detection.accuracy = Some(detection.correct as f64 / detection.items as f64);
    Some(detection)
}

fn render_performance(output: &mut String, performance: &Performance) {
    if performance.timed_items > 0 {
        output.push_str(&format!(
            "  performance: RTF {:.3}, latency mean {:.1} ms (median {:.1} ms, p95 {:.1} ms) over {} item(s)\n",
            performance.real_time_factor.unwrap_or(0.0),
            performance.mean_latency_ms.unwrap_or(0.0),
            performance.median_latency_ms.unwrap_or(0.0),
            performance.p95_latency_ms.unwrap_or(0.0),
            performance.timed_items
        ));
    }
    if let Some(memory) = performance.peak_gpu_memory_mb {
        output.push_str(&format!("  peak GPU memory: {memory} MiB\n"));
    }
}

impl Report {
    /// Renders a human-readable report without individual transcripts.
    #[must_use]
    pub fn render_text(&self) -> String {
        let split = match self.split {
            Some(Split::Dev) => "dev",
            Some(Split::Test) => "test",
            None => "all",
        };
        let mut output = format!(
            "Corpus {} split {} (normalization v{}, tolerance {:.2} pp)\n",
            self.corpus_version,
            split,
            self.normalization_version,
            self.tolerance * 100.0
        );
        if self.excluded_model_references > 0 {
            output.push_str(&format!(
                "Excluded {} model-generated reference item(s)\n",
                self.excluded_model_references
            ));
        }
        for excluded in &self.excluded_by_allowed_uses {
            output.push_str(&format!("Filtered data: {}\n", excluded.message()));
        }
        if let Some(gaps) = &self.coverage_gaps {
            if gaps.is_empty() {
                output.push_str("Coverage: all expected groups present\n");
            } else {
                let missing = gaps
                    .iter()
                    .map(|gap| format!("{}/{}", gap.domain, gap.language))
                    .collect::<Vec<_>>()
                    .join(", ");
                output.push_str(&format!("Uncovered groups: {missing}\n"));
            }
        }
        for system in &self.systems {
            output.push_str(&format!("\n{}\n", system.name));
            if system.missing_items > 0 {
                output.push_str(&format!(
                    "  {} item(s) missing or failed\n",
                    system.missing_items
                ));
            }
            if system.unscoreable_items > 0 {
                output.push_str(&format!(
                    "  {} item(s) unscoreable (empty reference)\n",
                    system.unscoreable_items
                ));
            }
            if system.groups.is_empty() && system.unsupported_groups.is_empty() {
                output.push_str("  no scored groups\n");
            }
            for group in &system.groups {
                let unit = match group.unit {
                    ScoringUnit::Word => "words",
                    ScoringUnit::Character => "characters",
                };
                output.push_str(&format!(
                    "  {}/{}: {:.2}% ({} / {} {}, {} session(s))",
                    group.domain,
                    group.language,
                    group.wer * 100.0,
                    group.counts.errors,
                    group.counts.ref_words,
                    unit,
                    group.sessions
                ));
                if let Some(interval) = group.interval {
                    output.push_str(&format!(
                        " [{:.2}%, {:.2}%]",
                        interval.lower * 100.0,
                        interval.upper * 100.0
                    ));
                }
                output.push('\n');
                render_comparison(&mut output, "vs baseline", group.baseline.as_ref());
                for comparison in &group.individual_models {
                    render_comparison(&mut output, "vs individual model", Some(comparison));
                }
                render_comparison(
                    &mut output,
                    "vs best individual model",
                    group.best_model.as_ref(),
                );
            }
            for group in &system.unsupported_groups {
                output.push_str(&format!(
                    "  {}/{}: unsupported ({} item(s))\n",
                    group.domain, group.language, group.items
                ));
            }
            if let Some(detection) = &system.language_detection {
                output.push_str(&format!(
                    "  language detection: {}/{} correct ({:.2}%)\n",
                    detection.correct,
                    detection.items,
                    detection.accuracy.unwrap_or(0.0) * 100.0
                ));
            }
            if let Some(performance) = &system.performance {
                render_performance(&mut output, performance);
            }
        }
        output
    }
}

fn render_comparison(output: &mut String, label: &str, comparison: Option<&Comparison>) {
    let Some(comparison) = comparison else {
        return;
    };
    output.push_str(&format!(
        "    {label} ({}): {:+.2} pp",
        comparison.other_system,
        comparison.difference * 100.0
    ));
    if let Some(interval) = comparison.interval {
        output.push_str(&format!(
            " [{:+.2}, {:+.2}]",
            interval.lower * 100.0,
            interval.upper * 100.0
        ));
    }
    output.push_str(&format!(
        " {:?} ({} items, {} sessions)\n",
        comparison.change, comparison.items_compared, comparison.sessions_compared
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CapturedTranscript, SystemResult};
    use crate::manifest::{
        Access, AudioSource, Coverage, Item, License, Origin, Reference, Segment, Source, Split,
        Tags,
    };
    use crate::runner::{ModelKind, ModelSpec};

    fn item(id: &str, session: &str, domain: &str, language: &str, text: &str) -> Item {
        Item {
            id: id.into(),
            domain: domain.into(),
            session: session.into(),
            split: Split::Test,
            access: Access::Public,
            origin: Origin::Natural,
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
                segments: vec![Segment {
                    language: language.into(),
                    text: text.into(),
                    speaker: None,
                    start_ms: None,
                    end_ms: None,
                    words: None,
                }],
                file: None,
            },
            source_id: None,
            allowed_uses: None,
            speaker_count: None,
            tags: Tags::default(),
        }
    }

    fn corpus() -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items: vec![
                item("a", "s1", "meetings", "en", "hello world"),
                item("b", "s2", "meetings", "en", "hello world"),
                item("c", "s3", "meetings", "en", "hello world"),
                item("d", "s4", "meetings", "en", "hello world"),
            ],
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

    fn run(corpus: &Corpus, model: &str, consensus: &str) -> RunRecord {
        RunRecord {
            corpus_version: corpus.version.clone(),
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: crate::runner::ModelStage::Asr,
            mode: crate::runner::EvaluationMode::Consensus,
            language_mode: crate::runner::LanguageMode::Given,
            peak_gpu_memory_mb: None,
            models: vec![ModelSpec {
                name: "one".into(),
                kind: ModelKind::Secondary,
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: None,
            }],
            allowed_uses: corpus.recorded_uses(),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([
                (
                    "one".into(),
                    corpus
                        .items
                        .iter()
                        .map(|item| (item.id.clone(), result(model)))
                        .collect(),
                ),
                (
                    "consensus".into(),
                    corpus
                        .items
                        .iter()
                        .map(|item| (item.id.clone(), result(consensus)))
                        .collect(),
                ),
            ]),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),
        }
    }

    #[test]
    fn groups_by_domain_and_language_and_excludes_model_references() {
        let mut corpus = corpus();
        corpus.items[3].reference.kind = ReferenceKind::ModelGenerated;
        let run = run(&corpus, "hello world", "hello world");
        let report = report(&corpus, &run, None, 0.0).unwrap();
        assert_eq!(report.excluded_model_references, 1);
        assert_eq!(report.systems.len(), 2);
        let group = &report.systems[0].groups[0];
        assert_eq!(group.domain, "meetings");
        assert_eq!(group.language, "en");
        assert_eq!(group.sessions, 3);
        assert_eq!(group.wer, 0.0);
    }

    #[test]
    fn reports_baseline_regression_and_best_model_comparison() {
        let corpus = corpus();
        let baseline = run(&corpus, "hello world", "hello world");
        let mut current = run(&corpus, "hello", "hello");
        current.models = vec![
            ModelSpec {
                name: "one".into(),
                kind: ModelKind::Secondary,
                version: "2".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: None,
            },
            ModelSpec {
                name: "two".into(),
                kind: ModelKind::Secondary,
                version: "2".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: None,
            },
        ];
        for system in ["one", "two", "consensus"] {
            current.systems.insert(
                system.into(),
                corpus
                    .items
                    .iter()
                    .map(|item| (item.id.clone(), result("hello")))
                    .collect(),
            );
        }
        let report = report(&corpus, &current, Some(&baseline), 0.0).unwrap();
        let consensus = &report.systems[2].groups[0];
        assert_eq!(consensus.wer, 0.5);
        let baseline_comparison = consensus.baseline.as_ref().unwrap();
        assert_eq!(baseline_comparison.change, Change::Regressed);
        assert_eq!(consensus.individual_models.len(), 2);
        assert_eq!(
            consensus
                .individual_models
                .iter()
                .map(|comparison| comparison.other_system.as_str())
                .collect::<Vec<_>>(),
            vec!["one", "two"]
        );
        assert!(consensus.best_model.is_some());
        assert!(report.systems[0].groups[0].individual_models.is_empty());
    }

    #[test]
    fn split_reports_use_only_items_from_that_split() {
        let mut corpus = corpus();
        corpus.items[0].split = Split::Dev;
        let run = run(&corpus, "hello world", "hello world");

        let test = report_split(&corpus, &run, None, 0.0, Some(Split::Test)).unwrap();
        assert_eq!(test.split, Some(Split::Test));
        assert_eq!(test.systems[0].groups[0].sessions, 3);

        let dev = report_split(&corpus, &run, None, 0.0, Some(Split::Dev)).unwrap();
        assert_eq!(dev.systems[0].groups[0].sessions, 1);

        let all = report(&corpus, &run, None, 0.0).unwrap();
        assert_eq!(all.split, None);
        assert_eq!(all.systems[0].groups[0].sessions, 4);
    }

    #[test]
    fn declared_coverage_lists_missing_groups() {
        let mut corpus = corpus();
        corpus.coverage = Some(Coverage {
            domains: vec!["meetings".into(), "classrooms".into()],
            languages: vec!["en".into(), "fr".into()],
        });
        let run = run(&corpus, "hello world", "hello world");
        let report = report(&corpus, &run, None, 0.0).unwrap();
        let gaps = report.coverage_gaps.unwrap();
        assert_eq!(
            gaps,
            vec![
                CoverageGap {
                    domain: "meetings".into(),
                    language: "fr".into()
                },
                CoverageGap {
                    domain: "classrooms".into(),
                    language: "en".into()
                },
                CoverageGap {
                    domain: "classrooms".into(),
                    language: "fr".into()
                },
            ]
        );
    }

    #[test]
    fn different_corpus_versions_cannot_be_compared() {
        let corpus = corpus();
        let mut run = run(&corpus, "hello world", "hello world");
        run.corpus_version = "v2".into();
        assert!(matches!(
            report(&corpus, &run, None, 0.0),
            Err(ReportError::RunCorpusMismatch { .. })
        ));
    }

    #[test]
    fn rendering_omits_absent_sections_and_shows_verdicts() {
        let corpus = corpus();
        let run = run(&corpus, "hello", "hello");
        let text = report(&corpus, &run, None, 0.0).unwrap().render_text();
        assert!(text.contains("meetings/en: 50.00%"));
        assert!(text.contains("vs individual model"));
        assert!(text.contains("vs best individual model"));
    }

    #[test]
    fn unsupported_language_is_reported_not_scored() {
        let mut corpus = corpus();
        corpus
            .items
            .push(item("zh", "s5", "meetings", "zh", "你好世界"));
        let mut run = run(&corpus, "hello world", "hello world");
        run.models[0].languages = Some(vec!["en".into()]);
        for system in ["one", "consensus"] {
            if let Some(result) = run.systems.get_mut(system) {
                result.insert(
                    "zh".into(),
                    SystemResult {
                        transcript: None,
                        error: Some("unsupported language zh".into()),
                        chunks: Vec::new(),
                        latency_ms: None,
                        audio_ms: None,
                    },
                );
            }
        }
        let report = report(&corpus, &run, None, 0.0).unwrap();
        for system in &report.systems {
            assert_eq!(system.missing_items, 0);
            assert!(system.groups.iter().all(|group| group.language == "en"));
            assert_eq!(
                system.unsupported_groups,
                vec![UnsupportedGroup {
                    domain: "meetings".into(),
                    language: "zh".into(),
                    items: 1,
                }]
            );
        }
        let text = report.render_text();
        assert!(text.contains("meetings/zh: unsupported (1 item(s))"));
    }

    #[test]
    fn character_languages_report_characters() {
        let mut corpus = corpus();
        corpus.items = vec![item("zh", "s1", "misc", "zh", "你好世界")];
        let mut run = run(&corpus, "你好", "你好");
        run.models[0].languages = Some(vec!["zh".into()]);
        let report = report(&corpus, &run, None, 0.0).unwrap();
        let group = &report.systems[0].groups[0];
        assert_eq!(group.unit, ScoringUnit::Character);
        assert_eq!(group.counts.ref_words, 4);
        assert_eq!(group.counts.errors, 2);
        assert!(report.render_text().contains("2 / 4 characters"));
    }

    #[test]
    fn rendering_flags_unscoreable_items() {
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "!!!".into();
        let run = run(&corpus, "hello world", "hello world");
        let report = report(&corpus, &run, None, 0.0).unwrap();
        assert_eq!(report.systems[0].unscoreable_items, 1);
        let text = report.render_text();
        assert!(text.contains("1 item(s) unscoreable"));
    }

    #[test]
    fn reports_performance_latency_memory_and_language_detection() {
        let mut corpus = corpus();
        corpus.items.truncate(2);
        corpus.items[1].reference.segments[0].language = "fr".into();
        corpus.items[1].reference.segments[0].text = "bonjour le monde".into();
        let mut run = run(&corpus, "hello world", "hello world");
        run.language_mode = LanguageMode::Auto;
        run.peak_gpu_memory_mb = Some(1234);
        for system in ["one", "consensus"] {
            for (index, item) in corpus.items.iter().enumerate() {
                let result = run
                    .systems
                    .get_mut(system)
                    .unwrap()
                    .get_mut(&item.id)
                    .unwrap();
                result.chunks = vec![CapturedTranscript {
                    index: 0,
                    language: Some("en".into()),
                    text: result.transcript.clone().unwrap_or_default(),
                    words: Vec::new(),
                }];
                result.latency_ms = Some(500 * (index as u64 + 1));
                result.audio_ms = Some(2_000);
            }
        }
        let report = report(&corpus, &run, None, 0.0).unwrap();
        let system = &report.systems[0];
        let detection = system.language_detection.as_ref().unwrap();
        assert_eq!(detection.items, 2);
        assert_eq!(detection.detected, 2);
        assert_eq!(detection.correct, 1);
        assert_eq!(detection.accuracy, Some(0.5));
        assert_eq!(detection.by_language["en"].correct, 1);
        assert_eq!(detection.by_language["fr"].correct, 0);
        let performance = system.performance.as_ref().unwrap();
        assert_eq!(performance.timed_items, 2);
        assert_eq!(performance.audio_ms, 4_000);
        assert_eq!(performance.latency_ms, 1_500);
        assert_eq!(performance.real_time_factor, Some(0.375));
        assert_eq!(performance.median_latency_ms, Some(750.0));
        assert_eq!(performance.peak_gpu_memory_mb, Some(1234));
        let text = report.render_text();
        assert!(text.contains("language detection: 1/2 correct (50.00%)"));
        assert!(text.contains("RTF 0.375"));
        assert!(text.contains("peak GPU memory: 1234 MiB"));

        run.language_mode = LanguageMode::Given;
        let given = crate::report::report(&corpus, &run, None, 0.0).unwrap();
        assert!(given.systems[0].language_detection.is_none());
    }

    #[test]
    fn report_filters_evaluation_uses_says_so_and_compares_same_items() {
        let mut corpus = corpus();
        corpus.schema = 2;
        corpus.sources = BTreeMap::from([
            (
                "open".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            ),
            (
                "restricted".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Tuning],
                },
            ),
        ]);
        for item in &mut corpus.items {
            item.source_id = Some("open".into());
        }
        corpus.items[3].source_id = Some("restricted".into());
        let current = run(&corpus, "hello world", "hello world");
        let baseline = run(&corpus, "hello", "hello");
        let generated = report(&corpus, &current, Some(&baseline), 0.0).unwrap();
        assert_eq!(
            generated.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Evaluation,
                items: 1,
                sources: BTreeMap::from([("restricted".into(), 1)]),
            }]
        );
        let consensus = generated
            .systems
            .iter()
            .find(|system| system.name == "consensus")
            .unwrap();
        assert_eq!(consensus.missing_items, 0);
        let group = &consensus.groups[0];
        assert_eq!(group.sessions, 3);
        let baseline_comparison = group.baseline.as_ref().unwrap();
        assert_eq!(baseline_comparison.items_compared, 3);
        assert_eq!(baseline_comparison.sessions_compared, 3);
        let text = generated.render_text();
        assert!(text.contains("Filtered data:"));
        assert!(text.contains("evaluation"));
        assert!(text.contains("restricted=1"));

        let error = report_split_strict(
            &corpus,
            &current,
            Some(&baseline),
            0.0,
            Some(Split::Test),
            true,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            ReportError::AllowedUse(AllowedUseError::Excluded(_))
        ));
        assert!(error.to_string().contains("restricted"));

        let mut only_restricted = corpus.clone();
        only_restricted.items.retain(|item| item.id == "d");
        let error = report(&only_restricted, &current, None, 0.0).unwrap_err();
        assert!(matches!(
            error,
            ReportError::AllowedUse(AllowedUseError::Empty { .. })
        ));
        assert!(error.to_string().contains("evaluation"));
        assert!(error.to_string().contains("restricted"));
    }

    #[test]
    fn report_honors_saved_tuning_filter_and_compares_same_items() {
        let mut corpus = corpus();
        corpus.items.truncate(2);
        corpus.schema = 2;
        corpus.sources = BTreeMap::from([
            (
                "open".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            ),
            (
                "eval_only".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation],
                },
            ),
        ]);
        corpus.items[0].source_id = Some("open".into());
        corpus.items[1].source_id = Some("eval_only".into());
        let baseline = run(&corpus, "hello", "hello");
        let mut rescored = run(&corpus, "hello world", "hello world");
        for items in rescored.systems.values_mut() {
            items.retain(|item_id, _| item_id == "a");
        }
        rescored.allowed_uses.retain(|item_id, _| item_id == "a");
        rescored.excluded_by_allowed_uses.push(ExcludedItems {
            purpose: AllowedUse::Tuning,
            items: 1,
            sources: BTreeMap::from([("eval_only".into(), 1)]),
        });
        let report = report(&corpus, &rescored, Some(&baseline), 0.0).unwrap();
        assert_eq!(
            report.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Tuning,
                items: 1,
                sources: BTreeMap::from([("eval_only".into(), 1)]),
            }]
        );
        let consensus = report
            .systems
            .iter()
            .find(|system| system.name == "consensus")
            .unwrap();
        assert_eq!(consensus.missing_items, 0);
        let group = &consensus.groups[0];
        assert_eq!(group.sessions, 1);
        assert_eq!(group.baseline.as_ref().unwrap().items_compared, 1);
        let text = report.render_text();
        assert!(text.contains("Filtered data:"));
        assert!(text.contains("tuning"));
        assert!(text.contains("eval_only=1"));
    }

    #[test]
    fn side_by_side_uses_same_filtered_items_for_every_run() {
        let mut corpus = corpus();
        corpus.items.truncate(2);
        corpus.schema = 2;
        corpus.sources = BTreeMap::from([
            (
                "open".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
                },
            ),
            (
                "eval_only".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation],
                },
            ),
        ]);
        corpus.items[0].source_id = Some("open".into());
        corpus.items[1].source_id = Some("eval_only".into());
        let full = run(&corpus, "hello world", "hello world");
        let mut filtered = run(&corpus, "hello", "hello");
        for items in filtered.systems.values_mut() {
            items.retain(|item_id, _| item_id == "a");
        }
        filtered.allowed_uses.retain(|item_id, _| item_id == "a");
        filtered.excluded_by_allowed_uses.push(ExcludedItems {
            purpose: AllowedUse::Tuning,
            items: 1,
            sources: BTreeMap::from([("eval_only".into(), 1)]),
        });
        let comparison = compare_runs(
            &corpus,
            &[("filtered".into(), &filtered), ("full".into(), &full)],
            None,
            0.0,
            Some(Split::Test),
        )
        .unwrap();
        assert_eq!(
            comparison.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Tuning,
                items: 1,
                sources: BTreeMap::from([("eval_only".into(), 1)]),
            }]
        );
        assert_eq!(comparison.groups.len(), 1);
        for value in &comparison.groups[0].runs {
            assert_eq!(value.sessions, 1);
            assert_eq!(value.counts.unwrap().ref_words, 2);
        }
        let text = comparison.render_text();
        assert!(text.contains("Filtered data:"));
        assert!(text.contains("eval_only=1"));
    }

    #[test]
    fn compares_saved_runs_side_by_side() {
        let corpus = corpus();
        let legacy = run(&corpus, "hello world", "hello world");
        let mut single = run(&corpus, "hello", "hello");
        single.systems.remove("consensus");
        let comparison = compare_runs(
            &corpus,
            &[("legacy".into(), &legacy), ("single".into(), &single)],
            None,
            0.0,
            Some(Split::Test),
        )
        .unwrap();
        assert_eq!(comparison.runs[0].system, "consensus");
        assert_eq!(comparison.runs[1].system, "one");
        let group = &comparison.groups[0];
        assert_eq!(group.domain, "meetings");
        assert_eq!(group.language, "en");
        assert_eq!(group.runs[0].wer, Some(0.0));
        assert_eq!(group.runs[1].wer, Some(0.5));
        let text = comparison.render_text();
        assert!(text.contains("legacy (consensus)"));
        assert!(text.contains("single (one)"));
        assert!(text.contains("meetings/en"));

        let error = compare_runs(
            &corpus,
            &[("legacy".into(), &legacy), ("single".into(), &single)],
            Some("missing"),
            0.0,
            None,
        )
        .unwrap_err();
        assert!(matches!(error, ReportError::SystemNotFound { .. }));
    }

    #[test]
    fn side_by_side_missing_group_uses_each_runs_selected_system() {
        let mut corpus = corpus();
        corpus.items.truncate(2);
        corpus.items[1].reference.segments[0].language = "fr".into();
        corpus.items[1].reference.segments[0].text = "bonjour".into();
        let legacy = run(&corpus, "hello world", "hello world");
        let mut single = run(&corpus, "hello", "hello");
        single.systems.remove("consensus");
        single.systems.get_mut("one").unwrap().remove("b");
        let comparison = compare_runs(
            &corpus,
            &[("legacy".into(), &legacy), ("single".into(), &single)],
            None,
            0.0,
            Some(Split::Test),
        )
        .unwrap();
        let french = comparison
            .groups
            .iter()
            .find(|group| group.language == "fr")
            .unwrap();
        assert_eq!(french.runs[0].system, "consensus");
        assert_eq!(french.runs[1].system, "one");
        assert_eq!(french.runs[1].wer, None);
    }
}
