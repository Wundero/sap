//! Diarization error rate, speaker-attributed WER, and timestamp accuracy.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::capture::{RecordedTurn, SystemResult};
use crate::manifest::{Reference, Segment};
use crate::normalize::normalize;
use crate::score::Counts;

const FRAME_MS: u64 = 10;
const MAX_BRUTE_FORCE_SPEAKERS: usize = 6;

/// Diarization error rate and its components in milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiarizationMetrics {
    /// Time covered by any reference speaker.
    pub reference_speech_ms: u64,
    /// Time covered by any hypothesis speaker.
    pub hypothesis_speech_ms: u64,
    /// Time where reference and mapped hypothesis speech agree.
    pub correct_speech_ms: u64,
    /// Reference speech with no hypothesis speech.
    pub miss_ms: u64,
    /// Hypothesis speech with no reference speech.
    pub false_alarm_ms: u64,
    /// Reference and hypothesis speech that overlap but do not map to the same speaker.
    pub confusion_ms: u64,
    /// `(miss + false_alarm + confusion) / reference_speech`.
    pub error_rate: f64,
    /// Number of reference speakers scored (summed across items in aggregate reports).
    pub reference_speakers: usize,
    /// Number of reference speakers mapped to a hypothesis speaker (summed across items in aggregate reports).
    pub mapped_speakers: usize,
}

/// Word timing errors against reference word timings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordTimingSummary {
    /// Correctly matched reference words with both reference and hypothesis timings.
    pub matched_words: usize,
    /// Mean absolute start-time error in milliseconds.
    pub start_mae_ms: f64,
    /// Mean absolute end-time error in milliseconds.
    pub end_mae_ms: f64,
    /// Mean absolute error of both word boundaries in milliseconds.
    pub boundary_mae_ms: f64,
    /// 95th percentile absolute boundary error in milliseconds.
    pub boundary_p95_ms: f64,
}

/// Turn boundary errors against reference turns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnTimingSummary {
    /// Reference turns matched to a hypothesis turn.
    pub matched_turns: usize,
    /// Mean absolute turn-onset error in milliseconds.
    pub onset_mae_ms: f64,
    /// Mean absolute turn-offset error in milliseconds.
    pub offset_mae_ms: f64,
    /// 95th percentile absolute boundary error in milliseconds.
    pub boundary_p95_ms: f64,
}

/// Timestamp accuracy for words and/or speaker turns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimestampSummary {
    /// Word timestamp accuracy, when reference and hypothesis words carry timings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<WordTimingSummary>,
    /// Turn boundary accuracy, when timed reference turns and hypothesis turns align.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<TurnTimingSummary>,
}

/// Speaker-attributed word error counts and rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerAttributedSummary {
    /// Reference-token and error totals after attributing words to speakers.
    pub counts: Counts,
    /// Speaker-attributed WER (`counts.errors / counts.ref_words`).
    pub wer: f64,
    /// Number of reference speakers scored (summed across items in aggregate reports).
    pub speakers: usize,
    /// Whether speaker attribution used diarization turns from the run.
    pub used_diarization: bool,
}

/// Accumulates timing errors for report aggregation.
#[derive(Debug, Clone, Default)]
pub struct TimestampAccumulator {
    word_start_errors: Vec<f64>,
    word_end_errors: Vec<f64>,
    word_boundary_errors: Vec<f64>,
    turn_onset_errors: Vec<f64>,
    turn_offset_errors: Vec<f64>,
    turn_boundary_errors: Vec<f64>,
}

impl TimestampAccumulator {
    /// Merges another accumulator into this one.
    pub fn merge(&mut self, other: &Self) {
        self.word_start_errors
            .extend_from_slice(&other.word_start_errors);
        self.word_end_errors
            .extend_from_slice(&other.word_end_errors);
        self.word_boundary_errors
            .extend_from_slice(&other.word_boundary_errors);
        self.turn_onset_errors
            .extend_from_slice(&other.turn_onset_errors);
        self.turn_offset_errors
            .extend_from_slice(&other.turn_offset_errors);
        self.turn_boundary_errors
            .extend_from_slice(&other.turn_boundary_errors);
    }

    /// Whether no timing error was recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.word_boundary_errors.is_empty() && self.turn_boundary_errors.is_empty()
    }

    /// Converts accumulated errors into a report summary.
    #[must_use]
    pub fn summary(&self) -> Option<TimestampSummary> {
        let words = (!self.word_boundary_errors.is_empty()).then(|| WordTimingSummary {
            matched_words: self.word_boundary_errors.len(),
            start_mae_ms: mean(&self.word_start_errors),
            end_mae_ms: mean(&self.word_end_errors),
            boundary_mae_ms: mean(&self.word_boundary_errors),
            boundary_p95_ms: percentile(&self.word_boundary_errors, 0.95),
        });
        let turns = (!self.turn_boundary_errors.is_empty()).then(|| TurnTimingSummary {
            matched_turns: self.turn_boundary_errors.len(),
            onset_mae_ms: mean(&self.turn_onset_errors),
            offset_mae_ms: mean(&self.turn_offset_errors),
            boundary_p95_ms: percentile(&self.turn_boundary_errors, 0.95),
        });
        if words.is_none() && turns.is_none() {
            return None;
        }
        Some(TimestampSummary { words, turns })
    }
}

/// Computes diarization error rate over reference and hypothesis speaker turns.
#[must_use]
pub fn diarization_error_rate(
    reference: &Reference,
    hypothesis: &[RecordedTurn],
) -> Option<DiarizationMetrics> {
    let reference_turns = reference_turns(reference);
    if reference_turns.is_empty() {
        return None;
    }
    derive_der(&reference_turns, hypothesis)
}

/// Computes word and turn timestamp accuracy from reference metadata and a result.
#[must_use]
pub fn timestamp_accuracy(
    reference: &Reference,
    result: &SystemResult,
) -> Option<TimestampAccumulator> {
    let by_language = timestamp_accuracy_by_language(reference, result)?;
    let mut accumulator = TimestampAccumulator::default();
    for language in by_language.values() {
        accumulator.merge(language);
    }
    (!accumulator.is_empty()).then_some(accumulator)
}

/// Computes word and turn timestamp accuracy partitioned by reference language.
///
/// Each word and turn error belongs to exactly one language, so multi-language items
/// do not duplicate the same timing errors in every language group.
#[must_use]
pub fn timestamp_accuracy_by_language(
    reference: &Reference,
    result: &SystemResult,
) -> Option<BTreeMap<String, TimestampAccumulator>> {
    let segments = &reference.segments;
    if segments.is_empty() || !segments.iter().any(|segment| segment.start_ms.is_some()) {
        return None;
    }
    let fallback_language = hypothesis_language(segments);
    let hypothesis_words: Vec<WordTimingToken> = result
        .chunks
        .iter()
        .flat_map(|chunk| chunk.words.iter())
        .flat_map(|word| {
            let midpoint = word.start_ms + (word.end_ms.saturating_sub(word.start_ms)) / 2;
            let language = language_at_time(segments, midpoint).unwrap_or(fallback_language);
            normalize(&word.text, language)
                .into_iter()
                .map(|text| WordTimingToken {
                    text,
                    start_ms: word.start_ms,
                    end_ms: word.end_ms,
                })
                .collect::<Vec<_>>()
        })
        .collect();
    if hypothesis_words.is_empty()
        || hypothesis_words
            .iter()
            .all(|word| word.start_ms == 0 && word.end_ms == 0)
    {
        return None;
    }

    let mut reference_tokens = Vec::new();
    let mut turn_spans = Vec::<(usize, usize, u64, u64, String)>::new();
    for segment in segments {
        let start_index = reference_tokens.len();
        if let Some(words) = &segment.words {
            for word in words {
                for text in normalize(&word.text, &segment.language) {
                    reference_tokens.push(ReferenceToken {
                        text,
                        language: segment.language.clone(),
                        start_ms: Some(word.start_ms),
                        end_ms: Some(word.end_ms),
                    });
                }
            }
        } else {
            for text in normalize(&segment.text, &segment.language) {
                reference_tokens.push(ReferenceToken {
                    text,
                    language: segment.language.clone(),
                    start_ms: None,
                    end_ms: None,
                });
            }
        }
        let end_index = reference_tokens.len();
        if end_index > start_index
            && let (Some(start_ms), Some(end_ms)) = (segment.start_ms, segment.end_ms)
        {
            turn_spans.push((
                start_index,
                end_index - 1,
                start_ms,
                end_ms,
                segment.language.clone(),
            ));
        }
    }
    if reference_tokens.is_empty() {
        return None;
    }
    let matches = match_tokens(
        &reference_tokens
            .iter()
            .map(|token| token.text.as_str())
            .collect::<Vec<_>>(),
        &hypothesis_words
            .iter()
            .map(|token| token.text.as_str())
            .collect::<Vec<_>>(),
    );

    let mut by_language: BTreeMap<String, TimestampAccumulator> = BTreeMap::new();
    for &(reference_index, hypothesis_index) in &matches {
        let reference_token = &reference_tokens[reference_index];
        let hypothesis_token = &hypothesis_words[hypothesis_index];
        if let (Some(reference_start), Some(reference_end)) =
            (reference_token.start_ms, reference_token.end_ms)
        {
            let start_error = reference_start.abs_diff(hypothesis_token.start_ms) as f64;
            let end_error = reference_end.abs_diff(hypothesis_token.end_ms) as f64;
            let accumulator = by_language
                .entry(reference_token.language.clone())
                .or_default();
            accumulator.word_start_errors.push(start_error);
            accumulator.word_end_errors.push(end_error);
            accumulator
                .word_boundary_errors
                .push((start_error + end_error) / 2.0);
        }
    }

    for (start_index, end_index, reference_start, reference_end, language) in turn_spans {
        let Some(first) = matched_reference_index(&matches, start_index) else {
            continue;
        };
        let Some(last) = matched_reference_index(&matches, end_index) else {
            continue;
        };
        let first_hypothesis = matches
            .iter()
            .find(|(reference_index, _)| *reference_index == first)
            .map(|(_, hypothesis_index)| *hypothesis_index);
        let last_hypothesis = matches
            .iter()
            .find(|(reference_index, _)| *reference_index == last)
            .map(|(_, hypothesis_index)| *hypothesis_index);
        let (Some(first_hypothesis), Some(last_hypothesis)) = (first_hypothesis, last_hypothesis)
        else {
            continue;
        };
        let onset = reference_start.abs_diff(hypothesis_words[first_hypothesis].start_ms) as f64;
        let offset = reference_end.abs_diff(hypothesis_words[last_hypothesis].end_ms) as f64;
        let accumulator = by_language.entry(language).or_default();
        accumulator.turn_onset_errors.push(onset);
        accumulator.turn_offset_errors.push(offset);
        accumulator
            .turn_boundary_errors
            .push((onset + offset) / 2.0);
    }
    by_language.retain(|_, accumulator| !accumulator.is_empty());
    (!by_language.is_empty()).then_some(by_language)
}

/// Computes turn-boundary accuracy for diarization output.
#[must_use]
pub fn diarization_timestamp_accuracy(
    reference: &Reference,
    hypothesis: &[RecordedTurn],
) -> Option<TimestampAccumulator> {
    let reference_turns = reference_turns(reference);
    if reference_turns.is_empty() || hypothesis.is_empty() {
        return None;
    }
    let (mapping, _) = speaker_mapping(&reference_turns, hypothesis);
    let mut accumulator = TimestampAccumulator::default();
    for reference_turn in &reference_turns {
        let Some(hypothesis_speaker) = mapping.get(&reference_turn.speaker) else {
            continue;
        };
        let best = hypothesis
            .iter()
            .filter(|turn| &turn.speaker == hypothesis_speaker)
            .max_by_key(|turn| overlap_ms(reference_turn, turn))
            .filter(|turn| overlap_ms(reference_turn, turn) > 0);
        let Some(hypothesis_turn) = best else {
            continue;
        };
        let onset = reference_turn.start_ms.abs_diff(hypothesis_turn.start_ms) as f64;
        let offset = reference_turn.end_ms.abs_diff(hypothesis_turn.end_ms) as f64;
        accumulator.turn_onset_errors.push(onset);
        accumulator.turn_offset_errors.push(offset);
        accumulator
            .turn_boundary_errors
            .push((onset + offset) / 2.0);
    }
    if accumulator.turn_boundary_errors.is_empty() {
        return None;
    }
    Some(accumulator)
}

/// Computes speaker-attributed WER for a result on a multi-speaker reference item.
///
/// Hypothesis words are attributed by diarization turns when supplied (speakers
/// are mapped to reference speakers by maximum temporal overlap), otherwise by
/// overlap with the timed reference speakers. For multi-language items the
/// result is summed over languages; use [`speaker_attributed_wer_by_language`]
/// to attribute words and scores to individual language groups.
#[must_use]
pub fn speaker_attributed_wer(
    reference: &Reference,
    result: &SystemResult,
    hypothesis_turns: Option<&[RecordedTurn]>,
) -> Option<SpeakerAttributedSummary> {
    let by_language = speaker_attributed_wer_by_language(reference, result, hypothesis_turns)?;
    let mut counts = Counts::default();
    let mut used_diarization = false;
    for summary in by_language.values() {
        counts.add(summary.counts);
        used_diarization |= summary.used_diarization;
    }
    let wer = counts.wer()?;
    let speakers = reference
        .segments
        .iter()
        .filter_map(|segment| segment.speaker.as_ref())
        .collect::<BTreeSet<_>>()
        .len();
    Some(SpeakerAttributedSummary {
        counts,
        wer,
        speakers,
        used_diarization,
    })
}

/// Computes speaker-attributed WER partitioned by reference segment language.
///
/// Each hypothesis word is normalized with the language of the reference turn at
/// its midpoint and contributes to exactly one language, so mixed-language items
/// get per-language speaker-attributed WER without double counting.
#[must_use]
pub fn speaker_attributed_wer_by_language(
    reference: &Reference,
    result: &SystemResult,
    hypothesis_turns: Option<&[RecordedTurn]>,
) -> Option<BTreeMap<String, SpeakerAttributedSummary>> {
    let segments = &reference.segments;
    if segments.len() < 2
        || !segments.iter().all(|segment| {
            segment.speaker.is_some() && segment.start_ms.is_some() && segment.end_ms.is_some()
        })
    {
        return None;
    }
    let reference_turns = reference_turns(reference);
    let reference_speakers: BTreeSet<String> = reference_turns
        .iter()
        .map(|turn| turn.speaker.clone())
        .collect();
    if reference_speakers.len() < 2 {
        return None;
    }
    let any_timed_word = result
        .chunks
        .iter()
        .flat_map(|chunk| chunk.words.iter())
        .any(|word| word.start_ms != 0 || word.end_ms != 0);
    if !any_timed_word {
        return None;
    }

    let mapping = hypothesis_turns.map(|turns| speaker_mapping(&reference_turns, turns).0);
    let mut attributed: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut used_diarization = false;
    for chunk in &result.chunks {
        for word in &chunk.words {
            let midpoint = word.start_ms + (word.end_ms.saturating_sub(word.start_ms)) / 2;
            let language = language_at_time(segments, midpoint).unwrap_or("und");
            let tokens = normalize(&word.text, language);
            if tokens.is_empty() {
                continue;
            }
            let speaker = if let (Some(turns), Some(mapping)) = (hypothesis_turns, &mapping) {
                let hypothesis_speaker = turns
                    .iter()
                    .find(|turn| midpoint >= turn.start_ms && midpoint <= turn.end_ms)
                    .or_else(|| {
                        turns
                            .iter()
                            .max_by_key(|turn| word_overlap(word.start_ms, word.end_ms, turn))
                    })
                    .map(|turn| turn.speaker.clone());
                let mapped = hypothesis_speaker.and_then(|speaker| {
                    mapping
                        .iter()
                        .find(|(_, hypothesis)| **hypothesis == speaker)
                        .map(|(reference, _)| reference.clone())
                });
                if mapped.is_some() {
                    used_diarization = true;
                }
                mapped.or_else(|| speaker_at_time(segments, midpoint))
            } else {
                speaker_at_time(segments, midpoint)
            };
            if let Some(speaker) = speaker {
                attributed
                    .entry((language.to_owned(), speaker))
                    .or_default()
                    .extend(tokens);
            }
        }
    }

    let mut reference_by_language: BTreeMap<String, BTreeMap<String, Vec<String>>> =
        BTreeMap::new();
    for segment in segments {
        let Some(speaker) = &segment.speaker else {
            continue;
        };
        reference_by_language
            .entry(segment.language.clone())
            .or_default()
            .entry(speaker.clone())
            .or_default()
            .extend(normalize(&segment.text, &segment.language));
    }
    let mut summaries = BTreeMap::new();
    for (language, reference_by_speaker) in reference_by_language {
        let mut counts = Counts::default();
        let mut speakers = 0_usize;
        for (speaker, reference_tokens) in &reference_by_speaker {
            if reference_tokens.is_empty() {
                continue;
            }
            speakers += 1;
            let hypothesis_tokens = attributed
                .get(&(language.clone(), speaker.clone()))
                .map_or(&[][..], Vec::as_slice);
            let reference_refs: Vec<&str> = reference_tokens.iter().map(String::as_str).collect();
            let hypothesis_refs: Vec<&str> = hypothesis_tokens.iter().map(String::as_str).collect();
            counts.ref_words += u64::try_from(reference_tokens.len()).unwrap_or(u64::MAX);
            counts.errors +=
                u64::try_from(levenshtein(&reference_refs, &hypothesis_refs)).unwrap_or(u64::MAX);
        }
        if let Some(wer) = counts.wer() {
            summaries.insert(
                language,
                SpeakerAttributedSummary {
                    counts,
                    wer,
                    speakers,
                    used_diarization,
                },
            );
        }
    }
    (!summaries.is_empty()).then_some(summaries)
}

fn word_overlap(word_start: u64, word_end: u64, turn: &RecordedTurn) -> u64 {
    let start = word_start.max(turn.start_ms);
    let end = word_end.min(turn.end_ms);
    end.saturating_sub(start)
}

fn speaker_at_time(segments: &[Segment], time_ms: u64) -> Option<String> {
    segments
        .iter()
        .find(|segment| {
            segment
                .start_ms
                .zip(segment.end_ms)
                .is_some_and(|(start, end)| time_ms >= start && time_ms <= end)
        })
        .or_else(|| {
            segments.iter().min_by_key(|segment| {
                let start = segment.start_ms.unwrap_or(0);
                let end = segment.end_ms.unwrap_or(start);
                if time_ms < start {
                    start - time_ms
                } else {
                    time_ms.saturating_sub(end)
                }
            })
        })
        .and_then(|segment| segment.speaker.clone())
}

fn hypothesis_language(segments: &[Segment]) -> &str {
    let mut languages = segments.iter().map(|segment| segment.language.as_str());
    let first = languages.next().unwrap_or("und");
    if languages.all(|language| language == first) {
        first
    } else {
        "und"
    }
}

fn language_at_time(segments: &[Segment], time_ms: u64) -> Option<&str> {
    if let Some(segment) = segments.iter().find(|segment| {
        segment
            .start_ms
            .zip(segment.end_ms)
            .is_some_and(|(start, end)| time_ms >= start && time_ms <= end)
    }) {
        return Some(&segment.language);
    }
    segments
        .iter()
        .filter_map(|segment| {
            let (start, end) = segment.start_ms.zip(segment.end_ms)?;
            let distance = if time_ms < start {
                start - time_ms
            } else {
                time_ms.saturating_sub(end)
            };
            Some((distance, segment.language.as_str()))
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, language)| language)
}

#[derive(Debug, Clone)]
struct ReferenceToken {
    text: String,
    language: String,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
}

#[derive(Debug, Clone)]
struct WordTimingToken {
    text: String,
    start_ms: u64,
    end_ms: u64,
}

#[derive(Debug, Clone)]
struct ReferenceTurn {
    start_ms: u64,
    end_ms: u64,
    speaker: String,
}

fn reference_turns(reference: &Reference) -> Vec<ReferenceTurn> {
    reference
        .segments
        .iter()
        .filter_map(|segment| {
            Some(ReferenceTurn {
                start_ms: segment.start_ms?,
                end_ms: segment.end_ms?,
                speaker: segment.speaker.clone()?,
            })
        })
        .filter(|turn| turn.end_ms > turn.start_ms)
        .collect()
}

fn derive_der(
    reference: &[ReferenceTurn],
    hypothesis: &[RecordedTurn],
) -> Option<DiarizationMetrics> {
    let mut events: Vec<(u64, bool, bool, String)> = Vec::new();
    for turn in reference {
        let start = turn.start_ms / FRAME_MS;
        let end = turn.end_ms.div_ceil(FRAME_MS);
        if end > start {
            events.push((start, true, true, turn.speaker.clone()));
            events.push((end, true, false, turn.speaker.clone()));
        }
    }
    for turn in hypothesis {
        if turn.end_ms <= turn.start_ms {
            continue;
        }
        let start = turn.start_ms / FRAME_MS;
        let end = turn.end_ms.div_ceil(FRAME_MS);
        if end > start {
            events.push((start, false, true, turn.speaker.clone()));
            events.push((end, false, false, turn.speaker.clone()));
        }
    }
    events.sort_by_key(|event| event.0);
    let mut reference_active: BTreeSet<String> = BTreeSet::new();
    let mut hypothesis_active: BTreeSet<String> = BTreeSet::new();
    let mut overlaps: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut intervals: Vec<(u64, Vec<String>, Vec<String>)> = Vec::new();
    let mut index = 0;
    let mut previous_frame = events.first().map_or(0, |event| event.0);
    while index < events.len() {
        let frame = events[index].0;
        if frame > previous_frame {
            let frames = frame - previous_frame;
            for reference_speaker in &reference_active {
                for hypothesis_speaker in &hypothesis_active {
                    *overlaps
                        .entry((reference_speaker.clone(), hypothesis_speaker.clone()))
                        .or_default() += frames;
                }
            }
            intervals.push((
                frames,
                reference_active.iter().cloned().collect(),
                hypothesis_active.iter().cloned().collect(),
            ));
            previous_frame = frame;
        }
        while index < events.len() && events[index].0 == frame {
            let (_, is_reference, add, speaker) = &events[index];
            let active = if *is_reference {
                &mut reference_active
            } else {
                &mut hypothesis_active
            };
            if *add {
                active.insert(speaker.clone());
            } else {
                active.remove(speaker);
            }
            index += 1;
        }
    }
    if intervals.is_empty() {
        return None;
    }
    let reference_speakers: Vec<String> = intervals
        .iter()
        .flat_map(|(_, speakers, _)| speakers.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let hypothesis_speakers: Vec<String> = intervals
        .iter()
        .flat_map(|(_, _, speakers)| speakers.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mapping = optimal_mapping(&reference_speakers, &hypothesis_speakers, &overlaps);

    let mut reference_frames = 0_u64;
    let mut hypothesis_frames = 0_u64;
    let mut correct_frames = 0_u64;
    let mut miss_frames = 0_u64;
    let mut false_alarm_frames = 0_u64;
    let mut confusion_frames = 0_u64;
    for (frames, reference, hypothesis) in &intervals {
        if !reference.is_empty() {
            reference_frames += frames;
        }
        if !hypothesis.is_empty() {
            hypothesis_frames += frames;
        }
        match (reference.is_empty(), hypothesis.is_empty()) {
            (true, true) => {}
            (false, true) => miss_frames += frames,
            (true, false) => false_alarm_frames += frames,
            (false, false) => {
                let all_matched = reference.len() == hypothesis.len()
                    && reference.iter().all(|speaker| {
                        mapping
                            .get(speaker)
                            .is_some_and(|mapped| hypothesis.contains(mapped))
                    });
                if all_matched {
                    correct_frames += frames;
                } else {
                    confusion_frames += frames;
                }
            }
        }
    }
    if reference_frames == 0 {
        return None;
    }
    let total_error = miss_frames + false_alarm_frames + confusion_frames;
    Some(DiarizationMetrics {
        reference_speech_ms: reference_frames * FRAME_MS,
        hypothesis_speech_ms: hypothesis_frames * FRAME_MS,
        correct_speech_ms: correct_frames * FRAME_MS,
        miss_ms: miss_frames * FRAME_MS,
        false_alarm_ms: false_alarm_frames * FRAME_MS,
        confusion_ms: confusion_frames * FRAME_MS,
        error_rate: total_error as f64 / reference_frames as f64,
        reference_speakers: reference_speakers.len(),
        mapped_speakers: mapping
            .iter()
            .filter(|(reference, hypothesis)| {
                overlaps
                    .get(&((*reference).clone(), (*hypothesis).clone()))
                    .is_some_and(|frames| *frames > 0)
            })
            .count(),
    })
}

fn speaker_mapping(
    reference: &[ReferenceTurn],
    hypothesis: &[RecordedTurn],
) -> (BTreeMap<String, String>, usize) {
    let mut overlaps: BTreeMap<(String, String), u64> = BTreeMap::new();
    for reference_turn in reference {
        for hypothesis_turn in hypothesis {
            let overlap = overlap_ms(reference_turn, hypothesis_turn);
            if overlap > 0 {
                *overlaps
                    .entry((
                        reference_turn.speaker.clone(),
                        hypothesis_turn.speaker.clone(),
                    ))
                    .or_default() += overlap;
            }
        }
    }
    let reference_speakers: Vec<String> = reference
        .iter()
        .map(|turn| turn.speaker.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let hypothesis_speakers: Vec<String> = hypothesis
        .iter()
        .map(|turn| turn.speaker.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mapping = optimal_mapping(&reference_speakers, &hypothesis_speakers, &overlaps);
    let mapped = mapping
        .iter()
        .filter(|(reference, hypothesis)| {
            overlaps
                .get(&((*reference).clone(), (*hypothesis).clone()))
                .is_some_and(|value| *value > 0)
        })
        .count();
    (mapping, mapped)
}

fn optimal_mapping(
    reference: &[String],
    hypothesis: &[String],
    overlaps: &BTreeMap<(String, String), u64>,
) -> BTreeMap<String, String> {
    if reference.is_empty() || hypothesis.is_empty() {
        return BTreeMap::new();
    }
    if reference.len() <= MAX_BRUTE_FORCE_SPEAKERS && hypothesis.len() <= MAX_BRUTE_FORCE_SPEAKERS {
        let mut best_score = 0_u64;
        let mut best_mapping = BTreeMap::new();
        let mut current = BTreeMap::new();
        search_mapping(
            reference,
            hypothesis,
            overlaps,
            0,
            &mut BTreeSet::new(),
            0,
            &mut current,
            &mut best_score,
            &mut best_mapping,
        );
        return best_mapping;
    }
    let mut candidates: Vec<(u64, String, String)> = overlaps
        .iter()
        .filter(|(_, weight)| **weight > 0)
        .map(|((reference, hypothesis), weight)| (*weight, reference.clone(), hypothesis.clone()))
        .collect();
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    let mut mapping = BTreeMap::new();
    let mut used_hypothesis = BTreeSet::new();
    for (_, reference, hypothesis) in candidates {
        if mapping.contains_key(&reference) || used_hypothesis.contains(&hypothesis) {
            continue;
        }
        used_hypothesis.insert(hypothesis.clone());
        mapping.insert(reference, hypothesis);
    }
    mapping
}

#[allow(clippy::too_many_arguments)]
fn search_mapping(
    reference: &[String],
    hypothesis: &[String],
    overlaps: &BTreeMap<(String, String), u64>,
    index: usize,
    used: &mut BTreeSet<String>,
    score: u64,
    current: &mut BTreeMap<String, String>,
    best_score: &mut u64,
    best_mapping: &mut BTreeMap<String, String>,
) {
    if index == reference.len() {
        if score > *best_score {
            *best_score = score;
            *best_mapping = current.clone();
        }
        return;
    }
    let reference_speaker = &reference[index];
    search_mapping(
        reference,
        hypothesis,
        overlaps,
        index + 1,
        used,
        score,
        current,
        best_score,
        best_mapping,
    );
    for hypothesis_speaker in hypothesis {
        if used.contains(hypothesis_speaker) {
            continue;
        }
        let weight = overlaps
            .get(&(reference_speaker.clone(), hypothesis_speaker.clone()))
            .copied()
            .unwrap_or(0);
        if weight == 0 {
            continue;
        }
        used.insert(hypothesis_speaker.clone());
        current.insert(reference_speaker.clone(), hypothesis_speaker.clone());
        search_mapping(
            reference,
            hypothesis,
            overlaps,
            index + 1,
            used,
            score + weight,
            current,
            best_score,
            best_mapping,
        );
        current.remove(reference_speaker);
        used.remove(hypothesis_speaker);
    }
}

fn match_tokens(reference: &[&str], hypothesis: &[&str]) -> Vec<(usize, usize)> {
    let mut distance = vec![0_usize; (reference.len() + 1) * (hypothesis.len() + 1)];
    let columns = hypothesis.len() + 1;
    for row in 0..=reference.len() {
        distance[row * columns] = row;
    }
    for (column, value) in distance.iter_mut().enumerate().take(hypothesis.len() + 1) {
        *value = column;
    }
    for row in 1..=reference.len() {
        for column in 1..=hypothesis.len() {
            let substitution = distance[(row - 1) * columns + column - 1]
                + usize::from(reference[row - 1] != hypothesis[column - 1]);
            let deletion = distance[(row - 1) * columns + column] + 1;
            let insertion = distance[row * columns + column - 1] + 1;
            distance[row * columns + column] = substitution.min(deletion).min(insertion);
        }
    }
    let mut matches = Vec::new();
    let mut row = reference.len();
    let mut column = hypothesis.len();
    while row > 0 && column > 0 {
        let current = distance[row * columns + column];
        if current == distance[(row - 1) * columns + column - 1]
            && reference[row - 1] == hypothesis[column - 1]
        {
            matches.push((row - 1, column - 1));
            row -= 1;
            column -= 1;
        } else if current == distance[(row - 1) * columns + column - 1] + 1 {
            row -= 1;
            column -= 1;
        } else if current == distance[(row - 1) * columns + column] + 1 {
            row -= 1;
        } else {
            column -= 1;
        }
    }
    matches.reverse();
    matches
}

fn matched_reference_index(matches: &[(usize, usize)], target: usize) -> Option<usize> {
    matches
        .iter()
        .find(|(reference_index, _)| *reference_index == target)
        .map(|(reference_index, _)| *reference_index)
}

fn overlap_ms(reference: &ReferenceTurn, hypothesis: &RecordedTurn) -> u64 {
    let start = reference.start_ms.max(hypothesis.start_ms);
    let end = reference.end_ms.min(hypothesis.end_ms);
    end.saturating_sub(start)
}

fn levenshtein(reference: &[&str], hypothesis: &[&str]) -> usize {
    let mut previous: Vec<usize> = (0..=hypothesis.len()).collect();
    let mut current = vec![0_usize; hypothesis.len() + 1];
    for (row, reference_word) in reference.iter().enumerate() {
        current[0] = row + 1;
        for (column, hypothesis_word) in hypothesis.iter().enumerate() {
            let substitution = previous[column] + usize::from(reference_word != hypothesis_word);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[hypothesis.len()]
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn percentile(values: &[f64], percentile: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = ((sorted.len() - 1) as f64 * percentile).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CapturedTranscript;
    use crate::manifest::{ReferenceKind, Segment};

    fn segment(
        language: &str,
        text: &str,
        speaker: Option<&str>,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    ) -> Segment {
        Segment {
            language: language.into(),
            text: text.into(),
            speaker: speaker.map(str::to_owned),
            start_ms,
            end_ms,
            words: None,
        }
    }

    fn reference(segments: Vec<Segment>) -> Reference {
        Reference {
            kind: ReferenceKind::HumanVerified,
            segments,
            file: None,
        }
    }

    fn result(chunks: Vec<CapturedTranscript>) -> SystemResult {
        SystemResult {
            transcript: Some(
                chunks
                    .iter()
                    .map(|chunk| chunk.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            error: None,
            chunks,
            latency_ms: None,
            audio_ms: None,
        }
    }

    fn word(text: &str, start_ms: u64, end_ms: u64) -> sap_domain::Word {
        sap_domain::Word {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: text.into(),
            confidence: None,
            estimated: false,
        }
    }

    fn turn(start_ms: u64, end_ms: u64, speaker: &str) -> RecordedTurn {
        RecordedTurn {
            start_ms,
            end_ms,
            speaker: speaker.into(),
        }
    }

    #[test]
    fn der_remaps_speakers_and_charges_miss_and_false_alarm() {
        let reference = reference(vec![
            segment("en", "hello", Some("A"), Some(0), Some(1_000)),
            segment("en", "world", Some("B"), Some(1_000), Some(2_000)),
        ]);
        let hypothesis = vec![
            turn(0, 1_000, "spk_1"),
            turn(1_000, 1_500, "spk_2"),
            turn(2_000, 2_500, "spk_2"),
        ];
        let metrics = diarization_error_rate(&reference, &hypothesis).unwrap();
        assert_eq!(metrics.reference_speech_ms, 2_000);
        assert_eq!(metrics.miss_ms, 500);
        assert_eq!(metrics.false_alarm_ms, 500);
        assert_eq!(metrics.confusion_ms, 0);
        assert_eq!(metrics.correct_speech_ms, 1_500);
        assert!((metrics.error_rate - 0.5).abs() < 1e-9);
        assert_eq!(metrics.reference_speakers, 2);
        assert_eq!(metrics.mapped_speakers, 2);
    }

    #[test]
    fn word_and_turn_timestamps_measure_absolute_errors() {
        let mut first = segment("en", "hello world", Some("A"), Some(100), Some(900));
        first.words = Some(vec![
            crate::manifest::WordTiming {
                text: "hello".into(),
                start_ms: 100,
                end_ms: 400,
            },
            crate::manifest::WordTiming {
                text: "world".into(),
                start_ms: 500,
                end_ms: 900,
            },
        ]);
        let reference = reference(vec![first]);
        let result = result(vec![CapturedTranscript {
            index: 0,
            language: Some("en".into()),
            text: "hello world".into(),
            words: vec![word("hello", 120, 420), word("world", 520, 950)],
            qa_utterances: Vec::new(),
        }]);
        let summary = timestamp_accuracy(&reference, &result)
            .unwrap()
            .summary()
            .unwrap();
        let words = summary.words.unwrap();
        assert_eq!(words.matched_words, 2);
        assert_eq!(words.start_mae_ms, 20.0);
        assert_eq!(words.end_mae_ms, 35.0);
        let turns = summary.turns.unwrap();
        assert_eq!(turns.matched_turns, 1);
        assert_eq!(turns.onset_mae_ms, 20.0);
        assert_eq!(turns.offset_mae_ms, 50.0);
    }

    #[test]
    fn speaker_attributed_wer_assigns_words_by_reference_or_diarization_turns() {
        let reference = reference(vec![
            segment("en", "hello world", Some("A"), Some(0), Some(1_000)),
            segment("en", "good morning", Some("B"), Some(1_000), Some(2_000)),
        ]);
        let direct_result = result(vec![CapturedTranscript {
            index: 0,
            language: Some("en".into()),
            text: "hello world good morning".into(),
            words: vec![
                word("hello", 100, 300),
                word("world", 400, 700),
                word("good", 1_100, 1_400),
                word("morning", 1_500, 1_900),
            ],
            qa_utterances: Vec::new(),
        }]);
        let direct = speaker_attributed_wer(&reference, &direct_result, None).unwrap();
        assert_eq!(
            direct.counts,
            Counts {
                ref_words: 4,
                errors: 0
            }
        );
        assert!(!direct.used_diarization);

        let diarization = vec![turn(0, 1_000, "S0"), turn(1_000, 2_000, "S1")];
        let attributed =
            speaker_attributed_wer(&reference, &direct_result, Some(&diarization)).unwrap();
        assert_eq!(
            attributed.counts,
            Counts {
                ref_words: 4,
                errors: 0
            }
        );
        assert!(attributed.used_diarization);

        let wrong = result(vec![CapturedTranscript {
            index: 0,
            language: Some("en".into()),
            text: "good morning hello world".into(),
            words: vec![
                word("good", 100, 300),
                word("morning", 400, 700),
                word("hello", 1_100, 1_400),
                word("world", 1_500, 1_900),
            ],
            qa_utterances: Vec::new(),
        }]);
        let swapped = speaker_attributed_wer(&reference, &wrong, None).unwrap();
        assert_eq!(swapped.counts.ref_words, 4);
        assert_eq!(swapped.counts.errors, 4);
    }

    #[test]
    fn mixed_language_metrics_are_partitioned_by_language() {
        let mut english = segment("en", "café", Some("A"), Some(0), Some(1_000));
        english.words = Some(vec![crate::manifest::WordTiming {
            text: "café".into(),
            start_ms: 100,
            end_ms: 400,
        }]);
        let mut french = segment("fr", "bonjour", Some("B"), Some(1_000), Some(2_000));
        french.words = Some(vec![crate::manifest::WordTiming {
            text: "bonjour".into(),
            start_ms: 1_100,
            end_ms: 1_600,
        }]);
        let reference = reference(vec![english, french]);
        let result = result(vec![CapturedTranscript {
            index: 0,
            language: Some("en".into()),
            text: "café bonjour".into(),
            words: vec![word("café", 120, 420), word("bonjour", 1_120, 1_620)],
            qa_utterances: Vec::new(),
        }]);
        let timestamps = timestamp_accuracy_by_language(&reference, &result).unwrap();
        let english_words = timestamps["en"].summary().unwrap().words.unwrap();
        let french_words = timestamps["fr"].summary().unwrap().words.unwrap();
        assert_eq!(english_words.matched_words, 1);
        assert_eq!(french_words.matched_words, 1);
        assert_eq!(
            english_words.matched_words + french_words.matched_words,
            2,
            "timing errors must not be duplicated across languages"
        );
        let speaker = speaker_attributed_wer_by_language(&reference, &result, None).unwrap();
        assert_eq!(
            speaker["en"].counts,
            Counts {
                ref_words: 1,
                errors: 0
            }
        );
        assert_eq!(
            speaker["fr"].counts,
            Counts {
                ref_words: 1,
                errors: 0
            }
        );
        let total = speaker_attributed_wer(&reference, &result, None).unwrap();
        assert_eq!(
            total.counts,
            Counts {
                ref_words: 2,
                errors: 0
            }
        );
        assert_eq!(total.speakers, 2);
    }

    #[test]
    fn diarization_timestamps_compare_matched_turns() {
        let reference = reference(vec![
            segment("en", "hello", Some("A"), Some(0), Some(1_000)),
            segment("en", "world", Some("B"), Some(1_000), Some(2_000)),
        ]);
        let hypothesis = vec![turn(50, 1_100, "x"), turn(1_100, 2_000, "y")];
        let summary = diarization_timestamp_accuracy(&reference, &hypothesis)
            .unwrap()
            .summary()
            .unwrap();
        let turns = summary.turns.unwrap();
        assert_eq!(turns.matched_turns, 2);
        assert_eq!(turns.onset_mae_ms, 75.0);
        assert_eq!(turns.offset_mae_ms, 50.0);
    }
}
