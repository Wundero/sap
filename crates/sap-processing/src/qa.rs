//! Agreement scoring and review flagging for ASR consensus output.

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
}
