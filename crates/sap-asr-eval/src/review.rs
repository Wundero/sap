//! Single-model review flag comparison report and threshold calibration.

use std::collections::BTreeMap;

use sap_domain::FlagReason;
use serde::{Deserialize, Serialize};

use crate::capture::{CapturedUtterance, SystemResult};
use crate::manifest::{AllowedUse, AllowedUseError, Corpus, ExcludedItems, Split};
use crate::normalize::normalize;
use crate::runner::RunRecord;

/// Aggregate review-flag metrics for one language or the whole split.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlagMetrics {
    /// Utterances scored in this group.
    pub total_utterances: usize,
    /// Utterances containing at least one reference error.
    pub errorful_utterances: usize,
    /// Utterances flagged by the method.
    pub flagged_utterances: usize,
    /// Errorful utterances that were flagged (true positives).
    pub flagged_errorful: usize,
    /// Correct utterances that were flagged (false positives).
    pub flagged_correct: usize,
    /// Errorful utterances that were not flagged (false negatives).
    pub false_negatives: usize,
    /// Precision: flagged errorful / flagged utterances.
    pub precision: f64,
    /// Recall: flagged errorful / errorful utterances.
    pub recall: f64,
    /// Harmonic mean of precision and recall.
    pub f1: f64,
    /// Share of all error words captured by flagged utterances.
    pub error_word_capture: f64,
    /// Share of correct utterances that were flagged.
    pub false_positive_rate: f64,
}

/// Per-language comparison of agreement flags and confidence flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LanguageReview {
    /// Language tag for the utterances.
    pub language: String,
    /// Metrics for today's agreement flags (`low_agreement` or legacy agreement flags).
    pub agreement: FlagMetrics,
    /// Metrics for saved single-model confidence flags.
    pub confidence: FlagMetrics,
    /// Candidate confidence thresholds when calibration was requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<CandidateMetrics>,
}

/// Metrics for one candidate confidence threshold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateMetrics {
    /// Candidate threshold.
    pub threshold: f64,
    /// Metrics at this threshold.
    pub metrics: FlagMetrics,
}

/// Comparison report for review flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewReport {
    /// Corpus version.
    pub corpus_version: String,
    /// Split scored, or `None` for all splits.
    pub split: Option<Split>,
    /// Allowed use applied to corpus and run items.
    pub purpose: AllowedUse,
    /// System used from the run (`consensus` or the sole model).
    pub system: String,
    /// Items excluded by allowed-use filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_by_allowed_uses: Vec<ExcludedItems>,
    /// Total scored utterances.
    pub scored_utterances: usize,
    /// Overall agreement and confidence metrics.
    pub overall: LanguageReview,
    /// Metrics by utterance language.
    pub languages: Vec<LanguageReview>,
    /// Overall candidate metrics when thresholds were supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<CandidateMetrics>,
}

impl ReviewReport {
    /// Renders a compact human-readable table.
    #[must_use]
    pub fn render_text(&self) -> String {
        let split = match self.split {
            Some(Split::Dev) => "dev",
            Some(Split::Test) => "test",
            None => "all",
        };
        let mut output = format!(
            "Review flags for {} on {} split ({}, {} scored utterance(s))\n",
            self.system,
            split,
            self.purpose.as_str(),
            self.scored_utterances
        );
        for excluded in &self.excluded_by_allowed_uses {
            output.push_str(&format!("Filtered data: {}\n", excluded.message()));
        }
        output.push_str("group\tmethod\tthreshold\tflagged\tcaught\terrors\tcorrect_flagged\tfalse_positive_rate\terror_capture\n");
        for review in std::iter::once(&self.overall).chain(self.languages.iter()) {
            render_row(
                &mut output,
                &review.language,
                "agreement",
                None,
                &review.agreement,
            );
            render_row(
                &mut output,
                &review.language,
                "confidence",
                None,
                &review.confidence,
            );
            for candidate in &review.candidates {
                render_row(
                    &mut output,
                    &review.language,
                    "threshold",
                    Some(candidate.threshold),
                    &candidate.metrics,
                );
            }
        }
        if let Some(recommended) = &self.recommended {
            output.push_str(&format!(
                "recommended threshold {:.2}: f1={:.3} false_positive_rate={:.3}\n",
                recommended.threshold,
                recommended.metrics.f1,
                recommended.metrics.false_positive_rate
            ));
        }
        output
    }
}

fn render_row(
    output: &mut String,
    language: &str,
    method: &str,
    threshold: Option<f64>,
    metrics: &FlagMetrics,
) {
    let threshold = threshold.map_or_else(|| "-".to_owned(), |value| format!("{value:.2}"));
    output.push_str(&format!(
        "{language}\t{method}\t{threshold}\t{}\t{}\t{}\t{}\t{:.3}\t{:.3}\n",
        metrics.flagged_utterances,
        metrics.flagged_errorful,
        metrics.errorful_utterances,
        metrics.flagged_correct,
        metrics.false_positive_rate,
        metrics.error_word_capture
    ));
}

/// Builds a review flag comparison report, enforcing shared allowed-use filtering.
///
/// When candidate thresholds are supplied the report is calibration output: it requires
/// the `dev` split and filters corpus and run items for `tuning` use.
pub fn build_review_report(
    corpus: &Corpus,
    run: &RunRecord,
    split: Option<Split>,
    thresholds: Option<&[f64]>,
    strict: bool,
) -> Result<ReviewReport, ReviewReportError> {
    if run.corpus_version != corpus.version {
        return Err(ReviewReportError::CorpusMismatch {
            run: run.corpus_version.clone(),
            manifest: corpus.version.clone(),
        });
    }
    if let Some(item) = corpus
        .items
        .iter()
        .find(|item| item.reference.file.is_some() && !item.reference.has_inline_text())
    {
        return Err(ReviewReportError::UnresolvedReference(item.id.clone()));
    }
    let purpose = if thresholds.is_some() {
        if split != Some(Split::Dev) {
            return Err(ReviewReportError::TuningRequiresDev);
        }
        AllowedUse::Tuning
    } else {
        AllowedUse::Evaluation
    };
    let (filtered_corpus, corpus_excluded) = corpus.filter_allowed(purpose, strict)?;
    let (corpus, run_excluded) = run.filter_corpus_for_use(&filtered_corpus, purpose, strict)?;
    let mut excluded: Vec<ExcludedItems> = corpus_excluded.into_iter().collect();
    excluded.extend(run_excluded);
    let system_name = select_system(run)?;
    let system = &run.systems[&system_name];
    let mut samples = Vec::new();
    for item in &corpus.items {
        if split.is_some_and(|split| item.split != split) {
            continue;
        }
        if item.reference.kind != crate::manifest::ReferenceKind::HumanVerified {
            continue;
        }
        let Some(result) = system.get(&item.id) else {
            continue;
        };
        collect_item_samples(item, result, &mut samples);
    }
    if samples.is_empty() {
        return Err(ReviewReportError::NoSamples);
    }
    let overall_samples: Vec<&ReviewSample> = samples.iter().collect();
    let overall = build_language_review("all", &overall_samples, thresholds);
    let mut by_language: BTreeMap<String, Vec<&ReviewSample>> = BTreeMap::new();
    for sample in &samples {
        by_language
            .entry(sample.language.clone())
            .or_default()
            .push(sample);
    }
    let languages = by_language
        .into_iter()
        .map(|(language, samples)| build_language_review(&language, &samples, thresholds))
        .collect();
    let recommended = thresholds.and_then(|values| recommend_threshold(values, &overall_samples));
    Ok(ReviewReport {
        corpus_version: corpus.version.clone(),
        split,
        purpose,
        system: system_name,
        excluded_by_allowed_uses: excluded,
        scored_utterances: samples.len(),
        overall,
        languages,
        recommended,
    })
}

/// Errors from review report construction.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ReviewReportError {
    /// Run and manifest versions differ.
    #[error("run corpus version {run:?} does not match manifest version {manifest:?}")]
    CorpusMismatch {
        /// Run version.
        run: String,
        /// Manifest version.
        manifest: String,
    },
    /// Threshold calibration must stay on the dev split.
    #[error("confidence threshold calibration requires --split dev")]
    TuningRequiresDev,
    /// Allowed-use filtering failed.
    #[error(transparent)]
    AllowedUse(#[from] AllowedUseError),
    /// A reference still points at an external file because --data-dir was omitted.
    #[error("item {0:?} has an external reference file; pass --data-dir to load it")]
    UnresolvedReference(String),
    /// Run has no single obvious system.
    #[error("run has systems {0:?}; expected consensus or exactly one model system")]
    AmbiguousSystem(Vec<String>),
    /// No human-verified utterances with QA metadata were found.
    #[error("run has no scored utterances with review metadata for this split")]
    NoSamples,
}

fn select_system(run: &RunRecord) -> Result<String, ReviewReportError> {
    if run.systems.contains_key("consensus") {
        return Ok("consensus".into());
    }
    if run.systems.len() == 1 {
        return Ok(run.systems.keys().next().cloned().unwrap_or_default());
    }
    Err(ReviewReportError::AmbiguousSystem(
        run.systems.keys().cloned().collect(),
    ))
}

struct ReviewSample {
    language: String,
    errors: usize,
    agreement_score: Option<f64>,
    confidence_score: Option<f64>,
    flagged_for_review: bool,
    flag_reasons: Vec<FlagReason>,
}

impl ReviewSample {
    fn has_error(&self) -> bool {
        self.errors > 0
    }

    fn agreement_flagged(&self) -> bool {
        self.flag_reasons.contains(&FlagReason::LowAgreement)
            || (self.agreement_score.is_some() && self.flagged_for_review)
    }

    fn confidence_flagged(&self) -> bool {
        self.flagged_for_review
            && (self.agreement_score.is_none()
                || self
                    .flag_reasons
                    .iter()
                    .any(|reason| *reason != FlagReason::LowAgreement))
    }

    fn threshold_flagged(&self, threshold: f64) -> bool {
        if self
            .flag_reasons
            .contains(&FlagReason::UncertainSpeechDetection)
        {
            return true;
        }
        match self.confidence_score {
            Some(score) => score < threshold,
            None => self.confidence_flagged(),
        }
    }
}

fn collect_item_samples(
    item: &crate::manifest::Item,
    result: &SystemResult,
    samples: &mut Vec<ReviewSample>,
) {
    let utterances: Vec<&CapturedUtterance> = result
        .chunks
        .iter()
        .flat_map(|chunk| chunk.qa_utterances.iter())
        .collect();
    if utterances.is_empty() {
        return;
    }
    let mut reference_languages: Vec<String> = Vec::new();
    let mut reference = Vec::new();
    for segment in &item.reference.segments {
        if !reference_languages.contains(&segment.language) {
            reference_languages.push(segment.language.clone());
        }
        reference.extend(normalize(&segment.text, &segment.language));
    }
    let default_language = if reference_languages.len() == 1 {
        reference_languages[0].clone()
    } else {
        "und".into()
    };
    let mut hypothesis = Vec::new();
    let mut utterance_ids = Vec::new();
    let mut utterance_languages = Vec::with_capacity(utterances.len());
    for (index, utterance) in utterances.iter().enumerate() {
        let language = utterance
            .language
            .clone()
            .unwrap_or_else(|| default_language.clone());
        let tokens = normalize(&utterance.text, &language);
        utterance_ids.extend(std::iter::repeat_n(index, tokens.len()));
        hypothesis.extend(tokens);
        utterance_languages.push(language);
    }
    let errors = align_errors(&reference, &hypothesis, &utterance_ids);
    for (index, utterance) in utterances.iter().enumerate() {
        if utterance.agreement_score.is_none()
            && utterance.confidence_score.is_none()
            && !utterance.flagged_for_review
            && utterance.flag_reasons.is_empty()
        {
            continue;
        }
        samples.push(ReviewSample {
            language: utterance_languages[index].clone(),
            errors: errors.get(&index).copied().unwrap_or(0),
            agreement_score: utterance.agreement_score,
            confidence_score: utterance.confidence_score,
            flagged_for_review: utterance.flagged_for_review,
            flag_reasons: utterance.flag_reasons.clone(),
        });
    }
}

fn align_errors(
    reference: &[String],
    hypothesis: &[String],
    utterance_ids: &[usize],
) -> BTreeMap<usize, usize> {
    let rows = reference.len() + 1;
    let columns = hypothesis.len() + 1;
    let mut dp = vec![0_usize; rows * columns];
    for (row, cell) in dp.iter_mut().step_by(columns).enumerate() {
        *cell = row;
    }
    for (column, cell) in dp.iter_mut().take(columns).enumerate() {
        *cell = column;
    }
    for row in 1..rows {
        for column in 1..columns {
            let substitution = dp[(row - 1) * columns + column - 1]
                + usize::from(reference[row - 1] != hypothesis[column - 1]);
            dp[row * columns + column] = substitution
                .min(dp[(row - 1) * columns + column] + 1)
                .min(dp[row * columns + column - 1] + 1);
        }
    }
    let mut errors = BTreeMap::new();
    let mut row = reference.len();
    let mut column = hypothesis.len();
    while row > 0 || column > 0 {
        if row > 0 && column > 0 {
            let cost = usize::from(reference[row - 1] != hypothesis[column - 1]);
            if dp[row * columns + column] == dp[(row - 1) * columns + column - 1] + cost {
                if cost > 0
                    && let Some(index) = utterance_ids.get(column - 1)
                {
                    *errors.entry(*index).or_insert(0) += 1;
                }
                row -= 1;
                column -= 1;
                continue;
            }
        }
        if column > 0
            && (row == 0 || dp[row * columns + column] == dp[row * columns + column - 1] + 1)
        {
            if let Some(index) = utterance_ids.get(column - 1) {
                *errors.entry(*index).or_insert(0) += 1;
            }
            column -= 1;
        } else {
            if column > 0 {
                if let Some(index) = utterance_ids.get(column - 1) {
                    *errors.entry(*index).or_insert(0) += 1;
                }
            } else if let Some(index) = utterance_ids.first() {
                *errors.entry(*index).or_insert(0) += 1;
            }
            row -= 1;
        }
    }
    errors
}

fn flag_metrics(samples: &[&ReviewSample], flagged: impl Fn(&ReviewSample) -> bool) -> FlagMetrics {
    let mut result = FlagMetrics::default();
    let mut total_errors = 0_usize;
    let mut captured_errors = 0_usize;
    for sample in samples {
        result.total_utterances += 1;
        let has_error = sample.has_error();
        total_errors += sample.errors;
        if has_error {
            result.errorful_utterances += 1;
        }
        if flagged(sample) {
            result.flagged_utterances += 1;
            captured_errors += sample.errors;
            if has_error {
                result.flagged_errorful += 1;
            } else {
                result.flagged_correct += 1;
            }
        } else if has_error {
            result.false_negatives += 1;
        }
    }
    let correct = result.total_utterances - result.errorful_utterances;
    result.precision = if result.flagged_utterances == 0 {
        0.0
    } else {
        result.flagged_errorful as f64 / result.flagged_utterances as f64
    };
    result.recall = if result.errorful_utterances == 0 {
        0.0
    } else {
        result.flagged_errorful as f64 / result.errorful_utterances as f64
    };
    result.f1 = if result.flagged_errorful == 0 {
        0.0
    } else {
        2.0 * result.flagged_errorful as f64
            / (2.0 * result.flagged_errorful as f64
                + result.flagged_correct as f64
                + result.false_negatives as f64)
    };
    result.error_word_capture = if total_errors == 0 {
        0.0
    } else {
        captured_errors as f64 / total_errors as f64
    };
    result.false_positive_rate = if correct == 0 {
        0.0
    } else {
        result.flagged_correct as f64 / correct as f64
    };
    result
}

fn build_language_review(
    language: &str,
    samples: &[&ReviewSample],
    thresholds: Option<&[f64]>,
) -> LanguageReview {
    let agreement = flag_metrics(samples, ReviewSample::agreement_flagged);
    let confidence = flag_metrics(samples, ReviewSample::confidence_flagged);
    let candidates = thresholds
        .map(|values| {
            values
                .iter()
                .map(|threshold| CandidateMetrics {
                    threshold: *threshold,
                    metrics: flag_metrics(samples, |sample| sample.threshold_flagged(*threshold)),
                })
                .collect()
        })
        .unwrap_or_default();
    LanguageReview {
        language: language.to_owned(),
        agreement,
        confidence,
        candidates,
    }
}

fn recommend_threshold(thresholds: &[f64], samples: &[&ReviewSample]) -> Option<CandidateMetrics> {
    thresholds
        .iter()
        .map(|threshold| CandidateMetrics {
            threshold: *threshold,
            metrics: flag_metrics(samples, |sample| sample.threshold_flagged(*threshold)),
        })
        .max_by(|left, right| {
            left.metrics
                .f1
                .total_cmp(&right.metrics.f1)
                .then_with(|| {
                    left.metrics
                        .error_word_capture
                        .total_cmp(&right.metrics.error_word_capture)
                })
                .then_with(|| {
                    right
                        .metrics
                        .flagged_utterances
                        .cmp(&left.metrics.flagged_utterances)
                })
                .then_with(|| right.threshold.total_cmp(&left.threshold))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CapturedTranscript;
    use crate::manifest::{Item, RecordedUses, Reference, ReferenceKind, Segment};

    fn sample(
        language: &str,
        errors: usize,
        score: f64,
        flagged: bool,
        reasons: Vec<FlagReason>,
    ) -> ReviewSample {
        ReviewSample {
            language: language.into(),
            errors,
            agreement_score: None,
            confidence_score: Some(score),
            flagged_for_review: flagged,
            flag_reasons: reasons,
        }
    }

    #[test]
    fn flag_metrics_reports_catch_and_false_positive_rate() {
        let samples = [
            sample("en", 1, 0.2, true, vec![FlagReason::LowWordConfidence]),
            sample("en", 0, 0.9, false, Vec::new()),
            sample("en", 1, 0.8, false, Vec::new()),
        ];
        let refs: Vec<&ReviewSample> = samples.iter().collect();
        let confidence = flag_metrics(&refs, ReviewSample::confidence_flagged);
        assert_eq!(confidence.flagged_errorful, 1);
        assert_eq!(confidence.flagged_correct, 0);
        assert_eq!(confidence.false_negatives, 1);
        assert_eq!(confidence.false_positive_rate, 0.0);
        assert_eq!(confidence.error_word_capture, 0.5);

        let agreement = flag_metrics(&refs, ReviewSample::agreement_flagged);
        assert_eq!(agreement.flagged_utterances, 0);
        assert_eq!(agreement.recall, 0.0);
    }

    #[test]
    fn uncertain_speech_detection_is_flagged_at_every_threshold() {
        let sample = sample(
            "en",
            0,
            0.99,
            true,
            vec![FlagReason::UncertainSpeechDetection],
        );
        assert!(sample.confidence_flagged());
        assert!(sample.threshold_flagged(0.1));
        assert!(sample.threshold_flagged(0.9));
    }

    #[test]
    fn align_errors_charges_deletions_to_preceding_utterance() {
        let reference: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let hypothesis: Vec<String> = ["a", "c"].map(String::from).to_vec();
        let errors = align_errors(&reference, &hypothesis, &[0, 1]);
        assert_eq!(errors.get(&0), Some(&1));
        assert_eq!(errors.get(&1), None);
    }

    fn corpus(split: Split, allowed: Vec<AllowedUse>) -> Corpus {
        Corpus {
            schema: 2,
            version: "test-1".into(),
            sources: BTreeMap::new(),
            items: vec![Item {
                id: "item-1".into(),
                domain: "misc".into(),
                session: "s1".into(),
                split,
                access: crate::manifest::Access::Public,
                origin: crate::manifest::Origin::Natural,
                source_id: None,
                allowed_uses: Some(allowed),
                speaker_count: None,
                tags: crate::manifest::Tags::default(),
                audio: crate::manifest::AudioSource {
                    path: "audio.wav".into(),
                    variants: BTreeMap::new(),
                    url: None,
                    sha256: "00".into(),
                },
                source: None,
                license: crate::manifest::License {
                    spdx: "CC-BY-4.0".into(),
                    url: "https://example.test/license".into(),
                    attribution: "test".into(),
                },
                reference: Reference {
                    kind: ReferenceKind::HumanVerified,
                    segments: vec![Segment {
                        language: "en".into(),
                        text: "hello world".into(),
                        speaker: None,
                        start_ms: None,
                        end_ms: None,
                        words: None,
                    }],
                    file: None,
                },
                keyterms: None,
            }],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn run(allowed: Vec<AllowedUse>) -> RunRecord {
        let utterances = vec![
            CapturedUtterance {
                text: "wrong".into(),
                agreement_score: None,
                confidence_score: Some(0.2),
                flagged_for_review: true,
                flag_reasons: vec![FlagReason::LowWordConfidence],
                language: Some("en".into()),
            },
            CapturedUtterance {
                text: "world".into(),
                agreement_score: None,
                confidence_score: Some(0.9),
                flagged_for_review: false,
                flag_reasons: Vec::new(),
                language: Some("en".into()),
            },
        ];
        RunRecord {
            corpus_version: "test-1".into(),
            corpus_commit: None,
            item_ids: vec!["item-1".into()],
            window_ms: 30_000,
            settings: serde_json::json!({}),
            stage: crate::runner::ModelStage::Asr,
            mode: crate::runner::EvaluationMode::Single,
            language_mode: crate::runner::LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: Vec::new(),
            allowed_uses: BTreeMap::from([(
                "item-1".into(),
                RecordedUses {
                    source_id: None,
                    allowed_uses: allowed,
                },
            )]),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([(
                "qwen3".into(),
                BTreeMap::from([(
                    "item-1".into(),
                    SystemResult {
                        transcript: Some("wrong world".into()),
                        error: None,
                        chunks: vec![CapturedTranscript {
                            index: 0,
                            language: Some("en".into()),
                            text: "wrong world".into(),
                            words: Vec::new(),
                            qa_utterances: utterances,
                        }],
                        latency_ms: None,
                        audio_ms: None,
                    },
                )]),
            )]),
            e2e_failed_items: Default::default(),
            e2e_failed_conditions: BTreeMap::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),
        }
    }

    #[test]
    fn report_compares_agreement_and_confidence_flags_by_language() {
        let test_corpus = corpus(Split::Dev, vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let test_run = run(vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let report =
            build_review_report(&test_corpus, &test_run, Some(Split::Dev), None, false).unwrap();
        assert_eq!(report.system, "qwen3");
        assert_eq!(report.languages.len(), 1);
        assert_eq!(report.languages[0].language, "en");
        assert_eq!(report.languages[0].confidence.flagged_errorful, 1);
        assert_eq!(report.languages[0].agreement.flagged_utterances, 0);
        assert!(report.render_text().contains("agreement"));
    }

    #[test]
    fn calibration_filters_tuning_uses_and_requires_dev_split() {
        let eval_only_corpus = corpus(Split::Dev, vec![AllowedUse::Evaluation]);
        let eval_only_run = run(vec![AllowedUse::Evaluation]);
        let err = build_review_report(
            &eval_only_corpus,
            &eval_only_run,
            Some(Split::Dev),
            Some(&[0.5, 0.7]),
            false,
        )
        .unwrap_err();
        assert!(matches!(err, ReviewReportError::AllowedUse(_)));

        let test_corpus = corpus(
            Split::Test,
            vec![AllowedUse::Evaluation, AllowedUse::Tuning],
        );
        let test_run = run(vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let err = build_review_report(
            &test_corpus,
            &test_run,
            Some(Split::Test),
            Some(&[0.5, 0.7]),
            false,
        )
        .unwrap_err();
        assert_eq!(err, ReviewReportError::TuningRequiresDev);
    }

    #[test]
    fn external_reference_files_require_data_dir() {
        let mut test_corpus = corpus(Split::Dev, vec![AllowedUse::Evaluation]);
        test_corpus.items[0].reference.segments.clear();
        test_corpus.items[0].reference.file = Some(crate::manifest::ReferenceFile {
            path: "references/item-1.json".into(),
            url: None,
            sha256: "00".repeat(32),
        });
        let test_run = run(vec![AllowedUse::Evaluation]);
        let err = build_review_report(&test_corpus, &test_run, Some(Split::Dev), None, false)
            .unwrap_err();
        assert_eq!(err, ReviewReportError::UnresolvedReference("item-1".into()));
        assert!(err.to_string().contains("--data-dir"));
    }

    #[test]
    fn allowed_use_exclusions_are_not_double_counted() {
        let mut test_corpus = corpus(Split::Dev, vec![AllowedUse::Evaluation]);
        test_corpus.items[0].allowed_uses = Some(Vec::new());
        let mut second = test_corpus.items[0].clone();
        second.id = "item-2".into();
        second.allowed_uses = Some(vec![AllowedUse::Evaluation]);
        test_corpus.items.push(second);

        let mut test_run = run(vec![AllowedUse::Evaluation]);
        test_run.allowed_uses.insert(
            "item-1".into(),
            RecordedUses {
                source_id: None,
                allowed_uses: Vec::new(),
            },
        );
        let second_result = test_run.systems["qwen3"]["item-1"].clone();
        test_run.systems.get_mut("qwen3").unwrap().insert(
            "item-2".into(),
            SystemResult {
                chunks: vec![CapturedTranscript {
                    index: 0,
                    language: Some("en".into()),
                    text: "wrong world".into(),
                    words: Vec::new(),
                    qa_utterances: vec![CapturedUtterance {
                        text: "wrong world".into(),
                        agreement_score: None,
                        confidence_score: Some(0.9),
                        flagged_for_review: false,
                        flag_reasons: Vec::new(),
                        language: Some("en".into()),
                    }],
                }],
                ..second_result
            },
        );
        test_run.allowed_uses.insert(
            "item-2".into(),
            RecordedUses {
                source_id: None,
                allowed_uses: vec![AllowedUse::Evaluation],
            },
        );
        let report =
            build_review_report(&test_corpus, &test_run, Some(Split::Dev), None, false).unwrap();
        let excluded_items: usize = report
            .excluded_by_allowed_uses
            .iter()
            .map(|entry| entry.items)
            .sum();
        assert_eq!(excluded_items, 1);
    }

    #[test]
    fn unknown_confidence_samples_are_included_and_flagged_across_thresholds() {
        let test_corpus = corpus(Split::Dev, vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let mut test_run = run(vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let result = test_run
            .systems
            .get_mut("qwen3")
            .unwrap()
            .get_mut("item-1")
            .unwrap();
        result.chunks[0].qa_utterances = vec![
            CapturedUtterance {
                text: "wrong".into(),
                agreement_score: None,
                confidence_score: None,
                flagged_for_review: true,
                flag_reasons: vec![FlagReason::UnknownWordConfidence, FlagReason::Repetition],
                language: Some("en".into()),
            },
            CapturedUtterance {
                text: "world".into(),
                agreement_score: None,
                confidence_score: None,
                flagged_for_review: false,
                flag_reasons: vec![FlagReason::UnknownWordConfidence],
                language: Some("en".into()),
            },
        ];
        let report = build_review_report(
            &test_corpus,
            &test_run,
            Some(Split::Dev),
            Some(&[0.1, 0.5, 0.9]),
            false,
        )
        .unwrap();
        assert_eq!(report.scored_utterances, 2);
        assert_eq!(report.overall.confidence.flagged_utterances, 1);
        assert_eq!(report.overall.confidence.flagged_errorful, 1);
        assert_eq!(report.languages[0].confidence.flagged_errorful, 1);
        for candidate in &report.overall.candidates {
            assert_eq!(
                candidate.metrics.flagged_utterances, 1,
                "runtime-flagged unknown confidence must stay flagged at threshold {}",
                candidate.threshold
            );
            assert_eq!(candidate.metrics.flagged_errorful, 1);
            assert_eq!(candidate.metrics.flagged_correct, 0);
        }
    }

    #[test]
    fn calibration_recommends_threshold_on_dev() {
        let test_corpus = corpus(Split::Dev, vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let test_run = run(vec![AllowedUse::Evaluation, AllowedUse::Tuning]);
        let report = build_review_report(
            &test_corpus,
            &test_run,
            Some(Split::Dev),
            Some(&[0.5, 0.8]),
            false,
        )
        .unwrap();
        let recommended = report.recommended.unwrap();
        assert_eq!(recommended.threshold, 0.5);
        assert_eq!(recommended.metrics.flagged_errorful, 1);
        assert_eq!(recommended.metrics.flagged_correct, 0);
    }
}
