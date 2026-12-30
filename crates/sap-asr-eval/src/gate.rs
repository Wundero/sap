//! Evaluation gates comparing a candidate and current model on one golden set.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::clinical::{clinical_entity_recall, item_entities};
use crate::keyterms::{KeytermCondition, keyterm_added_summary};
use crate::manifest::{AllowedUse, AllowedUseError, Corpus, ManifestError, Split};
use crate::metrics::diarization_error_rate;
use crate::normalize::normalize;
use crate::report::{ReportError, SystemReport, report_split_strict};
use crate::runner::RunRecord;

/// Threshold for one evaluation metric slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct MetricThreshold {
    /// Minimum acceptable candidate value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// Maximum acceptable candidate value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Maximum allowed regression from the current model (candidate worse
    /// than current). For recall this is the maximum recall drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regression: Option<f64>,
}

/// Per-slot thresholds for the evaluation gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct GateThresholds {
    /// Word error rate slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer: Option<MetricThreshold>,
    /// Clinical entity recall slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clinical_entity_recall: Option<MetricThreshold>,
    /// Diarization error rate slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diarization_error_rate: Option<MetricThreshold>,
    /// Latency p95 slot in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<MetricThreshold>,
    /// Count of terms added wrongly under the long key-term list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyterm_added_terms: Option<MetricThreshold>,
    /// Share of clips with terms added wrongly under the long key-term list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyterm_added_clip_share: Option<MetricThreshold>,
}

impl GateThresholds {
    /// Loads thresholds from a JSON file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, GateError> {
        let bytes = std::fs::read(path).map_err(GateError::Io)?;
        let thresholds: Self = serde_json::from_slice(&bytes).map_err(GateError::Json)?;
        thresholds.validate()?;
        Ok(thresholds)
    }

    /// Rejects missing, negative or non-finite bounds.
    pub fn validate(&self) -> Result<(), GateError> {
        for (name, slot) in [
            ("wer", &self.wer),
            ("clinical_entity_recall", &self.clinical_entity_recall),
            ("diarization_error_rate", &self.diarization_error_rate),
            ("latency_ms", &self.latency_ms),
            ("keyterm_added_terms", &self.keyterm_added_terms),
            ("keyterm_added_clip_share", &self.keyterm_added_clip_share),
        ] {
            let Some(slot) = slot else {
                continue;
            };
            for (field, value) in [
                ("min", slot.min),
                ("max", slot.max),
                ("max_regression", slot.max_regression),
            ] {
                if let Some(value) = value
                    && (!value.is_finite() || value < 0.0)
                {
                    return Err(GateError::Threshold(format!(
                        "threshold {name}.{field} must be a non-negative finite number"
                    )));
                }
            }
            if let (Some(min), Some(max)) = (slot.min, slot.max)
                && min > max
            {
                return Err(GateError::Threshold(format!(
                    "threshold {name} has min {min} greater than max {max}"
                )));
            }
        }
        Ok(())
    }
}

/// Loaded golden set and its immutable content commit.
#[derive(Debug, Clone)]
pub struct GoldenSet {
    /// Validated golden corpus.
    pub corpus: Corpus,
    /// SHA-256 of the exact manifest bytes.
    pub commit: String,
}

impl GoldenSet {
    /// Loads a golden manifest and enforces the golden-set license policy.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, GateError> {
        Self::load_with_data_dir(path, None)
    }

    /// Loads a golden manifest and resolves externalized reference files from `data_dir`.
    pub fn load_with_data_dir(
        path: impl AsRef<Path>,
        data_dir: Option<&Path>,
    ) -> Result<Self, GateError> {
        let (mut corpus, commit) = Corpus::load_with_commit(path).map_err(GateError::Manifest)?;
        if let Some(data_dir) = data_dir {
            corpus = corpus
                .resolve_references(data_dir)
                .map_err(GateError::Manifest)?;
        }
        corpus.validate_golden()?;
        Ok(Self { corpus, commit })
    }
}

/// Outcome of one gate metric slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateMetricResult {
    /// Metric slot name.
    pub slot: String,
    /// Candidate value, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<f64>,
    /// Current model value, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<f64>,
    /// Whether the slot passed.
    pub passed: bool,
    /// Plain-language explanation.
    pub detail: String,
}

/// Complete evaluation gate result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateReport {
    /// Whether the candidate may be promoted.
    pub passed: bool,
    /// Golden corpus version.
    pub golden_version: String,
    /// Golden manifest content commit.
    pub golden_commit: String,
    /// Split evaluated.
    pub split: String,
    /// Candidate system evaluated.
    pub candidate_system: String,
    /// Current system evaluated.
    pub current_system: String,
    /// Per-slot metric results.
    pub metrics: Vec<GateMetricResult>,
    /// Missing or failed candidate/current items.
    pub missing_items: usize,
    /// Human-readable failure reasons; empty when the gate passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
}

/// Gate evaluation failures.
#[derive(Debug, thiserror::Error)]
pub enum GateError {
    /// Thresholds or manifest could not be read.
    #[error("cannot read file: {0}")]
    Io(#[from] std::io::Error),
    /// Threshold JSON was invalid.
    #[error("invalid gate thresholds: {0}")]
    Json(serde_json::Error),
    /// Threshold values were invalid.
    #[error("invalid gate threshold: {0}")]
    Threshold(String),
    /// Manifest validation failed.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// Allowed-use filtering failed.
    #[error(transparent)]
    AllowedUse(#[from] AllowedUseError),
    /// Report generation failed.
    #[error(transparent)]
    Report(#[from] ReportError),
    /// A saved run did not evaluate the same golden-set commit.
    #[error(
        "{label} run was recorded against corpus {version:?} commit {actual}, but the golden set is {expected_version:?} commit {expected}"
    )]
    CommitMismatch {
        /// Candidate or current label.
        label: String,
        /// Corpus version recorded in the run.
        version: String,
        /// Commit recorded in the run.
        actual: String,
        /// Golden corpus version.
        expected_version: String,
        /// Golden manifest commit.
        expected: String,
    },
    /// A saved run has no recorded corpus commit.
    #[error(
        "{label} run has no recorded golden-set commit; rerun it with `sap-asr-eval run --corpus <golden manifest>`"
    )]
    MissingCommit {
        /// Candidate or current label.
        label: String,
    },
    /// A requested system was missing.
    #[error("run {label:?} has no system {system:?}")]
    SystemNotFound {
        /// Run label.
        label: String,
        /// Requested system.
        system: String,
    },
    /// A run has multiple systems and no system was selected.
    #[error(
        "run {label:?} has multiple systems {systems:?}; pass --candidate-system or --current-system"
    )]
    AmbiguousSystem {
        /// Run label.
        label: String,
        /// Available systems.
        systems: Vec<String>,
    },
    /// Diarization system could not be selected uniquely.
    #[error(
        "run {label:?} has multiple diarization systems {systems:?}; pass a diarization system"
    )]
    AmbiguousDiarization {
        /// Run label.
        label: String,
        /// Available diarization systems.
        systems: Vec<String>,
    },
}

/// Evaluates a candidate and current run against one golden-set commit.
pub fn evaluate_gate(
    golden: &GoldenSet,
    candidate: &RunRecord,
    current: &RunRecord,
    thresholds: &GateThresholds,
    split: Option<Split>,
    candidate_system: Option<&str>,
    current_system: Option<&str>,
) -> Result<GateReport, GateError> {
    golden.corpus.validate_golden()?;
    thresholds.validate()?;
    check_commit("candidate", candidate, golden)?;
    check_commit("current", current, golden)?;

    let (corpus, _) = golden.corpus.filter_allowed(AllowedUse::Evaluation, true)?;
    let candidate_name = select_system(candidate, candidate_system, "candidate")?;
    let current_name = select_system(current, current_system, "current")?;
    let candidate_report = report_split_strict(&golden.corpus, candidate, None, 0.0, split, true)?;
    let current_report = report_split_strict(&golden.corpus, current, None, 0.0, split, true)?;
    let candidate_system_report = candidate_report
        .systems
        .iter()
        .find(|system| system.name == candidate_name);
    let current_system_report = current_report
        .systems
        .iter()
        .find(|system| system.name == current_name);
    let candidate_diarization_name =
        select_diarization_system(candidate, &candidate_name, "candidate")?;
    let current_diarization_name = select_diarization_system(current, &current_name, "current")?;
    let candidate_diarization = candidate_diarization_name
        .as_deref()
        .and_then(|name| candidate_report.diarization.iter().find(|s| s.name == name));
    let current_diarization = current_diarization_name
        .as_deref()
        .and_then(|name| current_report.diarization.iter().find(|s| s.name == name));
    let candidate_wer = candidate_system_report.and_then(overall_wer);
    let current_wer = current_system_report.and_then(overall_wer);
    let candidate_recall = overall_clinical_recall(&corpus, candidate, &candidate_name, split);
    let current_recall = overall_clinical_recall(&corpus, current, &current_name, split);
    let (candidate_der, candidate_diarization_missing) = overall_diarization_error_rate(
        &corpus,
        candidate,
        candidate_diarization_name.as_deref(),
        split,
    )?;
    let (current_der, current_diarization_missing) = overall_diarization_error_rate(
        &corpus,
        current,
        current_diarization_name.as_deref(),
        split,
    )?;
    let mut missing_items = candidate_system_report.map_or(0, |system| system.missing_items)
        + current_system_report.map_or(0, |system| system.missing_items)
        + candidate_diarization
            .map_or(0, |system| system.missing_items)
            .max(candidate_diarization_missing)
        + current_diarization
            .map_or(0, |system| system.missing_items)
            .max(current_diarization_missing);
    let candidate_latency = candidate_system_report.and_then(p95_latency).or_else(|| {
        candidate_diarization
            .filter(|_| candidate_system_report.is_none())
            .and_then(|system| {
                let performance = system.performance.as_ref()?;
                performance.p95_latency_ms.or(performance.mean_latency_ms)
            })
    });
    let current_latency = current_system_report.and_then(p95_latency).or_else(|| {
        current_diarization
            .filter(|_| current_system_report.is_none())
            .and_then(|system| {
                let performance = system.performance.as_ref()?;
                performance.p95_latency_ms.or(performance.mean_latency_ms)
            })
    });
    let candidate_added = keyterm_added_summary(
        &corpus,
        candidate,
        &candidate_name,
        split,
        KeytermCondition::Long,
    );
    let current_added = keyterm_added_summary(
        &corpus,
        current,
        &current_name,
        split,
        KeytermCondition::Long,
    );
    missing_items += candidate_added
        .as_ref()
        .map_or(0, |summary| summary.missing_items)
        + current_added
            .as_ref()
            .map_or(0, |summary| summary.missing_items);

    let mut metrics = Vec::new();
    let mut failures = Vec::new();
    if missing_items > 0 {
        failures.push(format!(
            "candidate/current runs have {missing_items} missing or failed golden item(s)"
        ));
    }
    for check in [
        check_slot(
            "wer",
            candidate_wer.map(|(wer, _, _)| wer),
            current_wer.map(|(wer, _, _)| wer),
            thresholds.wer.as_ref(),
            false,
        ),
        check_slot(
            "clinical_entity_recall",
            candidate_recall.map(|(recalled, entities)| recalled as f64 / entities as f64),
            current_recall.map(|(recalled, entities)| recalled as f64 / entities as f64),
            thresholds.clinical_entity_recall.as_ref(),
            true,
        ),
        check_slot(
            "diarization_error_rate",
            candidate_der,
            current_der,
            thresholds.diarization_error_rate.as_ref(),
            false,
        ),
        check_slot(
            "latency_ms",
            candidate_latency,
            current_latency,
            thresholds.latency_ms.as_ref(),
            false,
        ),
        check_slot(
            "keyterm_added_terms",
            candidate_added
                .as_ref()
                .filter(|summary| summary.missing_items == 0)
                .map(|summary| summary.added_terms as f64),
            current_added
                .as_ref()
                .filter(|summary| summary.missing_items == 0)
                .map(|summary| summary.added_terms as f64),
            thresholds.keyterm_added_terms.as_ref(),
            false,
        ),
        check_slot(
            "keyterm_added_clip_share",
            candidate_added
                .as_ref()
                .filter(|summary| summary.missing_items == 0)
                .and_then(|summary| summary.added_clip_share),
            current_added
                .as_ref()
                .filter(|summary| summary.missing_items == 0)
                .and_then(|summary| summary.added_clip_share),
            thresholds.keyterm_added_clip_share.as_ref(),
            false,
        ),
    ] {
        if !check.passed {
            failures.push(format!("{}: {}", check.slot, check.detail));
        }
        metrics.push(check);
    }
    Ok(GateReport {
        passed: failures.is_empty(),
        golden_version: golden.corpus.version.clone(),
        golden_commit: golden.commit.clone(),
        split: split_name(split).to_owned(),
        candidate_system: candidate_name,
        current_system: current_name,
        metrics,
        missing_items,
        failures,
    })
}

fn split_name(split: Option<Split>) -> &'static str {
    match split {
        Some(Split::Dev) => "dev",
        Some(Split::Test) => "test",
        None => "all",
    }
}

fn check_commit(label: &str, run: &RunRecord, golden: &GoldenSet) -> Result<(), GateError> {
    let Some(actual) = &run.corpus_commit else {
        return Err(GateError::MissingCommit {
            label: label.to_owned(),
        });
    };
    if run.corpus_version != golden.corpus.version || actual != &golden.commit {
        return Err(GateError::CommitMismatch {
            label: label.to_owned(),
            version: run.corpus_version.clone(),
            actual: actual.clone(),
            expected_version: golden.corpus.version.clone(),
            expected: golden.commit.clone(),
        });
    }
    Ok(())
}

fn select_system(
    run: &RunRecord,
    requested: Option<&str>,
    label: &str,
) -> Result<String, GateError> {
    if let Some(name) = requested {
        if run.systems.contains_key(name) || run.diarization.contains_key(name) {
            return Ok(name.to_owned());
        }
        return Err(GateError::SystemNotFound {
            label: label.to_owned(),
            system: name.to_owned(),
        });
    }
    if run.systems.contains_key("consensus") {
        return Ok("consensus".into());
    }
    if run.systems.len() == 1
        && let Some(name) = run.systems.keys().next()
    {
        return Ok(name.clone());
    }
    if run.systems.is_empty()
        && run.diarization.len() == 1
        && let Some(name) = run.diarization.keys().next()
    {
        return Ok(name.clone());
    }
    Err(GateError::AmbiguousSystem {
        label: label.to_owned(),
        systems: run.systems.keys().cloned().collect(),
    })
}

fn overall_wer(system: &SystemReport) -> Option<(f64, u64, u64)> {
    let mut ref_words = 0_u64;
    let mut errors = 0_u64;
    for group in &system.groups {
        ref_words += group.counts.ref_words;
        errors += group.counts.errors;
    }
    (ref_words > 0).then_some((errors as f64 / ref_words as f64, errors, ref_words))
}

fn p95_latency(system: &SystemReport) -> Option<f64> {
    let performance = system.performance.as_ref()?;
    performance.p95_latency_ms.or(performance.mean_latency_ms)
}

fn overall_clinical_recall(
    corpus: &Corpus,
    run: &RunRecord,
    system: &str,
    split: Option<Split>,
) -> Option<(usize, usize)> {
    let results = run.systems.get(system)?;
    let mut recalled = 0_usize;
    let mut entities = 0_usize;
    let mut found = false;
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split) {
            continue;
        }
        let item_entities = item_entities(item);
        if item_entities.is_empty() {
            continue;
        }
        let expected: std::collections::BTreeSet<(String, Vec<String>)> = item_entities
            .into_iter()
            .map(|(language, entity)| {
                let tokens = normalize(&entity, &language);
                (language, tokens)
            })
            .filter(|(_, tokens)| !tokens.is_empty())
            .collect();
        if expected.is_empty() {
            continue;
        }
        found = true;
        let result = results.get(&item.id);
        if let Some(result) = result
            && let Some(summary) = clinical_entity_recall(item, result)
        {
            entities += summary.entities;
            recalled += summary.recalled;
        } else {
            entities += expected.len();
        }
    }
    found.then_some((recalled, entities))
}

fn select_diarization_system(
    run: &RunRecord,
    selected: &str,
    label: &str,
) -> Result<Option<String>, GateError> {
    if run.diarization.is_empty() {
        return Ok(None);
    }
    if run.diarization.contains_key(selected) {
        return Ok(Some(selected.to_owned()));
    }
    if run.diarization.len() == 1 {
        return Ok(run.diarization.keys().next().cloned());
    }
    Err(GateError::AmbiguousDiarization {
        label: label.to_owned(),
        systems: run.diarization.keys().cloned().collect(),
    })
}

fn overall_diarization_error_rate(
    corpus: &Corpus,
    run: &RunRecord,
    system_name: Option<&str>,
    split: Option<Split>,
) -> Result<(Option<f64>, usize), GateError> {
    let Some(system_name) = system_name else {
        return Ok((None, 0));
    };
    let Some(results) = run.diarization.get(system_name) else {
        return Ok((None, 0));
    };
    let mut errors = 0_u64;
    let mut reference_ms = 0_u64;
    let mut missing = 0_usize;
    let mut found = false;
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split)
            || item.reference.kind != crate::manifest::ReferenceKind::HumanVerified
        {
            continue;
        }
        let Some(result) = results.get(&item.id).filter(|result| result.is_usable()) else {
            missing += 1;
            continue;
        };
        let Some(metrics) = diarization_error_rate(&item.reference, &result.turns) else {
            continue;
        };
        found = true;
        reference_ms += metrics.reference_speech_ms;
        errors += metrics.miss_ms + metrics.false_alarm_ms + metrics.confusion_ms;
    }
    if !found || reference_ms == 0 {
        return Ok((None, missing));
    }
    Ok((Some(errors as f64 / reference_ms as f64), missing))
}

fn check_slot(
    slot_name: &str,
    candidate: Option<f64>,
    current: Option<f64>,
    threshold: Option<&MetricThreshold>,
    higher_is_better: bool,
) -> GateMetricResult {
    let Some(threshold) = threshold else {
        return GateMetricResult {
            slot: slot_name.to_owned(),
            candidate,
            current,
            passed: true,
            detail: "threshold not configured".into(),
        };
    };
    let Some(candidate) = candidate else {
        return GateMetricResult {
            slot: slot_name.to_owned(),
            candidate,
            current,
            passed: false,
            detail: "metric was not measured on the golden set".into(),
        };
    };
    let mut problems = Vec::new();
    if let Some(min) = threshold.min
        && candidate + 1e-12 < min
    {
        problems.push(format!(
            "candidate {candidate:.4} is below minimum {min:.4}"
        ));
    }
    if let Some(max) = threshold.max
        && candidate > max + 1e-12
    {
        problems.push(format!("candidate {candidate:.4} exceeds maximum {max:.4}"));
    }
    if let Some(max_regression) = threshold.max_regression {
        match current {
            Some(current) => {
                let regression = if higher_is_better {
                    current - candidate
                } else {
                    candidate - current
                };
                if regression > max_regression + 1e-12 {
                    problems.push(format!(
                        "candidate regressed from current {current:.4} by {regression:.4} (allowed {max_regression:.4})"
                    ));
                }
            }
            None => problems.push("current model metric was not measured".into()),
        }
    }
    let passed = problems.is_empty();
    let detail = if passed {
        "within thresholds".into()
    } else {
        problems.join("; ")
    };
    GateMetricResult {
        slot: slot_name.to_owned(),
        candidate: Some(candidate),
        current,
        passed,
        detail,
    }
}

impl GateReport {
    /// Renders a human-readable gate result.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut output = format!(
            "Evaluation gate {} for golden {} commit {}\n",
            if self.passed { "PASSED" } else { "FAILED" },
            self.golden_version,
            self.golden_commit
        );
        output.push_str(&format!(
            "  candidate system: {}, current system: {}, split: {}\n",
            self.candidate_system, self.current_system, self.split
        ));
        if self.missing_items > 0 {
            output.push_str(&format!(
                "  missing or failed items: {}\n",
                self.missing_items
            ));
        }
        for metric in &self.metrics {
            output.push_str(&format!(
                "  {}: candidate={} current={} [{}] {}\n",
                metric.slot,
                metric
                    .candidate
                    .map_or_else(|| "-".to_owned(), |value| format!("{value:.4}")),
                metric
                    .current
                    .map_or_else(|| "-".to_owned(), |value| format!("{value:.4}")),
                if metric.passed { "pass" } else { "fail" },
                metric.detail
            ));
        }
        for failure in &self.failures {
            output.push_str(&format!("  failure: {failure}\n"));
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CapturedTranscript, DiarizationResult, RecordedTurn, SystemResult};
    use crate::manifest::{
        Access, AudioSource, Item, License, Origin, Provenance, Reference, ReferenceKind, Segment,
        Source, Tags,
    };
    use crate::runner::{EvaluationMode, LanguageMode, ModelKind, ModelSpec, RunRecord};
    use std::collections::{BTreeMap, BTreeSet};

    fn item(id: &str, domain: &str, text: &str, entity: Option<&str>) -> Item {
        let mut tags = Tags::default();
        if let Some(entity) = entity {
            tags.extra
                .insert("clinical_entity".into(), vec![entity.to_owned()]);
        }
        if matches!(domain, "clinical" | "medical" | "therapy") {
            tags.extra
                .insert("recording_source".into(), vec!["synthetic".into()]);
        }
        Item {
            id: id.into(),
            domain: domain.into(),
            session: format!("session-{id}"),
            split: Split::Test,
            access: Access::Restricted,
            origin: Origin::Natural,
            source_id: Some("synthetic".into()),
            allowed_uses: None,
            speaker_count: None,
            tags,
            audio: AudioSource {
                path: format!("audio/{id}.wav"),
                url: None,
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
            },
            source: Some(Provenance {
                description: "synthetic golden fixture".into(),
                url: "https://example.test/golden".into(),
            }),
            license: License {
                spdx: "LicenseRef-synthetic".into(),
                url: String::new(),
                attribution: "Synthetic golden fixture".into(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments: vec![Segment {
                    language: "en".into(),
                    text: text.into(),
                    speaker: Some("A".into()),
                    start_ms: Some(0),
                    end_ms: Some(1_000),
                    words: None,
                }],
                file: None,
            },

            keyterms: None,
        }
    }

    fn fine_corpus() -> Corpus {
        Corpus {
            schema: 2,
            version: "golden-v1".into(),
            sources: BTreeMap::from([(
                "synthetic".into(),
                Source {
                    allowed_uses: vec![AllowedUse::Evaluation],
                },
            )]),
            items: vec![
                item(
                    "clinical-1",
                    "clinical",
                    "chest pain and fever",
                    Some("chest pain"),
                ),
                item("misc-1", "misc", "hello world", None),
            ],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn golden() -> (tempfile::TempDir, GoldenSet) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("golden.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&fine_corpus()).unwrap()).unwrap();
        let golden = GoldenSet::load(&path).unwrap();
        (directory, golden)
    }

    fn model(name: &str) -> ModelSpec {
        ModelSpec {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "1.0.0".into(),
            url: "http://example.test".into(),
            weight: 1.0,
            languages: None,
            manifest: None,
        }
    }

    fn result(text: &str, latency_ms: u64) -> SystemResult {
        SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: vec![CapturedTranscript {
                index: 0,
                language: Some("en".into()),
                text: text.into(),
                words: Vec::new(),
                qa_utterances: Vec::new(),
            }],
            latency_ms: Some(latency_ms),
            audio_ms: Some(1_000),
        }
    }

    fn run(
        golden: &GoldenSet,
        name: &str,
        clinical: &str,
        misc: &str,
        latency_ms: u64,
        turns: Vec<RecordedTurn>,
    ) -> RunRecord {
        let corpus = &golden.corpus;
        RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit: Some(golden.commit.clone()),
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            e2e_failed_items: BTreeSet::new(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: crate::runner::ModelStage::Asr,
            mode: EvaluationMode::Single,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: vec![model(name)],
            allowed_uses: corpus.recorded_uses(),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([(
                name.into(),
                BTreeMap::from([
                    ("clinical-1".into(), result(clinical, latency_ms)),
                    ("misc-1".into(), result(misc, latency_ms)),
                ]),
            )]),
            diarization: BTreeMap::from([(
                "diarizer".into(),
                BTreeMap::from([
                    (
                        "clinical-1".into(),
                        DiarizationResult {
                            turns: turns.clone(),
                            ..DiarizationResult::default()
                        },
                    ),
                    (
                        "misc-1".into(),
                        DiarizationResult {
                            turns,
                            ..DiarizationResult::default()
                        },
                    ),
                ]),
            )]),

            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        }
    }

    fn thresholds() -> GateThresholds {
        GateThresholds {
            wer: Some(MetricThreshold {
                max: Some(0.2),
                max_regression: Some(0.05),
                ..MetricThreshold::default()
            }),
            clinical_entity_recall: Some(MetricThreshold {
                min: Some(1.0),
                ..MetricThreshold::default()
            }),
            diarization_error_rate: Some(MetricThreshold {
                max: Some(0.1),
                max_regression: Some(0.0),
                ..MetricThreshold::default()
            }),
            latency_ms: Some(MetricThreshold {
                max: Some(2_000.0),
                max_regression: Some(100.0),
                ..MetricThreshold::default()
            }),
            keyterm_added_terms: None,
            keyterm_added_clip_share: None,
        }
    }

    fn perfect_turns() -> Vec<RecordedTurn> {
        vec![RecordedTurn {
            start_ms: 0,
            end_ms: 1_000,
            speaker: "A".into(),
        }]
    }

    #[test]
    fn passing_candidate_compares_on_same_commit_and_reports_all_slots() {
        let (_dir, golden) = golden();
        let current = run(
            &golden,
            "current",
            "chest pain and fever",
            "hello world",
            800,
            perfect_turns(),
        );
        let candidate = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        let report = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &thresholds(),
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(report.passed, "{:?}", report.failures);
        assert_eq!(report.golden_commit, golden.commit);
        let slots: Vec<_> = report
            .metrics
            .iter()
            .map(|metric| metric.slot.as_str())
            .collect();
        assert_eq!(
            slots,
            vec![
                "wer",
                "clinical_entity_recall",
                "diarization_error_rate",
                "latency_ms",
                "keyterm_added_terms",
                "keyterm_added_clip_share"
            ]
        );
        assert!(report.metrics.iter().all(|metric| metric.passed));
    }

    #[test]
    fn rejects_commit_mismatch_and_missing_commit() {
        let (_dir, golden) = golden();
        let current = run(
            &golden,
            "current",
            "chest pain and fever",
            "hello world",
            800,
            perfect_turns(),
        );
        let mut candidate = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        candidate.corpus_commit = Some("0".repeat(64));
        let error = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &thresholds(),
            Some(Split::Test),
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(error, GateError::CommitMismatch { .. }));
        candidate.corpus_commit = None;
        let error = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &thresholds(),
            Some(Split::Test),
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(error, GateError::MissingCommit { .. }));
    }

    #[test]
    fn fails_when_selected_asr_run_has_missing_diarization_item() {
        let (_dir, golden) = golden();
        let current = run(
            &golden,
            "current",
            "chest pain and fever",
            "hello world",
            800,
            perfect_turns(),
        );
        let mut candidate = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        candidate
            .diarization
            .get_mut("diarizer")
            .unwrap()
            .remove("misc-1");
        let report = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &thresholds(),
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(!report.passed);
        assert_eq!(report.missing_items, 1);
        assert!(
            report
                .failures
                .iter()
                .any(|failure| failure.contains("missing"))
        );

        let mut failed = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        failed
            .diarization
            .get_mut("diarizer")
            .unwrap()
            .get_mut("misc-1")
            .unwrap()
            .error = Some("diarizer failed".into());
        let report = evaluate_gate(
            &golden,
            &failed,
            &current,
            &thresholds(),
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(!report.passed);
        assert_eq!(report.missing_items, 1);
        assert!(
            report
                .failures
                .iter()
                .any(|failure| failure.contains("missing"))
        );
    }

    #[test]
    fn fails_when_wer_recall_der_or_latency_regresses() {
        let (_dir, golden) = golden();
        let current = run(
            &golden,
            "current",
            "chest pain and fever",
            "hello world",
            800,
            perfect_turns(),
        );
        let candidate = run(
            &golden,
            "candidate",
            "fever",
            "hello wrong",
            5_000,
            Vec::new(),
        );
        let report = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &thresholds(),
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(!report.passed);
        for metric in &report.metrics {
            if matches!(
                metric.slot.as_str(),
                "wer" | "clinical_entity_recall" | "diarization_error_rate" | "latency_ms"
            ) {
                assert!(!metric.passed, "{} should fail", metric.slot);
            }
        }
        assert!(report.failures.len() >= 4);
    }

    #[test]
    fn fails_when_keyterm_added_terms_exceed_threshold_and_when_unmeasured() {
        let mut corpus = fine_corpus();
        corpus.items[1].keyterms = Some(crate::manifest::KeytermMetadata {
            kind: crate::manifest::KeytermKind::Distractor,
            terms: vec![crate::manifest::KeytermTerm {
                term: "metformin".into(),
                alternates: vec![],
            }],
        });
        let directory = tempfile::tempdir().unwrap();
        let manifest_path = directory.path().join("golden-keyterms.json");
        std::fs::write(&manifest_path, serde_json::to_vec_pretty(&corpus).unwrap()).unwrap();
        let golden = GoldenSet::load(&manifest_path).unwrap();
        let mut current = run(
            &golden,
            "current",
            "chest pain and fever",
            "hello world",
            800,
            perfect_turns(),
        );
        let mut candidate = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        let long_result = |text: &str| SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: Vec::new(),
            latency_ms: Some(900),
            audio_ms: Some(1_000),
        };
        current.keyterm_results.insert(
            "current".into(),
            BTreeMap::from([(
                "misc-1".into(),
                BTreeMap::from([(KeytermCondition::Long, long_result("hello world"))]),
            )]),
        );
        candidate.keyterm_results.insert(
            "candidate".into(),
            BTreeMap::from([(
                "misc-1".into(),
                BTreeMap::from([(KeytermCondition::Long, long_result("hello metformin world"))]),
            )]),
        );
        let mut limits = thresholds();
        limits.keyterm_added_terms = Some(MetricThreshold {
            max: Some(0.0),
            ..MetricThreshold::default()
        });
        limits.keyterm_added_clip_share = Some(MetricThreshold {
            max: Some(0.0),
            ..MetricThreshold::default()
        });
        let report = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &limits,
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(!report.passed);
        for slot in ["keyterm_added_terms", "keyterm_added_clip_share"] {
            let metric = report
                .metrics
                .iter()
                .find(|metric| metric.slot == slot)
                .unwrap();
            assert!(!metric.passed, "{slot}: {}", metric.detail);
            assert_eq!(metric.candidate, Some(1.0));
        }

        let unmeasured = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        let report = evaluate_gate(
            &golden,
            &unmeasured,
            &current,
            &limits,
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(!report.passed);
        let metric = report
            .metrics
            .iter()
            .find(|metric| metric.slot == "keyterm_added_terms")
            .unwrap();
        assert!(!metric.passed);
        assert!(metric.detail.contains("not measured"));
    }

    #[test]
    fn fails_when_partial_keyterm_long_results_are_missing() {
        let mut corpus = fine_corpus();
        corpus.items[0].keyterms = Some(crate::manifest::KeytermMetadata {
            kind: crate::manifest::KeytermKind::Term,
            terms: vec![crate::manifest::KeytermTerm {
                term: "chest pain".into(),
                alternates: vec![],
            }],
        });
        corpus.items[1].keyterms = Some(crate::manifest::KeytermMetadata {
            kind: crate::manifest::KeytermKind::Distractor,
            terms: vec![crate::manifest::KeytermTerm {
                term: "metformin".into(),
                alternates: vec![],
            }],
        });
        let directory = tempfile::tempdir().unwrap();
        let manifest_path = directory.path().join("golden-keyterms-partial.json");
        std::fs::write(&manifest_path, serde_json::to_vec_pretty(&corpus).unwrap()).unwrap();
        let golden = GoldenSet::load(&manifest_path).unwrap();
        let long = |text: &str| SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: Vec::new(),
            latency_ms: Some(900),
            audio_ms: Some(1_000),
        };
        let current = run(
            &golden,
            "current",
            "chest pain and fever",
            "hello world",
            800,
            perfect_turns(),
        );
        let mut current = current;
        current.keyterm_results.insert(
            "current".into(),
            BTreeMap::from([
                (
                    "clinical-1".into(),
                    BTreeMap::from([(KeytermCondition::Long, long("chest pain and fever"))]),
                ),
                (
                    "misc-1".into(),
                    BTreeMap::from([(KeytermCondition::Long, long("hello world"))]),
                ),
            ]),
        );
        let mut candidate = run(
            &golden,
            "candidate",
            "chest pain and fever",
            "hello world",
            850,
            perfect_turns(),
        );
        candidate.keyterm_results.insert(
            "candidate".into(),
            BTreeMap::from([(
                "clinical-1".into(),
                BTreeMap::from([(KeytermCondition::Long, long("chest pain and fever"))]),
            )]),
        );
        let mut limits = thresholds();
        limits.keyterm_added_terms = Some(MetricThreshold {
            max: Some(0.0),
            ..MetricThreshold::default()
        });
        let report = evaluate_gate(
            &golden,
            &candidate,
            &current,
            &limits,
            Some(Split::Test),
            None,
            None,
        )
        .unwrap();
        assert!(!report.passed);
        assert_eq!(report.missing_items, 1);
        assert!(
            report
                .failures
                .iter()
                .any(|failure| failure.contains("missing or failed"))
        );
        let metric = report
            .metrics
            .iter()
            .find(|metric| metric.slot == "keyterm_added_terms")
            .unwrap();
        assert!(!metric.passed);
        assert!(metric.candidate.is_none());
    }

    #[test]
    fn checked_in_golden_manifest_satisfies_policy() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../eval/golden/golden-v1.json");
        let golden = GoldenSet::load(&path).unwrap();
        assert_eq!(golden.corpus.version, "golden-v1");
        assert!(golden.corpus.items.len() >= 4);
        let thresholds_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../eval/golden/thresholds.json");
        let thresholds = GateThresholds::load(&thresholds_path).unwrap();
        assert!(thresholds.wer.is_some());
        assert!(thresholds.clinical_entity_recall.is_some());
        assert!(thresholds.diarization_error_rate.is_some());
        assert!(thresholds.latency_ms.is_some());
        assert!(
            golden
                .corpus
                .items
                .iter()
                .any(|item| item.domain == "clinical")
        );
    }

    #[test]
    fn golden_policy_rejects_restricted_or_real_patient_audio() {
        let mut corpus = fine_corpus();
        corpus.items[0].license.spdx = "CC-BY-NC-4.0".into();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("golden.json");
        std::fs::write(&path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        let error = GoldenSet::load(&path).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("permissive license or synthetic")
        );

        let mut corpus = fine_corpus();
        corpus.items[0].domain = "clinical".into();
        corpus.items[0].tags.extra.clear();
        corpus.items[0].license.spdx = "LicenseRef-synthetic".into();
        corpus.items[0].license.url.clear();
        let path = directory.path().join("golden-clinical.json");
        std::fs::write(&path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        let error = GoldenSet::load(&path).unwrap_err();
        assert!(error.to_string().contains("synthetic, acted"));
    }
}
