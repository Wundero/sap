//! QA flagging helpers for the escalate-reconcile worker.

use sap_core::qa::{ContestedSpan as CoreContestedSpan, QaScore};
use sap_core::types::ContestedSpan;

/// Default QA flag threshold. Segments scoring below this are flagged for human review.
pub const DEFAULT_QA_FLAG_THRESHOLD: f64 = 0.7;

/// Decide whether a segment should be flagged for human review.
///
/// # Threshold semantics
///
/// | Score type | Threshold meaning | Flag condition |
/// |---|---|---|
/// | `TwoWay` (WER) | quality = 1.0 - WER | WER > (1.0 - threshold) |
/// | `ThreeWay` (margin) | quality = mean_vote_margin | margin < threshold |
///
/// A `qa_flag_threshold` of `0.7` flags a 2-way segment when WER exceeds
/// `0.3`, and a 3-way segment when mean vote margin drops below `0.7`.
#[must_use]
pub fn should_flag(score: &QaScore, threshold: f64) -> bool {
    match score {
        QaScore::TwoWay { wer } => {
            let quality = 1.0 - wer;
            quality < threshold
        }
        QaScore::ThreeWay {
            mean_vote_margin, ..
        } => *mean_vote_margin < threshold,
    }
}

/// Convert a core [`CoreContestedSpan`] (indices only) to an API
/// [`ContestedSpan`] (includes the actual word text).
///
/// # Panics
///
/// Panics if `span.end_word_idx` is out of bounds for `words` (programming
/// error: core spans are always derived from the same word list).
#[must_use]
pub fn contested_span_to_api(span: &CoreContestedSpan, words: &[String]) -> ContestedSpan {
    let text_words: Vec<&str> = words[span.start_word_idx..=span.end_word_idx]
        .iter()
        .map(String::as_str)
        .collect();
    ContestedSpan {
        start_word: span.start_word_idx,
        end_word: span.end_word_idx,
        text: text_words.join(" "),
        margin: span.margin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── 2-way flagging ───

    #[test]
    fn two_way_wer_above_threshold_flagged() {
        let score = QaScore::TwoWay { wer: 0.4 };
        assert!(should_flag(&score, 0.7));
    }

    #[test]
    fn two_way_wer_below_threshold_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.1 };
        assert!(!should_flag(&score, 0.7));
    }

    #[test]
    fn two_way_wer_at_threshold_boundary_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.3 };
        assert!(!should_flag(&score, 0.7));
    }

    #[test]
    fn two_way_perfect_agreement_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.0 };
        assert!(!should_flag(&score, 0.7));
        assert!(!should_flag(&score, 0.99));
    }

    // ─── 3-way flagging ───

    #[test]
    fn three_way_margin_below_threshold_flagged() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.5,
            contested_spans: vec![],
        };
        assert!(should_flag(&score, 0.7));
    }

    #[test]
    fn three_way_margin_above_threshold_not_flagged() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.85,
            contested_spans: vec![],
        };
        assert!(!should_flag(&score, 0.7));
    }

    #[test]
    fn three_way_margin_at_threshold_not_flagged() {
        let score = QaScore::ThreeWay {
            mean_vote_margin: 0.7,
            contested_spans: vec![],
        };
        assert!(!should_flag(&score, 0.7));
    }

    // ─── custom thresholds ───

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

    // ─── span conversion ───

    #[test]
    fn contested_span_to_api_extracts_correct_text() {
        let core_span = CoreContestedSpan {
            start_word_idx: 1,
            end_word_idx: 2,
            margin: 0.35,
        };
        let words = vec!["hello".into(), "world".into(), "today".into()];
        let api_span = contested_span_to_api(&core_span, &words);
        assert_eq!(api_span.text, "world today");
        assert_eq!(api_span.margin, 0.35);
        assert_eq!(api_span.start_word, 1);
        assert_eq!(api_span.end_word, 2);
    }
}
