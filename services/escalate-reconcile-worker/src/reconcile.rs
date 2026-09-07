//! Confidence-based reconciliation between primary and secondary transcripts.

use sap_core::qa::{
    QaScore, ReconciliationType, TranscriptHypothesis, compute_agreement_score,
    compute_three_way_from_margins,
};
use sap_core::rover::{RoverResult, rover_align, rover_vote};
use sap_core::types::{ContestedSpan, Hypothesis, Segment};
use sap_model::asr_secondary::SecondaryTranscriptResult;
use sap_model::asr_tertiary::{TertiaryToken, TertiaryTranscriptResult};

use crate::qa::{contested_span_to_api, should_flag};

/// A single word and its confidence, used to feed ROVER hypotheses.
#[derive(Debug, Clone)]
pub struct WordToken {
    pub text: String,
    pub confidence: f64,
}

/// Reconcile a primary segment with a secondary transcription.
///
/// Builds the primary and secondary [`Hypothesis`] entries, records them on the
/// returned segment, and marks it `escalated`. The secondary transcription wins
/// only when its confidence is strictly higher; ties keep the primary text.
///
/// QA scoring: the 2-way word error rate between the two hypotheses is computed
/// and stored as the segment's `agreement_score` (quality = 1.0 - WER). The
/// segment is flagged for review when quality falls below `qa_flag_threshold`.
#[must_use]
pub fn reconcile_confidence_select(
    segment: &Segment,
    secondary: &SecondaryTranscriptResult,
    qa_flag_threshold: f64,
) -> Segment {
    let primary = Hypothesis {
        model: "asr-primary".into(),
        text: segment.text.clone(),
        confidence: segment.confidence,
    };
    let secondary_hypothesis = Hypothesis {
        model: "asr-secondary".into(),
        text: secondary.text.clone(),
        confidence: secondary.confidence,
    };

    let score = compute_agreement_score(
        &[
            TranscriptHypothesis::new("asr-primary", &segment.text, segment.confidence),
            TranscriptHypothesis::new("asr-secondary", &secondary.text, secondary.confidence),
        ],
        ReconciliationType::TwoWay,
    );

    let mut out = segment.clone();
    out.escalated = true;
    out.hypotheses = Some(vec![primary, secondary_hypothesis]);
    out.agreement_score = Some(score.quality());
    out.flagged_for_review = should_flag(&score, qa_flag_threshold);

    if secondary.confidence > segment.confidence {
        out.text = secondary.text.clone();
        out.confidence = secondary.confidence;
    }
    out
}

/// Reconcile three transcripts (primary, secondary, tertiary) via ROVER voting.
///
/// Tokenizes each transcript into words with per-word confidences, aligns them
/// into a Word Confusion Network, and votes to produce a merged transcript.
/// The returned segment records all three hypotheses, an agreement score equal
/// to the mean vote margin, contested spans for low-margin word runs, and a
/// review flag when agreement is below `qa_flag_threshold`.
#[must_use]
pub fn reconcile_rover(
    segment: &Segment,
    secondary: &SecondaryTranscriptResult,
    tertiary: &TertiaryTranscriptResult,
    qa_flag_threshold: f64,
) -> Segment {
    let (primary_words, primary_confs) = tokenize_to_words(
        &segment.text,
        &[WordToken {
            text: segment.text.clone(),
            confidence: segment.confidence,
        }],
    );
    let (secondary_words, secondary_confs) = tokenize_to_words(
        &secondary.text,
        &[WordToken {
            text: secondary.text.clone(),
            confidence: secondary.confidence,
        }],
    );
    let tertiary_tokens: Vec<WordToken> = tertiary
        .tokens
        .iter()
        .map(|t| WordToken {
            text: t.text.clone(),
            confidence: t.confidence,
        })
        .collect();
    let (tertiary_words, tertiary_confs) = tokenize_to_words(&tertiary.text, &tertiary_tokens);

    let hypotheses: [&[String]; 3] = [&primary_words, &secondary_words, &tertiary_words];
    let confidences: [&[f64]; 3] = [&primary_confs, &secondary_confs, &tertiary_confs];
    let columns = rover_align(&hypotheses, &confidences);
    let result = rover_vote(&columns);

    build_merged_segment(segment, &result, secondary, tertiary, qa_flag_threshold)
}

/// Reconcile a primary segment with a tertiary transcription.
///
/// The tertiary transcription wins only when its mean token confidence is
/// strictly higher than the primary confidence; ties keep the primary text.
///
/// QA scoring: the 2-way word error rate between the two hypotheses is computed
/// and stored as the segment's `agreement_score` (quality = 1.0 - WER).
#[must_use]
pub fn reconcile_confidence_select_with_tertiary(
    segment: &Segment,
    tertiary: &TertiaryTranscriptResult,
    qa_flag_threshold: f64,
) -> Segment {
    let primary = Hypothesis {
        model: "asr-primary".into(),
        text: segment.text.clone(),
        confidence: segment.confidence,
    };
    let tertiary_conf = mean_token_confidence(&tertiary.tokens);
    let tertiary_hypothesis = Hypothesis {
        model: "asr-tertiary".into(),
        text: tertiary.text.clone(),
        confidence: tertiary_conf,
    };

    let score = compute_agreement_score(
        &[
            TranscriptHypothesis::new("asr-primary", &segment.text, segment.confidence),
            TranscriptHypothesis::new("asr-tertiary", &tertiary.text, tertiary_conf),
        ],
        ReconciliationType::TwoWay,
    );

    let mut out = segment.clone();
    out.escalated = true;
    out.escalation_failed = false;
    out.hypotheses = Some(vec![primary, tertiary_hypothesis]);
    out.agreement_score = Some(score.quality());
    out.flagged_for_review = should_flag(&score, qa_flag_threshold);

    if tertiary_conf > segment.confidence {
        out.text = tertiary.text.clone();
        out.confidence = tertiary_conf;
    }
    out
}

#[must_use]
fn build_merged_segment(
    segment: &Segment,
    rover_result: &RoverResult,
    secondary: &SecondaryTranscriptResult,
    tertiary: &TertiaryTranscriptResult,
    qa_flag_threshold: f64,
) -> Segment {
    let margins: Vec<f64> = rover_result.words.iter().map(|w| w.vote_margin).collect();
    let score = compute_three_way_from_margins(&margins);
    let mean_margin = score.quality();

    let words: Vec<String> = rover_result.words.iter().map(|w| w.word.clone()).collect();
    let contested_spans: Vec<ContestedSpan> = match &score {
        QaScore::ThreeWay {
            contested_spans, ..
        } => contested_spans
            .iter()
            .map(|span| contested_span_to_api(span, &words))
            .collect(),
        QaScore::TwoWay { .. } => Vec::new(),
    };

    let mut out = segment.clone();
    out.text = rover_result.text.clone();
    out.confidence = mean_margin;
    out.escalated = true;
    out.escalation_failed = false;
    out.agreement_score = Some(mean_margin);
    out.flagged_for_review = should_flag(&score, qa_flag_threshold);
    out.contested_spans = Some(contested_spans);
    out.hypotheses = Some(vec![
        Hypothesis {
            model: "asr-primary".into(),
            text: segment.text.clone(),
            confidence: segment.confidence,
        },
        Hypothesis {
            model: "asr-secondary".into(),
            text: secondary.text.clone(),
            confidence: secondary.confidence,
        },
        Hypothesis {
            model: "asr-tertiary".into(),
            text: tertiary.text.clone(),
            confidence: mean_token_confidence(&tertiary.tokens),
        },
    ]);
    out
}

#[must_use]
fn tokenize_to_words(text: &str, tokens: &[WordToken]) -> (Vec<String>, Vec<f64>) {
    if tokens.is_empty() {
        let words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
        let confidences = vec![1.0; words.len()];
        (words, confidences)
    } else {
        let mut words = Vec::new();
        let mut confidences = Vec::new();
        for token in tokens {
            for word in token.text.split_whitespace() {
                words.push(word.to_string());
                confidences.push(token.confidence);
            }
        }
        (words, confidences)
    }
}

#[must_use]
fn mean_token_confidence(tokens: &[TertiaryToken]) -> f64 {
    if tokens.is_empty() {
        0.0
    } else {
        tokens.iter().map(|t| t.confidence).sum::<f64>() / tokens.len() as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_core::rover::RoverWord;
    use sap_core::types::SpeakerCluster;

    fn segment(confidence: f64, text: &str) -> Segment {
        Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: text.into(),
            confidence,
            snr: None,
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        }
    }

    fn secondary(confidence: f64, text: &str) -> SecondaryTranscriptResult {
        SecondaryTranscriptResult {
            text: text.into(),
            confidence,
            language: "en".into(),
        }
    }

    fn tertiary(text: &str, tokens: Vec<TertiaryToken>) -> TertiaryTranscriptResult {
        TertiaryTranscriptResult {
            text: text.into(),
            tokens,
            language: "en".into(),
        }
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < f64::EPSILON
    }

    #[test]
    fn primary_wins_when_higher_confidence() {
        let seg = segment(0.9, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.7, "secondary text"), 0.7);
        assert_eq!(out.text, "primary text");
        assert!(approx(out.confidence, 0.9));
    }

    #[test]
    fn secondary_wins_when_higher_confidence() {
        let seg = segment(0.6, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.85, "secondary text"), 0.7);
        assert_eq!(out.text, "secondary text");
        assert!(approx(out.confidence, 0.85));
    }

    #[test]
    fn tie_keeps_primary() {
        let seg = segment(0.8, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.8, "secondary text"), 0.7);
        assert_eq!(out.text, "primary text");
        assert!(approx(out.confidence, 0.8));
    }

    #[test]
    fn hypotheses_populated_with_two_entries() {
        let seg = segment(0.6, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.7, "secondary text"), 0.7);
        let hypotheses = out.hypotheses.expect("hypotheses set");
        assert_eq!(hypotheses.len(), 2);
        assert_eq!(hypotheses[0].model, "asr-primary");
        assert_eq!(hypotheses[1].model, "asr-secondary");
    }

    #[test]
    fn escalated_is_set() {
        let seg = segment(0.6, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.7, "secondary text"), 0.7);
        assert!(out.escalated);
    }

    fn tertiary_tokens(pairs: &[(&str, f64)]) -> Vec<TertiaryToken> {
        pairs
            .iter()
            .enumerate()
            .map(|(i, (text, confidence))| TertiaryToken {
                text: (*text).into(),
                confidence: *confidence,
                start: i as f64 * 0.5,
                end: (i as f64 * 0.5) + 0.5,
            })
            .collect()
    }

    #[test]
    fn test_reconcile_rover_unanimous() {
        let seg = segment(0.9, "hello world");
        let out = reconcile_rover(
            &seg,
            &secondary(0.8, "hello world"),
            &tertiary(
                "hello world",
                tertiary_tokens(&[("hello", 0.95), ("world", 0.9)]),
            ),
            0.7,
        );
        assert_eq!(out.text, "hello world");
        assert_eq!(out.hypotheses.as_ref().expect("hypotheses").len(), 3);
        assert!(out.escalated);
    }

    #[test]
    fn test_reconcile_rover_with_substitution() {
        let seg = segment(0.9, "hello world");
        let out = reconcile_rover(
            &seg,
            &secondary(0.8, "hello world"),
            &tertiary(
                "helo world",
                tertiary_tokens(&[("helo", 0.9), ("world", 0.9)]),
            ),
            0.7,
        );
        assert_eq!(out.text, "hello world");
    }

    #[test]
    fn test_reconcile_rover_hypotheses_stored() {
        let seg = segment(0.9, "hello world");
        let out = reconcile_rover(
            &seg,
            &secondary(0.8, "hello world"),
            &tertiary(
                "hello world",
                tertiary_tokens(&[("hello", 0.95), ("world", 0.9)]),
            ),
            0.7,
        );
        let hyps = out.hypotheses.expect("hypotheses set");
        assert_eq!(hyps.len(), 3);
        assert_eq!(hyps[0].model, "asr-primary");
        assert_eq!(hyps[0].text, "hello world");
        assert_eq!(hyps[1].model, "asr-secondary");
        assert_eq!(hyps[1].text, "hello world");
        assert_eq!(hyps[2].model, "asr-tertiary");
        assert_eq!(hyps[2].text, "hello world");
    }

    #[test]
    fn test_reconcile_rover_vote_margins() {
        let seg = segment(0.9, "hello world");
        let out = reconcile_rover(
            &seg,
            &secondary(0.8, "hello world"),
            &tertiary(
                "hello world",
                tertiary_tokens(&[("hello", 0.95), ("world", 0.9)]),
            ),
            0.7,
        );
        let score = out.agreement_score.expect("agreement_score set");
        assert!(score > 0.0 && score <= 1.0);
        assert!(approx(out.confidence, score));
    }

    #[test]
    fn test_tokenize_to_words_single() {
        let (words, confs) = tokenize_to_words(
            "hi",
            &[WordToken {
                text: "hi".into(),
                confidence: 0.9,
            }],
        );
        assert_eq!(words, vec!["hi".to_string()]);
        assert_eq!(confs, vec![0.9]);
    }

    #[test]
    fn test_tokenize_to_words_multi_word_token() {
        let (words, confs) = tokenize_to_words(
            "hello world",
            &[WordToken {
                text: "hello world".into(),
                confidence: 0.8,
            }],
        );
        assert_eq!(words, vec!["hello".to_string(), "world".to_string()]);
        assert_eq!(confs, vec![0.8, 0.8]);
    }

    #[test]
    fn test_build_merged_segment_confidence() {
        let seg = segment(0.5, "orig");
        let rover = RoverResult {
            text: "a b".into(),
            words: vec![
                RoverWord {
                    word: "a".into(),
                    vote_margin: 0.9,
                },
                RoverWord {
                    word: "b".into(),
                    vote_margin: 0.7,
                },
            ],
        };
        let out = build_merged_segment(
            &seg,
            &rover,
            &secondary(0.8, "a b"),
            &tertiary("a b", vec![]),
            0.7,
        );
        assert!(approx(out.confidence, 0.8));
        let score = out.agreement_score.expect("agreement_score set");
        assert!(approx(score, 0.8));
    }

    #[test]
    fn test_build_merged_segment_review_flag() {
        let seg = segment(0.5, "orig");
        let low = RoverResult {
            text: "a b".into(),
            words: vec![
                RoverWord {
                    word: "a".into(),
                    vote_margin: 0.5,
                },
                RoverWord {
                    word: "b".into(),
                    vote_margin: 0.5,
                },
            ],
        };
        let out_low = build_merged_segment(
            &seg,
            &low,
            &secondary(0.5, "a b"),
            &tertiary("a b", vec![]),
            0.7,
        );
        assert!(out_low.flagged_for_review);

        let high = RoverResult {
            text: "a b".into(),
            words: vec![
                RoverWord {
                    word: "a".into(),
                    vote_margin: 0.9,
                },
                RoverWord {
                    word: "b".into(),
                    vote_margin: 0.9,
                },
            ],
        };
        let out_high = build_merged_segment(
            &seg,
            &high,
            &secondary(0.9, "a b"),
            &tertiary("a b", vec![]),
            0.7,
        );
        assert!(!out_high.flagged_for_review);
    }

    #[test]
    fn confidence_select_sets_wer_agreement_score() {
        let seg = segment(0.9, "the cat");
        let out = reconcile_confidence_select(&seg, &secondary(0.8, "a cat"), 0.7);
        let score = out.agreement_score.expect("agreement_score set");
        assert!(approx(score, 0.5));
        assert!(out.flagged_for_review);
        assert!(out.contested_spans.is_none());
    }

    #[test]
    fn rover_sets_contested_spans_for_low_margin() {
        let seg = segment(0.9, "a b c d");
        let rover = RoverResult {
            text: "a b c d".into(),
            words: vec![
                RoverWord {
                    word: "a".into(),
                    vote_margin: 0.9,
                },
                RoverWord {
                    word: "b".into(),
                    vote_margin: 0.5,
                },
                RoverWord {
                    word: "c".into(),
                    vote_margin: 0.5,
                },
                RoverWord {
                    word: "d".into(),
                    vote_margin: 0.9,
                },
            ],
        };
        let out = build_merged_segment(
            &seg,
            &rover,
            &secondary(0.8, "a b c d"),
            &tertiary("a b c d", vec![]),
            0.7,
        );
        let spans = out.contested_spans.expect("contested_spans set");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start_word, 1);
        assert_eq!(spans[0].end_word, 2);
        assert_eq!(spans[0].text, "b c");
        assert!(approx(spans[0].margin, 0.5));
    }
}
