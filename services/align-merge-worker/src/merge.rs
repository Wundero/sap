//! Merge diarization turns and transcript into aligned Segments.
//!
//! Stub phase: produces a single Segment spanning the full diarization turn range
//! with the transcript's text and language.

use sap_core::types::{Segment, SpeakerCluster};
use serde::Deserialize;

/// A diarization turn from the diarize-worker stub output.
#[derive(Debug, Deserialize)]
pub struct DiarizationTurn {
    pub start: f64,
    pub end: f64,
    pub speaker: String,
}

/// A stub transcription result from the transcribe-worker output.
#[derive(Debug, Deserialize)]
pub struct StubTranscript {
    pub text: String,
    pub language: String,
    pub segments: Vec<StubTranscriptSegment>,
}

/// A segment within a stub transcript.
#[derive(Debug, Deserialize)]
pub struct StubTranscriptSegment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Merge diarization turns and a transcript into a `Vec<Segment>`.
///
/// Stub phase behavior:
/// - Returns empty `Vec` if `diarization_turns` is empty.
/// - Otherwise creates a single `Segment` spanning from the earliest turn start
///   to the latest turn end, using the transcript's language and full text.
/// - Speaker is taken from the first diarization turn's `speaker` field.
/// - Confidence is hardcoded to 0.99 for stub output.
#[must_use]
pub fn merge_segments(
    diarization_turns: &[DiarizationTurn],
    transcript: &StubTranscript,
) -> Vec<Segment> {
    if diarization_turns.is_empty() {
        return Vec::new();
    }

    let start = diarization_turns
        .iter()
        .map(|t| t.start)
        .fold(f64::INFINITY, f64::min);
    let end = diarization_turns
        .iter()
        .map(|t| t.end)
        .fold(0.0_f64, f64::max);
    let speaker = diarization_turns
        .first()
        .map(|t| t.speaker.clone())
        .unwrap_or_default();

    vec![Segment {
        start,
        end,
        speaker: SpeakerCluster {
            cluster_id: speaker,
            label: None,
            confidence: None,
        },
        language: transcript.language.clone(),
        text: transcript.text.clone(),
        confidence: 0.99,
        escalated: false,
        agreement_score: None,
        flagged_for_review: false,
        hypotheses: None,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_empty_turns_returns_empty() {
        let transcript = StubTranscript {
            text: "hello".into(),
            language: "en".into(),
            segments: vec![],
        };
        let segments = merge_segments(&[], &transcript);
        assert!(segments.is_empty());
    }

    #[test]
    fn test_merge_single_turn_returns_one_segment() {
        let turns = vec![DiarizationTurn {
            start: 0.5,
            end: 3.2,
            speaker: "SPEAKER_00".into(),
        }];
        let transcript = StubTranscript {
            text: "stub transcript".into(),
            language: "en".into(),
            segments: vec![StubTranscriptSegment {
                start: 0.0,
                end: 3.2,
                text: "stub transcript".into(),
            }],
        };
        let segments = merge_segments(&turns, &transcript);
        assert_eq!(segments.len(), 1);
        let seg = &segments[0];
        assert!((seg.start - 0.5).abs() < 0.001);
        assert!((seg.end - 3.2).abs() < 0.001);
        assert_eq!(seg.speaker.cluster_id, "SPEAKER_00");
        assert_eq!(seg.language, "en");
        assert_eq!(seg.text, "stub transcript");
        assert!((seg.confidence - 0.99).abs() < 0.001);
        assert!(!seg.escalated);
        assert!(seg.agreement_score.is_none());
        assert!(!seg.flagged_for_review);
        assert!(seg.hypotheses.is_none());
    }

    #[test]
    fn test_merge_multiple_turns_spans_full_range() {
        let turns = vec![
            DiarizationTurn {
                start: 0.5,
                end: 3.2,
                speaker: "SPEAKER_00".into(),
            },
            DiarizationTurn {
                start: 3.5,
                end: 7.0,
                speaker: "SPEAKER_01".into(),
            },
        ];
        let transcript = StubTranscript {
            text: "full transcript".into(),
            language: "fr".into(),
            segments: vec![],
        };
        let segments = merge_segments(&turns, &transcript);
        assert_eq!(segments.len(), 1);
        let seg = &segments[0];
        assert!((seg.start - 0.5).abs() < 0.001, "start of first turn");
        assert!((seg.end - 7.0).abs() < 0.001, "end of last turn");
        assert_eq!(seg.speaker.cluster_id, "SPEAKER_00", "first turn speaker");
        assert_eq!(seg.language, "fr");
        assert_eq!(seg.text, "full transcript");
    }
}
