//! Merge diarization turns and transcript segments into aligned [`Segment`]s.
//!
//! vLLM produces zero token timestamps, so transcript segments are assigned to
//! diarization turns whole (by midpoint) rather than token-by-token.
//! Null-timestamp transcript segments (no VAD timestamps) are distributed
//! across turns proportionally to turn duration.

use std::collections::HashMap;

use sap_core::types::{Segment, SpeakerCluster};
use serde::Deserialize;

/// A diarization turn (one speaker segment).
#[derive(Debug, Clone, Deserialize)]
pub struct DiarizationTurn {
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
    /// Speaker identifier, e.g. `speaker_00`.
    pub speaker: String,
    /// Zero-based channel this turn came from; `None` for single-channel
    /// audio (§13.3).
    #[serde(default)]
    pub channel: Option<i32>,
}

/// A transcript segment (one VAD segment's transcription).
#[derive(Debug, Deserialize)]
pub struct SegmentTranscript {
    /// VAD segment identifier, used to key the per-segment SNR lookup.
    pub segment_id: usize,
    /// Start time in seconds, or `None` when preprocess found no VAD segments.
    pub start: Option<f64>,
    /// End time in seconds, or `None` when preprocess found no VAD segments.
    pub end: Option<f64>,
    /// Transcribed text.
    pub text: String,
    /// Detected language code, e.g. `"en"`.
    pub language: String,
    /// Average token confidence of the transcription.
    pub avg_confidence: f64,
    /// Signal-to-noise ratio in dB, filled from the job hash by the handler.
    #[serde(default)]
    pub snr: Option<f64>,
}

/// The stored transcription result payload produced by the transcribe worker.
#[derive(Debug, Deserialize)]
pub struct TranscriptionResult {
    /// Per-segment transcriptions.
    pub segments: Vec<SegmentTranscript>,
    /// Dominant language of the whole audio.
    #[serde(default)]
    pub dominant_language: String,
}

/// Per-turn accumulation state used while assigning transcript segments.
#[derive(Default)]
struct TurnAcc {
    texts: Vec<String>,
    langs: Vec<String>,
    conf_sum: f64,
    conf_count: usize,
    snr_sum: f64,
    snr_count: usize,
}

impl TurnAcc {
    /// Record a whole transcript segment (timestamped) against this turn.
    fn add_full(&mut self, transcript: &SegmentTranscript, text: String) {
        self.texts.push(text);
        self.langs.push(transcript.language.clone());
        self.conf_sum += transcript.avg_confidence;
        self.conf_count += 1;
        if let Some(snr) = transcript.snr {
            self.snr_sum += snr;
            self.snr_count += 1;
        }
    }

    /// Build the merged [`Segment`] for this turn.
    fn build_segment(&self, turn: &DiarizationTurn) -> Segment {
        Segment {
            start: turn.start,
            end: turn.end,
            speaker: SpeakerCluster {
                cluster_id: turn.speaker.clone(),
                label: None,
                confidence: None,
            },
            language: majority_language(&self.langs),
            text: self.texts.join(" "),
            confidence: self.conf_sum / self.conf_count as f64,
            snr: (self.snr_count > 0).then(|| self.snr_sum / self.snr_count as f64),
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: turn.channel,
            keyterms: None,
        }
    }
}

/// Merge diarization turns and transcript segments into aligned [`Segment`]s.
///
/// Timestamped transcripts are assigned whole to the earliest turn whose
/// half-open interval `[start, end)` contains the segment midpoint. Segments
/// whose midpoint falls outside every turn are dropped. Null-timestamp
/// transcripts are split across turns proportionally to turn duration. Turns
/// receiving no text are skipped.
///
/// The result is sorted by `start` ascending.
#[must_use]
pub fn merge(turns: &[DiarizationTurn], transcripts: &[SegmentTranscript]) -> Vec<Segment> {
    if turns.is_empty() {
        return Vec::new();
    }

    let mut ordered: Vec<&DiarizationTurn> = turns.iter().collect();
    // Channel-then-start order keeps assignment deterministic when turns from
    // different channels overlap in time. For single-channel audio (all
    // `channel == None`) this reduces to the pre-existing start-order sort.
    ordered.sort_by(|a, b| {
        a.channel
            .cmp(&b.channel)
            .then_with(|| a.start.total_cmp(&b.start))
    });

    let mut accs: Vec<TurnAcc> = (0..ordered.len()).map(|_| TurnAcc::default()).collect();

    // Pass 1: timestamped segments → midpoint containment (whole segment).
    for t in transcripts {
        let (Some(start), Some(end)) = (t.start, t.end) else {
            continue;
        };
        let midpoint = (start + end) / 2.0;
        let Some(idx) = ordered
            .iter()
            .position(|turn| midpoint >= turn.start && midpoint < turn.end)
        else {
            continue;
        };
        accs[idx].add_full(t, t.text.clone());
    }

    // Pass 2: null-timestamp segments → proportional split across turns.
    let shares = duration_shares(&ordered);
    for t in transcripts {
        if t.start.is_some() && t.end.is_some() {
            continue;
        }
        if t.text.is_empty() {
            continue;
        }
        for (idx, slice) in split_proportionally(&t.text, &shares)
            .into_iter()
            .enumerate()
        {
            if slice.is_empty() {
                continue;
            }
            accs[idx].add_full(t, slice);
        }
    }

    // Build one segment per turn that received text, already in start order.
    ordered
        .iter()
        .zip(&accs)
        .filter(|(_, acc)| !acc.texts.is_empty())
        .map(|(turn, acc)| acc.build_segment(turn))
        .collect()
}

/// Compute each turn's share of the total duration, or equal shares if the
/// total duration is zero.
fn duration_shares(turns: &[&DiarizationTurn]) -> Vec<f64> {
    let durations: Vec<f64> = turns.iter().map(|t| (t.end - t.start).max(0.0)).collect();
    let total: f64 = durations.iter().sum();
    if total > 0.0 {
        durations.iter().map(|d| d / total).collect()
    } else {
        let n = turns.len() as f64;
        vec![1.0 / n; turns.len()]
    }
}

/// Split `text` into one slice per share, proportional to each share's weight.
///
/// Slice boundaries are the running cumulative share scaled to the character
/// count and rounded to the nearest character index; the final slice always
/// reaches the end of the text.
fn split_proportionally(text: &str, shares: &[f64]) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut slices = Vec::with_capacity(shares.len());
    let mut start = 0usize;
    let mut cumulative = 0.0f64;

    for (i, &share) in shares.iter().enumerate() {
        cumulative += share;
        let end = if i + 1 == shares.len() {
            len
        } else {
            ((cumulative * len as f64).round() as usize).clamp(start, len)
        };
        slices.push(chars[start..end].iter().collect::<String>());
        start = end;
    }

    slices
}

/// Majority vote over assigned languages; ties resolve to the first
/// encountered language, and an empty vote yields `"en"`.
fn majority_language(langs: &[String]) -> String {
    if langs.is_empty() {
        return "en".to_owned();
    }

    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for lang in langs {
        if !counts.contains_key(lang.as_str()) {
            order.push(lang.as_str());
        }
        *counts.entry(lang.as_str()).or_insert(0) += 1;
    }

    let mut best = order[0];
    let mut best_count = counts[best];
    for &lang in &order[1..] {
        if counts[lang] > best_count {
            best = lang;
            best_count = counts[lang];
        }
    }
    best.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(start: f64, end: f64, speaker: &str) -> DiarizationTurn {
        DiarizationTurn {
            start,
            end,
            speaker: speaker.to_owned(),
            channel: None,
        }
    }

    fn turn_ch(start: f64, end: f64, speaker: &str, channel: i32) -> DiarizationTurn {
        DiarizationTurn {
            start,
            end,
            speaker: speaker.to_owned(),
            channel: Some(channel),
        }
    }

    fn transcript(
        id: usize,
        start: Option<f64>,
        end: Option<f64>,
        text: &str,
        confidence: f64,
    ) -> SegmentTranscript {
        SegmentTranscript {
            segment_id: id,
            start,
            end,
            text: text.to_owned(),
            language: "en".to_owned(),
            avg_confidence: confidence,
            snr: Some(10.0),
        }
    }

    #[test]
    fn single_turn_single_segment_full_overlap() {
        let turns = vec![turn(0.0, 5.0, "SPEAKER_00")];
        let transcripts = vec![transcript(0, Some(0.0), Some(5.0), "hello", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1);
        let seg = &segments[0];
        assert!((seg.start - 0.0).abs() < 1e-9);
        assert!((seg.end - 5.0).abs() < 1e-9);
        assert_eq!(seg.speaker.cluster_id, "SPEAKER_00");
        assert_eq!(seg.text, "hello");
        assert_eq!(seg.language, "en");
        assert!((seg.confidence - 0.9).abs() < 1e-9);
        assert_eq!(seg.snr, Some(10.0));
    }

    #[test]
    fn multi_turn_multi_segment_distinct_ranges() {
        let turns = vec![
            turn(0.0, 1.0, "A"),
            turn(1.0, 2.0, "B"),
            turn(2.0, 3.0, "C"),
        ];
        let transcripts = vec![
            transcript(0, Some(0.2), Some(0.4), "aaa", 0.9),
            transcript(1, Some(1.2), Some(1.4), "bbb", 0.8),
            transcript(2, Some(2.2), Some(2.4), "ccc", 0.7),
        ];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].speaker.cluster_id, "A");
        assert_eq!(segments[0].text, "aaa");
        assert_eq!(segments[1].speaker.cluster_id, "B");
        assert_eq!(segments[1].text, "bbb");
        assert_eq!(segments[2].speaker.cluster_id, "C");
        assert_eq!(segments[2].text, "ccc");
    }

    #[test]
    fn overlapping_turns_midpoint_assigns_to_earliest() {
        let turns = vec![turn(0.0, 2.0, "A"), turn(1.0, 3.0, "B")];
        let transcripts = vec![transcript(0, Some(1.4), Some(1.6), "mid", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].speaker.cluster_id, "A");
    }

    #[test]
    fn boundary_crossing_segment_goes_to_next_turn() {
        // Midpoint 1.0 falls in [1,2) — not in [0,1) — so turn B wins.
        let turns = vec![turn(0.0, 1.0, "A"), turn(1.0, 2.0, "B")];
        let transcripts = vec![transcript(0, Some(0.9), Some(1.1), "cross", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].speaker.cluster_id, "B");
    }

    #[test]
    fn empty_turn_is_skipped() {
        let turns = vec![
            turn(0.0, 1.0, "A"),
            turn(1.0, 2.0, "B"),
            turn(2.0, 3.0, "C"),
        ];
        let transcripts = vec![
            transcript(0, Some(0.2), Some(0.4), "first", 0.9),
            transcript(1, Some(2.2), Some(2.4), "third", 0.8),
        ];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].speaker.cluster_id, "A");
        assert_eq!(segments[1].speaker.cluster_id, "C");
    }

    #[test]
    fn midpoint_outside_all_turns_is_dropped() {
        let turns = vec![turn(0.0, 1.0, "A")];
        let transcripts = vec![transcript(0, Some(5.0), Some(6.0), "late", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert!(segments.is_empty());
    }

    #[test]
    fn null_timestamp_single_turn_gets_all_text() {
        let turns = vec![turn(0.0, 10.0, "A")];
        let transcripts = vec![transcript(0, None, None, "hello world", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "hello world");
        assert_eq!(segments[0].speaker.cluster_id, "A");
    }

    #[test]
    fn null_timestamp_three_turns_proportional_split() {
        let turns = vec![
            turn(0.0, 1.0, "A"),
            turn(1.0, 2.0, "B"),
            turn(2.0, 3.0, "C"),
        ];
        let transcripts = vec![transcript(0, None, None, "abcdef", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].text, "ab");
        assert_eq!(segments[1].text, "cd");
        assert_eq!(segments[2].text, "ef");
    }

    #[test]
    fn confidence_is_mean_of_assigned() {
        let turns = vec![turn(0.0, 10.0, "A")];
        let transcripts = vec![
            transcript(0, Some(0.0), Some(1.0), "a", 0.9),
            transcript(1, Some(1.0), Some(2.0), "b", 0.8),
            transcript(2, Some(2.0), Some(3.0), "c", 0.7),
        ];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1);
        assert!((segments[0].confidence - 0.8).abs() < 1e-9);
    }

    #[test]
    fn snr_is_mean_ignoring_none() {
        let turns = vec![turn(0.0, 10.0, "A")];
        let mut a = transcript(0, Some(0.0), Some(1.0), "a", 0.9);
        a.snr = Some(10.0);
        let mut b = transcript(1, Some(1.0), Some(2.0), "b", 0.9);
        b.snr = Some(20.0);
        let mut c = transcript(2, Some(2.0), Some(3.0), "c", 0.9);
        c.snr = None;
        let segments = merge(&turns, &[a, b, c]);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].snr, Some(15.0));
    }

    #[test]
    fn no_snr_yields_none() {
        let turns = vec![turn(0.0, 10.0, "A")];
        let mut a = transcript(0, Some(0.0), Some(1.0), "a", 0.9);
        a.snr = None;
        let segments = merge(&turns, &[a]);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].snr, None);
    }

    #[test]
    fn multi_channel_turns_populate_segment_channel() {
        let turns = vec![
            turn_ch(0.0, 1.0, "ch0_spk_00", 0),
            turn_ch(1.0, 2.0, "ch1_spk_00", 1),
        ];
        let transcripts = vec![
            transcript(0, Some(0.2), Some(0.4), "left", 0.9),
            transcript(1, Some(1.2), Some(1.4), "right", 0.9),
        ];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].channel, Some(0));
        assert_eq!(segments[0].text, "left");
        assert_eq!(segments[1].channel, Some(1));
        assert_eq!(segments[1].text, "right");
    }

    #[test]
    fn overlapping_channel_turns_assign_transcript_once() {
        let turns = vec![
            turn_ch(0.0, 2.0, "ch0_spk_00", 0),
            turn_ch(0.0, 2.0, "ch1_spk_00", 1),
        ];
        let transcripts = vec![transcript(0, Some(0.5), Some(1.5), "once", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1, "transcript consumed by exactly one turn");
        assert_eq!(segments[0].channel, Some(0));
        assert_eq!(segments[0].text, "once");
    }

    #[test]
    fn single_channel_turns_keep_channel_none() {
        let turns = vec![turn(0.0, 1.0, "A"), turn(1.0, 2.0, "B")];
        let transcripts = vec![transcript(0, Some(0.2), Some(0.4), "a", 0.9)];
        let segments = merge(&turns, &transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].channel, None);
    }
}
