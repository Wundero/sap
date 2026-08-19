//! Confidence-based reconciliation between primary and secondary transcripts.

use sap_core::types::{Hypothesis, Segment};
use sap_model::asr_secondary::SecondaryTranscriptResult;

/// Reconcile a primary segment with a secondary transcription.
///
/// Builds the primary and secondary [`Hypothesis`] entries, records them on the
/// returned segment, and marks it `escalated`. The secondary transcription wins
/// only when its confidence is strictly higher; ties keep the primary text.
#[must_use]
pub fn reconcile_confidence_select(
    segment: &Segment,
    secondary: &SecondaryTranscriptResult,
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

    let mut out = segment.clone();
    out.escalated = true;
    out.hypotheses = Some(vec![primary, secondary_hypothesis]);

    if secondary.confidence > segment.confidence {
        out.text = secondary.text.clone();
        out.confidence = secondary.confidence;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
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
        }
    }

    fn secondary(confidence: f64, text: &str) -> SecondaryTranscriptResult {
        SecondaryTranscriptResult {
            text: text.into(),
            confidence,
            language: "en".into(),
        }
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < f64::EPSILON
    }

    #[test]
    fn primary_wins_when_higher_confidence() {
        let seg = segment(0.9, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.7, "secondary text"));
        assert_eq!(out.text, "primary text");
        assert!(approx(out.confidence, 0.9));
    }

    #[test]
    fn secondary_wins_when_higher_confidence() {
        let seg = segment(0.6, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.85, "secondary text"));
        assert_eq!(out.text, "secondary text");
        assert!(approx(out.confidence, 0.85));
    }

    #[test]
    fn tie_keeps_primary() {
        let seg = segment(0.8, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.8, "secondary text"));
        assert_eq!(out.text, "primary text");
        assert!(approx(out.confidence, 0.8));
    }

    #[test]
    fn hypotheses_populated_with_two_entries() {
        let seg = segment(0.6, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.7, "secondary text"));
        let hypotheses = out.hypotheses.expect("hypotheses set");
        assert_eq!(hypotheses.len(), 2);
        assert_eq!(hypotheses[0].model, "asr-primary");
        assert_eq!(hypotheses[1].model, "asr-secondary");
    }

    #[test]
    fn escalated_is_set() {
        let seg = segment(0.6, "primary text");
        let out = reconcile_confidence_select(&seg, &secondary(0.7, "secondary text"));
        assert!(out.escalated);
    }
}
