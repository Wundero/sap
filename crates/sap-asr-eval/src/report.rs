//! Per-language and per-domain scoring reports.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::manifest::{Corpus, ReferenceKind, Split};
use crate::normalize::{NORMALIZATION_VERSION, ScoringUnit, same_language, scoring_unit};
use crate::runner::RunRecord;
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
        });
    }

    Ok(Report {
        corpus_version: corpus.version.clone(),
        split,
        normalization_version: NORMALIZATION_VERSION.into(),
        tolerance,
        excluded_model_references,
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
    use crate::capture::SystemResult;
    use crate::manifest::{
        Access, AudioSource, Coverage, Item, License, Origin, Reference, Segment, Split, Tags,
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
        }
    }

    fn run(corpus: &Corpus, model: &str, consensus: &str) -> RunRecord {
        RunRecord {
            corpus_version: corpus.version.clone(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            models: vec![ModelSpec {
                name: "one".into(),
                kind: ModelKind::Secondary,
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
            }],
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
            },
            ModelSpec {
                name: "two".into(),
                kind: ModelKind::Secondary,
                version: "2".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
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
}
