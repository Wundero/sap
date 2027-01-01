//! Agreement scoring and review flagging for ASR consensus output.

use std::collections::BTreeMap;

use sap_domain::{FlagReason, Utterance};
use serde::{Deserialize, Serialize};

/// Default threshold below which an utterance is flagged for review.
pub const DEFAULT_QA_FLAG_THRESHOLD: f64 = 0.7;

/// Word margin below which a word is considered contested.
pub(crate) const CONTESTED_MARGIN_THRESHOLD: f64 = 0.6;

/// Agreement score between ASR hypotheses.
///
/// Higher scores mean stronger agreement. Use [`QaScore::quality`] to get a
/// unified value in `[0.0, 1.0]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum QaScore {
    /// Word error rate between two hypotheses. Lower WER means more agreement.
    TwoWay {
        /// Word error rate in `[0.0, 1.0]`; lower is better.
        wer: f64,
    },
    /// Mean per-word vote margin from ROVER. Higher margin means more agreement.
    ThreeWay {
        /// Mean vote margin across all words in `[0.0, 1.0]`.
        mean_vote_margin: f64,
        /// Spans of low-agreement words.
        contested_spans: Vec<ContestedSpan>,
    },
}

impl QaScore {
    /// Unified agreement quality in `[0.0, 1.0]`; higher is better.
    ///
    /// `TwoWay` inverts WER so a perfect match is `1.0`; `ThreeWay` returns the
    /// mean vote margin directly.
    #[must_use]
    pub fn quality(&self) -> f64 {
        match self {
            Self::TwoWay { wer } => (1.0 - *wer).max(0.0),
            Self::ThreeWay {
                mean_vote_margin, ..
            } => *mean_vote_margin,
        }
    }
}

/// A contiguous span of words where hypotheses disagreed.
///
/// `end_word_idx` is inclusive. `margin` is the mean vote margin across the
/// span and is always below `0.6`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContestedSpan {
    /// Index of the first word in the span (inclusive).
    pub start_word_idx: usize,
    /// Index of the last word in the span (inclusive).
    pub end_word_idx: usize,
    /// Mean vote margin across the span; always `< 0.6`.
    pub margin: f64,
}

/// A single ASR model hypothesis, tokenized into words.
#[derive(Debug, Clone)]
pub struct TranscriptHypothesis {
    /// Name of the ASR model that produced this hypothesis.
    pub model: String,
    /// Whitespace-tokenized words of the transcript.
    pub text: Vec<String>,
    /// Model confidence for this hypothesis.
    pub confidence: f64,
}

impl TranscriptHypothesis {
    /// Build a hypothesis from a model name, a whitespace-separated transcript,
    /// and a confidence value.
    #[must_use]
    pub fn new(model: impl Into<String>, text: impl Into<String>, confidence: f64) -> Self {
        Self {
            model: model.into(),
            text: text.into().split_whitespace().map(str::to_string).collect(),
            confidence,
        }
    }
}

/// Which reconciliation strategy produced a set of hypotheses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconciliationType {
    /// Two hypotheses compared with WER.
    TwoWay,
    /// Three or more hypotheses combined via ROVER vote margins.
    ThreeWay,
}

/// Computes the agreement score for a set of hypotheses.
///
/// `TwoWay` requires exactly two hypotheses: `hypotheses[0]` is the reference
/// and `hypotheses[1]` is the hypothesis. `ThreeWay` returns a zeroed score as
/// a placeholder — real three-way scoring needs ROVER vote margins, which come
/// from alignment rather than raw hypothesis text. Use
/// [`compute_three_way_from_margins`] for that.
#[must_use]
pub fn compute_agreement_score(
    hypotheses: &[TranscriptHypothesis],
    reconciliation_type: ReconciliationType,
) -> QaScore {
    match reconciliation_type {
        ReconciliationType::TwoWay => {
            debug_assert_eq!(hypotheses.len(), 2);
            let wer = word_error_rate(&hypotheses[0].text, &hypotheses[1].text);
            QaScore::TwoWay { wer }
        }
        ReconciliationType::ThreeWay => QaScore::ThreeWay {
            mean_vote_margin: 0.0,
            contested_spans: Vec::new(),
        },
    }
}

/// Computes the two-way agreement score for tokenized hypotheses.
#[must_use]
pub(crate) fn two_way_score(reference: &[String], hypothesis: &[String]) -> QaScore {
    QaScore::TwoWay {
        wer: word_error_rate(reference, hypothesis),
    }
}

/// Computes a three-way score from per-word ROVER vote margins.
///
/// Words with a margin below `0.6` are contested. Contiguous contested runs
/// are merged when separated by fewer than two words, spans shorter than two
/// words are discarded as noise, and each surviving span's `margin` is the mean
/// of its word margins.
#[must_use]
pub fn compute_three_way_from_margins(margins: &[f64]) -> QaScore {
    let mean_vote_margin = if margins.is_empty() {
        0.0
    } else {
        margins.iter().sum::<f64>() / margins.len() as f64
    };

    let contested_spans = contested_spans(margins);

    QaScore::ThreeWay {
        mean_vote_margin,
        contested_spans,
    }
}

/// Decides whether an agreement score falls below the review threshold.
#[must_use]
pub fn should_flag(score: &QaScore, threshold: f64) -> bool {
    score.quality() < threshold
}

/// Detects contested spans from per-word vote margins.
fn contested_spans(margins: &[f64]) -> Vec<ContestedSpan> {
    // Group contiguous words whose margin is below the contested threshold.
    let mut raw: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, &margin) in margins.iter().enumerate() {
        if margin < CONTESTED_MARGIN_THRESHOLD {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            raw.push((s, idx - 1));
        }
    }
    if let Some(s) = start {
        raw.push((s, margins.len() - 1));
    }

    // Merge spans separated by fewer than two words.
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in raw {
        if let Some((_, prev_e)) = merged.last_mut()
            && s - *prev_e - 1 < 2
        {
            *prev_e = e;
            continue;
        }
        merged.push((s, e));
    }

    // Drop spans shorter than two words and compute per-span mean margin.
    merged
        .into_iter()
        .filter(|&(s, e)| e - s + 1 >= 2)
        .map(|(s, e)| ContestedSpan {
            start_word_idx: s,
            end_word_idx: e,
            margin: margins[s..=e].iter().sum::<f64>() / (e - s + 1) as f64,
        })
        .collect()
}

/// Word-level Levenshtein distance between two tokenized transcripts.
fn levenshtein_distance(a: &[String], b: &[String]) -> usize {
    let mut dist = vec![0_usize; (a.len() + 1) * (b.len() + 1)];
    let stride = b.len() + 1;
    for (i, cell) in dist.iter_mut().enumerate().take(a.len() + 1) {
        *cell = i;
    }
    for (j, cell) in dist.iter_mut().take(b.len() + 1).enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let substitution_cost = usize::from(a[i - 1] != b[j - 1]);
            dist[i * stride + j] = (dist[(i - 1) * stride + j] + 1)
                .min(dist[i * stride + j - 1] + 1)
                .min(dist[(i - 1) * stride + j - 1] + substitution_cost);
        }
    }
    dist[a.len() * stride + b.len()]
}

/// Word error rate: Levenshtein distance divided by reference length.
///
/// Empty reference with an empty hypothesis is `0.0`; empty reference with a
/// non-empty hypothesis is `1.0`.
fn word_error_rate(reference: &[String], hypothesis: &[String]) -> f64 {
    if reference.is_empty() {
        return if hypothesis.is_empty() { 0.0 } else { 1.0 };
    }
    levenshtein_distance(reference, hypothesis) as f64 / reference.len() as f64
}

/// Default per-model thresholds for single-model uncertainty scoring.
pub const DEFAULT_LOW_WORD_CONFIDENCE: f64 = 0.6;
/// Default language-confidence threshold for single-model review.
pub const DEFAULT_LOW_LANGUAGE_CONFIDENCE: f64 = 0.6;
/// Default maximum fraction of words belonging to repeated n-grams.
pub const DEFAULT_MAX_REPETITION_RATIO: f64 = 0.35;
/// Default minimum plausible non-whitespace characters per second.
pub const DEFAULT_MIN_CHARS_PER_SECOND: f64 = 0.5;
/// Default maximum plausible non-whitespace characters per second.
pub const DEFAULT_MAX_CHARS_PER_SECOND: f64 = 25.0;

/// Per-model thresholds and signal settings for single-model review flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfidenceCalibration {
    /// Combined confidence score below which an utterance is flagged.
    pub threshold: f64,
    /// Mean word confidence below which low-confidence words are uncertain.
    pub low_word_confidence: f64,
    /// Language confidence below which the language is uncertain.
    pub low_language_confidence: f64,
    /// Maximum repeated-word fraction before repetition is flagged.
    pub max_repetition_ratio: f64,
    /// Minimum plausible non-whitespace characters per second.
    pub min_chars_per_second: f64,
    /// Maximum plausible non-whitespace characters per second.
    pub max_chars_per_second: f64,
    /// Whether the model's word confidence is calibrated and usable.
    pub word_confidence_available: bool,
}

impl Default for ConfidenceCalibration {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_QA_FLAG_THRESHOLD,
            low_word_confidence: DEFAULT_LOW_WORD_CONFIDENCE,
            low_language_confidence: DEFAULT_LOW_LANGUAGE_CONFIDENCE,
            max_repetition_ratio: DEFAULT_MAX_REPETITION_RATIO,
            min_chars_per_second: DEFAULT_MIN_CHARS_PER_SECOND,
            max_chars_per_second: DEFAULT_MAX_CHARS_PER_SECOND,
            word_confidence_available: true,
        }
    }
}

impl ConfidenceCalibration {
    /// Checks that thresholds and limits are finite and in range.
    ///
    /// # Errors
    ///
    /// Returns a message naming the invalid field.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("threshold", self.threshold),
            ("low_word_confidence", self.low_word_confidence),
            ("low_language_confidence", self.low_language_confidence),
            ("max_repetition_ratio", self.max_repetition_ratio),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!("confidence {name} must be between 0 and 1"));
            }
        }
        if !self.min_chars_per_second.is_finite() || self.min_chars_per_second <= 0.0 {
            return Err("confidence min_chars_per_second must be greater than 0".into());
        }
        if !self.max_chars_per_second.is_finite()
            || self.max_chars_per_second < self.min_chars_per_second
        {
            return Err(
                "confidence max_chars_per_second must be at least min_chars_per_second".into(),
            );
        }
        Ok(())
    }
}

/// Optional overrides for one model's confidence calibration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfidenceCalibrationOverride {
    /// Combined confidence score below which an utterance is flagged.
    pub threshold: Option<f64>,
    /// Mean word confidence below which low-confidence words are uncertain.
    pub low_word_confidence: Option<f64>,
    /// Language confidence below which the language is uncertain.
    pub low_language_confidence: Option<f64>,
    /// Maximum repeated-word fraction before repetition is flagged.
    pub max_repetition_ratio: Option<f64>,
    /// Minimum plausible non-whitespace characters per second.
    pub min_chars_per_second: Option<f64>,
    /// Maximum plausible non-whitespace characters per second.
    pub max_chars_per_second: Option<f64>,
    /// Whether the model's word confidence is calibrated and usable.
    pub word_confidence_available: Option<bool>,
}

impl ConfidenceCalibrationOverride {
    fn apply(&self, calibration: &mut ConfidenceCalibration) {
        if let Some(value) = self.threshold {
            calibration.threshold = value;
        }
        if let Some(value) = self.low_word_confidence {
            calibration.low_word_confidence = value;
        }
        if let Some(value) = self.low_language_confidence {
            calibration.low_language_confidence = value;
        }
        if let Some(value) = self.max_repetition_ratio {
            calibration.max_repetition_ratio = value;
        }
        if let Some(value) = self.min_chars_per_second {
            calibration.min_chars_per_second = value;
        }
        if let Some(value) = self.max_chars_per_second {
            calibration.max_chars_per_second = value;
        }
        if let Some(value) = self.word_confidence_available {
            calibration.word_confidence_available = value;
        }
    }
}

/// Per-model confidence calibration used for single-model review flags.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfidenceConfig {
    /// Default calibration for models without an entry.
    pub default: ConfidenceCalibration,
    /// Calibration overrides keyed by model name (case-insensitive).
    pub models: BTreeMap<String, ConfidenceCalibrationOverride>,
}

impl ConfidenceConfig {
    /// Checks the default and every override calibration.
    ///
    /// # Errors
    ///
    /// Returns a message naming the invalid model or field.
    pub fn validate(&self) -> Result<(), String> {
        self.default.validate()?;
        for (model, override_) in &self.models {
            let mut calibration = self.default.clone();
            override_.apply(&mut calibration);
            calibration
                .validate()
                .map_err(|error| format!("confidence.models.{model}: {error}"))?;
        }
        Ok(())
    }

    /// Returns the effective calibration for a model name.
    ///
    /// Word-confidence availability comes from model/backend capability metadata,
    /// not from the model name; this config only supplies thresholds and can
    /// conservatively disable confidence usage.
    #[must_use]
    pub fn calibration_for(&self, model: &str) -> ConfidenceCalibration {
        let mut calibration = self.default.clone();
        let key = model.trim().to_ascii_lowercase();
        let exact = self
            .models
            .iter()
            .find(|(candidate, _)| candidate.trim().eq_ignore_ascii_case(&key))
            .map(|(_, value)| value);
        let longest_substring = self
            .models
            .iter()
            .filter_map(|(candidate, value)| {
                let candidate = candidate.trim().to_ascii_lowercase();
                (!candidate.is_empty() && key.contains(&candidate))
                    .then_some((candidate.len(), value))
            })
            .max_by_key(|(length, _)| *length)
            .map(|(_, value)| value);
        if let Some(override_) = exact.or(longest_substring) {
            override_.apply(&mut calibration);
        }
        calibration
    }
}

/// Result of scoring one single-model utterance.
#[derive(Debug, Clone, PartialEq)]
pub struct SingleModelReview {
    /// Combined confidence score in `[0.0, 1.0]`, or `None` when no signal is known.
    pub confidence_score: Option<f64>,
    /// Reasons the utterance was flagged.
    pub reasons: Vec<FlagReason>,
    /// Whether the confidence score fell below the effective threshold.
    pub flagged: bool,
    /// Uncertain word spans with mean confidence as `margin`.
    pub spans: Vec<ContestedSpan>,
}

/// Scores a single-model utterance and returns review flags, reasons, and uncertain spans.
///
/// Missing word confidence is represented explicitly as unknown: when the backend
/// reports word confidence unavailable or every word lacks confidence, the result
/// has `confidence_score: None`, includes [`FlagReason::UnknownWordConfidence`],
/// and never synthesizes a numeric certain score. Unknown word confidence alone
/// does not flag the utterance; flags come from known signals (language
/// certainty, repetition, implausible text length, truncation warnings, or a
/// known confidence score below the threshold).
#[must_use]
pub fn score_single_model_utterance(
    utterance: &Utterance,
    model: &str,
    model_word_confidence: bool,
    warnings: &[String],
    config: &ConfidenceConfig,
    threshold_override: Option<f64>,
) -> SingleModelReview {
    let calibration = config.calibration_for(model);
    let threshold = threshold_override.unwrap_or(calibration.threshold);
    let words: Vec<&str> = utterance
        .words
        .iter()
        .map(|word| word.text.as_str())
        .collect();
    let word_confidence_available = model_word_confidence && calibration.word_confidence_available;
    let known_confidences: Vec<Option<f32>> = if word_confidence_available {
        utterance.words.iter().map(|word| word.confidence).collect()
    } else {
        vec![None; utterance.words.len()]
    };
    let word_values: Vec<f64> = known_confidences
        .iter()
        .filter_map(|value| value.map(|confidence| f64::from(confidence.clamp(0.0, 1.0))))
        .collect();
    let word_signal = (!word_values.is_empty())
        .then(|| word_values.iter().sum::<f64>() / word_values.len() as f64);
    let word_confidence_unknown = word_signal.is_none();

    let language_signal = utterance
        .language
        .as_ref()
        .and(utterance.language_confidence)
        .map(|confidence| confidence.clamp(0.0, 1.0));

    let (repeated_flags, repeated_ratio) = repeated_word_flags(&words);
    let repetition_score = (1.0 - repeated_ratio).clamp(0.0, 1.0);

    let duration_ms = utterance.end_ms.saturating_sub(utterance.start_ms);
    let chars = utterance
        .text
        .chars()
        .filter(|character| !character.is_whitespace())
        .count() as f64;
    let chars_per_second = if duration_ms == 0 {
        if chars == 0.0 { 0.0 } else { f64::INFINITY }
    } else {
        chars * 1000.0 / duration_ms as f64
    };
    let length_checked = duration_ms >= 500 || chars == 0.0;
    let length_score = if !length_checked || (duration_ms == 0 && chars == 0.0) {
        1.0
    } else if chars_per_second < calibration.min_chars_per_second {
        (chars_per_second / calibration.min_chars_per_second).clamp(0.0, 1.0)
    } else if chars_per_second > calibration.max_chars_per_second {
        (calibration.max_chars_per_second / chars_per_second).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let length_implausible = length_checked
        && !(calibration.min_chars_per_second..=calibration.max_chars_per_second)
            .contains(&chars_per_second);

    let low_words: Vec<bool> = known_confidences
        .iter()
        .map(|value| {
            value.is_some_and(|confidence| f64::from(confidence) < calibration.low_word_confidence)
        })
        .collect();
    let language_uncertain = utterance.language.is_none()
        || language_signal
            .is_none_or(|confidence| confidence < calibration.low_language_confidence);
    let repetition_flagged = repeated_ratio > calibration.max_repetition_ratio;
    let truncated = has_truncation_warning(warnings);

    let mut signal_scores = Vec::new();
    if let Some(score) = word_signal {
        signal_scores.push((FlagReason::LowWordConfidence, score));
    }
    if let Some(score) = language_signal {
        signal_scores.push((FlagReason::UncertainLanguage, score));
    }
    signal_scores.push((FlagReason::Repetition, repetition_score));
    signal_scores.push((FlagReason::ImplausibleTextLength, length_score));
    let combined = signal_scores
        .iter()
        .map(|(_, score)| *score)
        .fold(f64::INFINITY, f64::min);
    let confidence_score = if word_confidence_unknown {
        None
    } else {
        combined.is_finite().then_some(combined.clamp(0.0, 1.0))
    };
    let known_signal_flag =
        language_uncertain || repetition_flagged || length_implausible || truncated;
    let flagged = if word_confidence_unknown {
        known_signal_flag
    } else {
        confidence_score.is_none_or(|score| score < threshold) || truncated
    };

    let mut reasons = Vec::new();
    if word_confidence_unknown {
        reasons.push(FlagReason::UnknownWordConfidence);
    }
    if flagged {
        if !word_confidence_unknown
            && word_signal.is_none_or(|score| score < calibration.low_word_confidence)
            && !word_values.is_empty()
        {
            reasons.push(FlagReason::LowWordConfidence);
        }
        if language_uncertain {
            reasons.push(FlagReason::UncertainLanguage);
        }
        if repetition_flagged {
            reasons.push(FlagReason::Repetition);
        }
        if length_implausible {
            reasons.push(FlagReason::ImplausibleTextLength);
        }
        if truncated {
            reasons.push(FlagReason::TruncatedOutput);
        }
        if reasons.is_empty()
            && let Some((reason, _)) = signal_scores
                .iter()
                .min_by(|left, right| left.1.total_cmp(&right.1))
        {
            reasons.push(*reason);
        }
    }

    let mut uncertain = low_words.clone();
    for (index, repeated) in repeated_flags.iter().enumerate() {
        if *repeated && index < uncertain.len() {
            uncertain[index] = true;
        }
    }
    let margins: Vec<f64> = known_confidences
        .iter()
        .map(|value| value.map_or(0.0, |confidence| f64::from(confidence.clamp(0.0, 1.0))))
        .collect();
    let spans = uncertain_spans(&uncertain, &margins);

    SingleModelReview {
        confidence_score,
        reasons,
        flagged,
        spans,
    }
}

fn has_truncation_warning(warnings: &[String]) -> bool {
    warnings.iter().any(|warning| {
        let lowered = warning.to_ascii_lowercase();
        lowered.contains("truncat")
    })
}

fn repeated_word_flags(words: &[&str]) -> (Vec<bool>, f64) {
    let normalized: Vec<String> = words
        .iter()
        .map(|word| {
            word.chars()
                .filter(|character| character.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        })
        .collect();
    let mut repeated = vec![false; normalized.len()];
    for size in 1..=3 {
        let mut index = 0;
        while index + 2 * size <= normalized.len() {
            let matches = (0..size)
                .all(|offset| normalized[index + offset] == normalized[index + size + offset])
                && (0..size).all(|offset| !normalized[index + offset].is_empty());
            if matches {
                let mut end = index + 2 * size;
                while end + size <= normalized.len()
                    && (0..size)
                        .all(|offset| normalized[index + offset] == normalized[end + offset])
                {
                    end += size;
                }
                for flag in &mut repeated[index..end] {
                    *flag = true;
                }
                index = end;
            } else {
                index += 1;
            }
        }
    }
    let ratio = if normalized.is_empty() {
        0.0
    } else {
        repeated.iter().filter(|flag| **flag).count() as f64 / normalized.len() as f64
    };
    (repeated, ratio)
}

fn uncertain_spans(flags: &[bool], margins: &[f64]) -> Vec<ContestedSpan> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (index, flag) in flags.iter().enumerate() {
        if *flag {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(first) = start.take() {
            spans.push(make_span(first, index - 1, margins));
        }
    }
    if let Some(first) = start {
        spans.push(make_span(first, flags.len() - 1, margins));
    }
    spans
}

fn make_span(start: usize, end: usize, margins: &[f64]) -> ContestedSpan {
    let slice = &margins[start..=end];
    ContestedSpan {
        start_word_idx: start,
        end_word_idx: end,
        margin: slice.iter().sum::<f64>() / slice.len().max(1) as f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Approximate float equality for margin/wer assertions.
    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// Builds a transcript hypothesis from a model tag and transcript text.
    fn hyp(model: &str, text: &str) -> TranscriptHypothesis {
        TranscriptHypothesis::new(model, text, 0.9)
    }

    /// Extracts the WER from a `TwoWay` score, panicking on `ThreeWay`.
    fn wer_of(score: QaScore) -> f64 {
        match score {
            QaScore::TwoWay { wer } => wer,
            QaScore::ThreeWay { .. } => panic!("expected TwoWay score"),
        }
    }

    fn three_way_from_margins(margins: Vec<f64>) -> QaScore {
        compute_three_way_from_margins(&margins)
    }

    // ---- TWO-WAY WER ----

    #[test]
    fn two_way_identical_zero_wer() {
        let score = compute_agreement_score(
            &[hyp("a", "the cat sat"), hyp("b", "the cat sat")],
            ReconciliationType::TwoWay,
        );
        assert!(approx(wer_of(score), 0.0));
    }

    #[test]
    fn two_way_one_substitution_half_wer() {
        let score = compute_agreement_score(
            &[hyp("a", "the cat"), hyp("b", "a cat")],
            ReconciliationType::TwoWay,
        );
        assert!(approx(wer_of(score), 0.5));
    }

    #[test]
    fn two_way_empty_reference_nonempty_hypothesis_full_wer() {
        let score = compute_agreement_score(
            &[hyp("a", ""), hyp("b", "hello world")],
            ReconciliationType::TwoWay,
        );
        assert!(approx(wer_of(score), 1.0));
    }

    #[test]
    fn two_way_both_empty_zero_wer() {
        let score =
            compute_agreement_score(&[hyp("a", ""), hyp("b", "")], ReconciliationType::TwoWay);
        assert!(approx(wer_of(score), 0.0));
    }

    #[test]
    fn two_way_all_substitutions_full_wer() {
        let score = compute_agreement_score(
            &[hyp("a", "the cat sat"), hyp("b", "a dog ran")],
            ReconciliationType::TwoWay,
        );
        assert!(approx(wer_of(score), 1.0));
    }

    // ---- THREE-WAY MARGINS ----

    #[test]
    fn three_way_all_high_margins_no_spans() {
        let score = three_way_from_margins(vec![1.0, 1.0, 1.0, 1.0]);
        match score {
            QaScore::ThreeWay {
                mean_vote_margin,
                contested_spans,
            } => {
                assert!(approx(mean_vote_margin, 1.0));
                assert!(contested_spans.is_empty());
            }
            QaScore::TwoWay { .. } => panic!("expected ThreeWay score"),
        }
    }

    #[test]
    fn three_way_two_contested_spans() {
        let score = three_way_from_margins(vec![0.5, 0.5, 0.9, 0.9, 0.4, 0.3]);
        match score {
            QaScore::ThreeWay {
                mean_vote_margin,
                contested_spans,
            } => {
                assert!(approx(mean_vote_margin, 0.583_333_333));
                assert_eq!(
                    contested_spans,
                    vec![
                        ContestedSpan {
                            start_word_idx: 0,
                            end_word_idx: 1,
                            margin: 0.5,
                        },
                        ContestedSpan {
                            start_word_idx: 4,
                            end_word_idx: 5,
                            margin: 0.35,
                        },
                    ]
                );
            }
            QaScore::TwoWay { .. } => panic!("expected ThreeWay score"),
        }
    }

    #[test]
    fn three_way_single_word_span_discarded() {
        let score = three_way_from_margins(vec![0.9, 0.4, 0.9]);
        match score {
            QaScore::ThreeWay {
                mean_vote_margin,
                contested_spans,
            } => {
                assert!(approx(mean_vote_margin, 0.733_333_333));
                assert!(contested_spans.is_empty());
            }
            QaScore::TwoWay { .. } => panic!("expected ThreeWay score"),
        }
    }

    #[test]
    fn three_way_single_long_span() {
        let score = three_way_from_margins(vec![0.3, 0.3, 0.3, 0.3]);
        match score {
            QaScore::ThreeWay {
                mean_vote_margin,
                contested_spans,
            } => {
                assert!(approx(mean_vote_margin, 0.3));
                assert_eq!(
                    contested_spans,
                    vec![ContestedSpan {
                        start_word_idx: 0,
                        end_word_idx: 3,
                        margin: 0.3,
                    }]
                );
            }
            QaScore::TwoWay { .. } => panic!("expected ThreeWay score"),
        }
    }

    // ---- QUALITY MAPPING ----

    #[test]
    fn quality_two_way_inverts_wer() {
        assert!(approx(QaScore::TwoWay { wer: 0.3 }.quality(), 0.7));
    }

    #[test]
    fn quality_two_way_clamped_at_zero() {
        assert_eq!(QaScore::TwoWay { wer: 1.5 }.quality(), 0.0);
    }

    // ---- FLAGGING ----

    #[test]
    fn two_way_wer_above_threshold_flagged() {
        let score = QaScore::TwoWay { wer: 0.4 };
        assert!(should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
    }

    #[test]
    fn two_way_wer_below_threshold_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.1 };
        assert!(!should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
    }

    #[test]
    fn two_way_wer_at_threshold_boundary_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.3 };
        assert!(!should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
    }

    #[test]
    fn two_way_perfect_agreement_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.0 };
        assert!(!should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
        assert!(!should_flag(&score, 0.99));
    }

    #[test]
    fn three_way_margin_below_threshold_flagged() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.5,
            contested_spans: vec![],
        };
        assert!(should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
    }

    #[test]
    fn three_way_margin_above_threshold_not_flagged() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.85,
            contested_spans: vec![],
        };
        assert!(!should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
    }

    #[test]
    fn three_way_margin_at_threshold_not_flagged() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.7,
            contested_spans: vec![],
        };
        assert!(!should_flag(&score, DEFAULT_QA_FLAG_THRESHOLD));
    }

    #[test]
    fn custom_threshold_less_aggressive() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.6,
            contested_spans: vec![],
        };
        assert!(!should_flag(&score, 0.5));
    }

    #[test]
    fn custom_threshold_more_aggressive() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.8,
            contested_spans: vec![],
        };
        assert!(should_flag(&score, 0.9));
    }

    #[test]
    fn two_way_custom_threshold_permissive() {
        let score = QaScore::TwoWay { wer: 0.5 };
        assert!(!should_flag(&score, 0.3));
    }

    #[test]
    fn two_way_custom_threshold_strict() {
        let score = QaScore::TwoWay { wer: 0.1 };
        assert!(should_flag(&score, 0.95));
    }
    #[test]
    fn single_model_low_word_confidence_flags_with_reason_and_spans() {
        let utterance = review_utterance(
            "hello brave world",
            0,
            2_000,
            Some("en"),
            Some(1.0),
            Some(0.9),
            &[0.95, 0.2, 0.2],
        );
        let review = score_single_model_utterance(
            &utterance,
            "qwen3-asr",
            true,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(review.flagged);
        assert!(review.confidence_score.unwrap() < DEFAULT_LOW_WORD_CONFIDENCE);
        assert_eq!(review.reasons, vec![FlagReason::LowWordConfidence]);
        assert_eq!(review.spans.len(), 1);
        assert_eq!(review.spans[0].start_word_idx, 1);
        assert_eq!(review.spans[0].end_word_idx, 2);
    }

    #[test]
    fn missing_word_confidence_is_unknown_without_flagging_clean_utterance() {
        let utterance = review_utterance("hello world", 0, 1_000, Some("en"), Some(1.0), None, &[]);
        let review = score_single_model_utterance(
            &utterance,
            "qwen3-asr",
            true,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(!review.flagged);
        assert_eq!(review.confidence_score, None);
        assert_eq!(review.reasons, vec![FlagReason::UnknownWordConfidence]);
        assert!(!review.reasons.contains(&FlagReason::LowWordConfidence));

        let low_language =
            review_utterance("hello world", 0, 1_000, Some("en"), Some(0.2), None, &[]);
        let review = score_single_model_utterance(
            &low_language,
            "qwen3-asr",
            true,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert_eq!(review.confidence_score, None);
        assert!(review.flagged);
        assert_eq!(
            review.reasons,
            vec![
                FlagReason::UnknownWordConfidence,
                FlagReason::UncertainLanguage
            ]
        );
    }

    #[test]
    fn missing_word_confidence_flags_from_heavy_repetition() {
        let clean = review_utterance("hello world", 0, 1_000, Some("en"), Some(1.0), None, &[]);
        let clean = score_single_model_utterance(
            &clean,
            "whisper-large-v3",
            false,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(!clean.flagged);
        assert_eq!(clean.confidence_score, None);
        assert!(clean.reasons.contains(&FlagReason::UnknownWordConfidence));

        let repeated = review_utterance(
            "thank you thank you thank you",
            0,
            3_000,
            Some("en"),
            Some(1.0),
            Some(1.0),
            &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        );
        let repeated = score_single_model_utterance(
            &repeated,
            "whisper-large-v3",
            false,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(repeated.flagged);
        assert_eq!(repeated.confidence_score, None);
        assert!(
            repeated
                .reasons
                .contains(&FlagReason::UnknownWordConfidence)
        );
        assert!(repeated.reasons.contains(&FlagReason::Repetition));
    }

    #[test]
    fn word_confidence_capability_not_model_name_controls_confidence() {
        let utterance = review_utterance(
            "hello world",
            0,
            1_000,
            Some("en"),
            Some(1.0),
            Some(0.9),
            &[0.1, 0.1],
        );
        let config = ConfidenceConfig::default();
        let unavailable =
            score_single_model_utterance(&utterance, "whisper-large-v3", false, &[], &config, None);
        assert_eq!(unavailable.confidence_score, None);
        assert!(!unavailable.flagged);
        assert_eq!(unavailable.reasons, vec![FlagReason::UnknownWordConfidence]);
        assert!(unavailable.spans.is_empty());

        let available =
            score_single_model_utterance(&utterance, "qwen3-asr", true, &[], &config, None);
        assert!(available.flagged);
        assert_eq!(available.reasons, vec![FlagReason::LowWordConfidence]);
        assert!(!available.spans.is_empty());

        let same_name =
            score_single_model_utterance(&utterance, "whisper-large-v3", true, &[], &config, None);
        assert_eq!(same_name, available);
    }

    #[test]
    fn truncation_warning_flags_without_numeric_confidence() {
        let utterance = review_utterance("hello world", 0, 1_000, Some("en"), Some(1.0), None, &[]);
        let review = score_single_model_utterance(
            &utterance,
            "qwen3-asr",
            true,
            &["primary ASR output truncated at max_tokens".into()],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(review.flagged);
        assert_eq!(review.confidence_score, None);
        assert_eq!(
            review.reasons,
            vec![
                FlagReason::UnknownWordConfidence,
                FlagReason::TruncatedOutput
            ]
        );
    }

    #[test]
    fn repeated_text_flags_repetition() {
        let utterance = review_utterance(
            "thank you thank you thank you",
            0,
            3_000,
            Some("en"),
            Some(1.0),
            Some(0.95),
            &[0.95, 0.95, 0.95, 0.95, 0.95, 0.95],
        );
        let review = score_single_model_utterance(
            &utterance,
            "qwen3-asr",
            true,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(review.flagged);
        assert!(review.reasons.contains(&FlagReason::Repetition));
        assert!(!review.spans.is_empty());
    }

    #[test]
    fn implausible_text_length_flags() {
        let utterance = review_utterance(
            "word",
            0,
            20_000,
            Some("en"),
            Some(1.0),
            Some(0.95),
            &[0.95],
        );
        let review = score_single_model_utterance(
            &utterance,
            "qwen3-asr",
            true,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(review.flagged);
        assert!(review.reasons.contains(&FlagReason::ImplausibleTextLength));
    }

    #[test]
    fn per_model_calibration_and_threshold_override_apply() {
        let utterance = review_utterance(
            "hello world",
            0,
            1_000,
            Some("en"),
            Some(0.55),
            Some(0.55),
            &[0.55, 0.55],
        );
        let mut config = ConfidenceConfig::default();
        config.models.insert(
            "qwen3-asr".into(),
            ConfidenceCalibrationOverride {
                threshold: Some(0.5),
                ..Default::default()
            },
        );
        let lenient_model =
            score_single_model_utterance(&utterance, "qwen3-asr", true, &[], &config, None);
        assert!(!lenient_model.flagged);
        assert!(lenient_model.reasons.is_empty());

        let default_model = score_single_model_utterance(
            &utterance,
            "qwen3-asr",
            true,
            &[],
            &ConfidenceConfig::default(),
            None,
        );
        assert!(default_model.flagged);
        assert_eq!(
            default_model.reasons,
            vec![FlagReason::LowWordConfidence, FlagReason::UncertainLanguage]
        );
        let overridden =
            score_single_model_utterance(&utterance, "qwen3-asr", true, &[], &config, Some(0.8));
        assert!(overridden.flagged);
        let permissive =
            score_single_model_utterance(&utterance, "qwen3-asr", true, &[], &config, Some(0.5));
        assert!(!permissive.flagged);
        assert!(permissive.reasons.is_empty());
    }

    #[test]
    fn calibration_lookup_is_case_insensitive_and_prefers_longest_match() {
        let mut config = ConfidenceConfig::default();
        config.models.insert(
            "QWEN".into(),
            ConfidenceCalibrationOverride {
                threshold: Some(0.4),
                ..Default::default()
            },
        );
        config.models.insert(
            "Qwen3-ASR".into(),
            ConfidenceCalibrationOverride {
                threshold: Some(0.6),
                ..Default::default()
            },
        );
        assert!((config.calibration_for("qwen3-asr").threshold - 0.6).abs() < 1e-9);
        assert!((config.calibration_for("QWEN3-ASR-v2").threshold - 0.6).abs() < 1e-9);
        assert!((config.calibration_for("qwen").threshold - 0.4).abs() < 1e-9);
        let mut reversed = ConfidenceConfig::default();
        reversed.models.insert(
            "Qwen3-ASR".into(),
            ConfidenceCalibrationOverride {
                threshold: Some(0.6),
                ..Default::default()
            },
        );
        reversed.models.insert(
            "QWEN".into(),
            ConfidenceCalibrationOverride {
                threshold: Some(0.4),
                ..Default::default()
            },
        );
        assert!((reversed.calibration_for("qwen3-asr").threshold - 0.6).abs() < 1e-9);
    }

    #[test]
    fn calibration_validation_rejects_out_of_range_values() {
        let high_threshold = ConfidenceCalibration {
            threshold: 1.1,
            ..Default::default()
        };
        assert!(high_threshold.validate().is_err());
        let zero_minimum = ConfidenceCalibration {
            min_chars_per_second: 0.0,
            ..Default::default()
        };
        assert!(zero_minimum.validate().is_err());
        let inverted_length = ConfidenceCalibration {
            min_chars_per_second: 2.0,
            max_chars_per_second: 1.0,
            ..Default::default()
        };
        assert!(inverted_length.validate().is_err());
    }

    fn review_utterance(
        text: &str,
        start_ms: u64,
        end_ms: u64,
        language: Option<&str>,
        language_confidence: Option<f64>,
        confidence: Option<f32>,
        word_confidences: &[f32],
    ) -> Utterance {
        let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        let words = if word_confidences.is_empty() {
            words
                .iter()
                .map(|word| (word.clone(), confidence))
                .collect::<Vec<_>>()
        } else {
            words
                .iter()
                .zip(word_confidences)
                .map(|(word, value)| (word.clone(), Some(*value)))
                .collect()
        };
        Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: text.to_owned(),
            speaker: None,
            words: words
                .into_iter()
                .enumerate()
                .map(|(index, (word, confidence))| sap_domain::Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: start_ms + index as u64 * 100,
                    end_ms: start_ms + (index as u64 + 1) * 100,
                    text: word,
                    confidence,
                    estimated: false,
                })
                .collect(),
            agreement_score: None,
            confidence_score: None,
            flagged_for_review: false,
            flag_reasons: Vec::new(),
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            language: language.map(str::to_owned),
            language_confidence,
            language_source: language.map(|_| sap_domain::LanguageSource::Detected),
            echo: None,
        }
    }
}
