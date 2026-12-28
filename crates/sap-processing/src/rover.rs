//! Word-level ROVER voting across multiple ASR hypotheses.

use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};

use crate::TranscribeError;

struct Vote {
    id: uuid::Uuid,
    text: String,
    normalized: String,
    weight: f32,
    confidence: f32,
    start_ms: u64,
    end_ms: u64,
    estimated: bool,
}

struct Slot {
    votes: Vec<Vote>,
}

impl Slot {
    fn matches(&self, normalized: &str) -> bool {
        self.votes.iter().any(|vote| vote.normalized == normalized)
    }

    fn add(&mut self, vote: Vote) {
        self.votes.push(vote);
    }

    fn winner(&self) -> Vote {
        let mut totals: Vec<(String, f32, f32)> = Vec::new();
        for vote in &self.votes {
            if let Some((_, weight, confidence)) = totals
                .iter_mut()
                .find(|(normalized, _, _)| normalized == &vote.normalized)
            {
                *weight += vote.weight;
                *confidence += vote.confidence * vote.weight;
            } else {
                totals.push((
                    vote.normalized.clone(),
                    vote.weight,
                    vote.confidence * vote.weight,
                ));
            }
        }
        let (normalized, total_weight, weighted_confidence) = totals
            .into_iter()
            .fold(
                None,
                |best: Option<(String, f32, f32)>, current| match best {
                    Some(best)
                        if best.1 > current.1 || (best.1 == current.1 && best.2 >= current.2) =>
                    {
                        Some(best)
                    }
                    _ => Some(current),
                },
            )
            .expect("slot has votes");
        let representative = self
            .votes
            .iter()
            .filter(|vote| vote.normalized == normalized)
            .max_by(|a, b| {
                a.weight
                    .partial_cmp(&b.weight)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        a.confidence
                            .partial_cmp(&b.confidence)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
            })
            .expect("winner has representative");
        let timing = self
            .votes
            .iter()
            .filter(|vote| !vote.estimated && vote.normalized == normalized)
            .max_by(|a, b| compare_votes(a, b))
            .or_else(|| {
                self.votes
                    .iter()
                    .filter(|vote| !vote.estimated)
                    .max_by(|a, b| compare_votes(a, b))
            })
            .unwrap_or(representative);
        Vote {
            id: representative.id,
            text: representative.text.clone(),
            normalized,
            weight: total_weight,
            confidence: weighted_confidence / total_weight.max(f32::EPSILON),
            start_ms: timing.start_ms,
            end_ms: timing.end_ms,
            estimated: timing.estimated,
        }
    }
}

/// Merges transcripts with weighted word voting. Higher weights break ties toward
/// the preferred model (for example primary ASR over Whisper).
pub fn rover_vote(hypotheses: Vec<(Transcript, f32)>) -> Result<Transcript, TranscribeError> {
    if hypotheses.is_empty() {
        return Err(TranscribeError::new(
            "no ASR hypothesis contained recognized words",
        ));
    }
    let fallback_language = weighted_language(&hypotheses);
    let mut inputs = hypotheses
        .into_iter()
        .filter(|(transcript, _)| !words(transcript).is_empty())
        .collect::<Vec<_>>();
    if inputs.is_empty() {
        return Ok(Transcript {
            status: TranscriptStatus::Final,
            language: fallback_language,
            utterances: Vec::new(),
        });
    }
    let language = weighted_language(&inputs);
    let timeline_end = inputs
        .iter()
        .flat_map(|(transcript, _)| transcript.utterances.iter())
        .map(|utterance| utterance.end_ms)
        .chain(
            inputs
                .iter()
                .flat_map(|(transcript, _)| words(transcript))
                .map(|word| word.end_ms),
        )
        .max()
        .unwrap_or(0);
    let (first, first_weight) = inputs.remove(0);
    let mut slots: Vec<Slot> = words(&first)
        .into_iter()
        .map(|word| Slot {
            votes: vec![vote_from_word(&word, first_weight)],
        })
        .collect();
    for (transcript, weight) in inputs {
        let words = words(&transcript);
        let normalized: Vec<String> = words.iter().map(|word| normalize(&word.text)).collect();
        let alignment = align(&slots, &normalized);
        let mut merged = Vec::with_capacity(slots.len().max(words.len()));
        let mut existing = 0_usize;
        for (old_index, new_index) in alignment {
            match (old_index, new_index) {
                (Some(old), Some(new)) => {
                    while existing < old {
                        merged.push(std::mem::replace(&mut slots[existing], empty_slot()));
                        existing += 1;
                    }
                    let mut slot = std::mem::replace(&mut slots[old], empty_slot());
                    slot.add(vote_from_word(&words[new], weight));
                    merged.push(slot);
                    existing = old + 1;
                }
                (None, Some(new)) => {
                    merged.push(Slot {
                        votes: vec![vote_from_word(&words[new], weight)],
                    });
                }
                (Some(old), None) => {
                    merged.push(std::mem::replace(&mut slots[old], empty_slot()));
                    existing = old + 1;
                }
                (None, None) => {}
            }
        }
        while existing < slots.len() {
            merged.push(std::mem::replace(&mut slots[existing], empty_slot()));
            existing += 1;
        }
        slots = merged;
    }
    let mut words_out: Vec<Word> = slots
        .iter()
        .map(|slot| {
            let winner = slot.winner();
            Word {
                id: winner.id,
                start_ms: winner.start_ms,
                end_ms: winner.end_ms,
                text: winner.text.trim().to_owned(),
                confidence: Some(winner.confidence),
                estimated: winner.estimated,
            }
        })
        .collect();
    place_estimated_words(&mut words_out, timeline_end);
    enforce_monotonic_times(&mut words_out);
    let text = words_out
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let start_ms = words_out.first().map_or(0, |word| word.start_ms);
    let end_ms = words_out.last().map_or(0, |word| word.end_ms);
    Ok(Transcript {
        status: TranscriptStatus::Final,
        language,
        utterances: vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text,
            speaker: None,
            words: words_out,
        }],
    })
}

fn weighted_language(inputs: &[(Transcript, f32)]) -> Option<String> {
    let mut totals: Vec<(String, f32)> = Vec::new();
    for (transcript, weight) in inputs {
        let Some(language) = transcript
            .language
            .as_deref()
            .map(str::trim)
            .filter(|language| !language.is_empty())
        else {
            continue;
        };
        if let Some((_, total)) = totals
            .iter_mut()
            .find(|(candidate, _)| candidate == language)
        {
            *total += weight;
        } else {
            totals.push((language.to_owned(), *weight));
        }
    }
    totals
        .into_iter()
        .fold(None, |best: Option<(String, f32)>, current| match best {
            Some(best) if best.1 >= current.1 => Some(best),
            _ => Some(current),
        })
        .map(|(language, _)| language)
}

fn words(transcript: &Transcript) -> Vec<Word> {
    transcript
        .utterances
        .iter()
        .flat_map(|utterance| utterance.words.iter().cloned())
        .collect()
}

fn empty_slot() -> Slot {
    Slot { votes: Vec::new() }
}

fn vote_from_word(word: &Word, weight: f32) -> Vote {
    Vote {
        id: word.id,
        text: word.text.clone(),
        normalized: normalize(&word.text),
        weight,
        confidence: word.confidence.unwrap_or(1.0),
        start_ms: word.start_ms,
        end_ms: word.end_ms,
        estimated: word.estimated,
    }
}

fn compare_votes(a: &Vote, b: &Vote) -> std::cmp::Ordering {
    a.weight
        .partial_cmp(&b.weight)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| {
            a.confidence
                .partial_cmp(&b.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

fn place_estimated_words(words: &mut [Word], timeline_end: u64) {
    if words.iter().all(|word| word.estimated) {
        return;
    }
    let mut index = 0_usize;
    while index < words.len() {
        if !words[index].estimated {
            index += 1;
            continue;
        }
        let run_start = index;
        while index < words.len() && words[index].estimated {
            index += 1;
        }
        let run_end = index;
        let count = u64::try_from(run_end - run_start).unwrap_or(u64::MAX);
        let left = if run_start == 0 {
            0
        } else {
            words[run_start - 1].end_ms
        };
        let right = if run_end < words.len() {
            words[run_end].start_ms.max(left)
        } else {
            timeline_end.max(left)
        };
        let span = right - left;
        for (offset, word) in words[run_start..run_end].iter_mut().enumerate() {
            let offset = u64::try_from(offset).unwrap_or(u64::MAX);
            let start = left + span.saturating_mul(offset) / count.max(1);
            let end = left + span.saturating_mul(offset.saturating_add(1)) / count.max(1);
            word.start_ms = start;
            word.end_ms = end.max(start);
        }
    }
}

fn enforce_monotonic_times(words: &mut [Word]) {
    let mut previous_end = 0_u64;
    for word in words {
        word.end_ms = word.end_ms.max(word.start_ms);
        word.start_ms = word.start_ms.max(previous_end);
        word.end_ms = word.end_ms.max(word.start_ms);
        previous_end = word.end_ms;
    }
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn align(slots: &[Slot], incoming: &[String]) -> Vec<(Option<usize>, Option<usize>)> {
    let n = slots.len();
    let m = incoming.len();
    let mut dp = vec![vec![0_usize; m + 1]; n + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, value) in dp[0].iter_mut().enumerate() {
        *value = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let substitution =
                dp[i - 1][j - 1] + usize::from(!slots[i - 1].matches(&incoming[j - 1]));
            dp[i][j] = substitution.min(dp[i - 1][j] + 1).min(dp[i][j - 1] + 1);
        }
    }
    let mut result = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        if i > 0
            && j > 0
            && dp[i][j] == dp[i - 1][j - 1] + usize::from(!slots[i - 1].matches(&incoming[j - 1]))
        {
            result.push((Some(i - 1), Some(j - 1)));
            i -= 1;
            j -= 1;
        } else if i > 0 && dp[i][j] == dp[i - 1][j] + 1 {
            result.push((Some(i - 1), None));
            i -= 1;
        } else {
            result.push((None, Some(j - 1)));
            j -= 1;
        }
    }
    result.reverse();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hypothesis(words: &[&str], weight: f32) -> (Transcript, f32) {
        hypothesis_with_language(words, weight, Some("en"))
    }

    fn hypothesis_with_language(
        words: &[&str],
        weight: f32,
        language: Option<&str>,
    ) -> (Transcript, f32) {
        let words: Vec<Word> = words
            .iter()
            .enumerate()
            .map(|(index, word)| Word {
                id: uuid::Uuid::new_v4(),
                start_ms: index as u64 * 100,
                end_ms: (index + 1) as u64 * 100,
                text: (*word).to_owned(),
                confidence: Some(0.9),
                estimated: false,
            })
            .collect();
        (
            Transcript {
                status: TranscriptStatus::Final,
                language: language.map(str::to_owned),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: words.len() as u64 * 100,
                    text: words
                        .iter()
                        .map(|word| word.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                    speaker: None,
                    words,
                }],
            },
            weight,
        )
    }

    #[test]
    fn all_empty_hypotheses_produce_an_empty_transcript() {
        let empty = |language: Option<&str>| {
            (
                Transcript {
                    status: TranscriptStatus::Final,
                    language: language.map(str::to_owned),
                    utterances: Vec::new(),
                },
                1.0,
            )
        };
        let merged = rover_vote(vec![empty(Some("en")), empty(None)]).unwrap();
        assert_eq!(merged.language.as_deref(), Some("en"));
        assert!(merged.utterances.is_empty());
        assert!(rover_vote(Vec::new()).is_err());
    }

    #[test]
    fn language_ignores_empty_hypotheses_when_words_exist() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&[], 10.0, Some("en")),
            hypothesis_with_language(&["bonjour"], 1.0, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("fr"));
    }

    #[test]
    fn mixed_timestamps_stay_monotonic() {
        let mut first = hypothesis(&["good", "morning", "everyone"], 1.0);
        for (word, (start, end, confidence)) in first.0.utterances[0].words.iter_mut().zip([
            (0, 500, 0.99),
            (1_000, 1_500, 0.4),
            (1_712, 2_250, 0.99),
        ]) {
            word.start_ms = start;
            word.end_ms = end;
            word.confidence = Some(confidence);
        }
        let mut second = hypothesis(&["good", "morning", "everyone"], 1.0);
        for (word, (start, end, confidence)) in second.0.utterances[0].words.iter_mut().zip([
            (10_000, 10_240, 0.5),
            (10_240, 10_480, 0.99),
            (10_480, 10_800, 0.5),
        ]) {
            word.start_ms = start;
            word.end_ms = end;
            word.confidence = Some(confidence);
        }
        let merged = rover_vote(vec![first, second]).unwrap();
        let words = &merged.utterances[0].words;
        assert_eq!(words[1].start_ms, 10_240);
        assert_eq!(words[2].start_ms, 10_480);
        for pair in words.windows(2) {
            assert!(pair[0].start_ms <= pair[1].start_ms);
            assert!(pair[0].end_ms <= pair[1].start_ms);
        }
        assert!(words.iter().all(|word| word.start_ms <= word.end_ms));
    }

    #[test]
    fn majority_vote_corrects_one_hypothesis() {
        let merged = rover_vote(vec![
            hypothesis(&["hello", "word"], 1.0),
            hypothesis(&["hello", "world"], 1.0),
            hypothesis(&["hello", "world"], 0.8),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "hello world");
    }

    #[test]
    fn unconfirmed_insertion_is_kept() {
        let merged = rover_vote(vec![
            hypothesis(&["hello"], 1.0),
            hypothesis(&["hello", "extra"], 1.0),
            hypothesis(&["hello"], 1.0),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "hello extra");
    }

    #[test]
    fn supported_insertion_is_kept() {
        let merged = rover_vote(vec![
            hypothesis(&["hello"], 1.0),
            hypothesis(&["hello", "extra"], 1.0),
            hypothesis(&["hello", "extra"], 1.0),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "hello extra");
    }

    #[test]
    fn higher_weight_breaks_a_tie() {
        let merged = rover_vote(vec![
            hypothesis(&["hello", "word"], 2.0),
            hypothesis(&["hello", "world"], 1.0),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "hello word");
    }

    #[test]
    fn language_is_chosen_by_weighted_vote() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["bonjour"], 1.0, Some("en")),
            hypothesis_with_language(&["bonjour"], 1.0, Some("fr")),
            hypothesis_with_language(&["bonjour"], 0.8, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("fr"));
    }

    #[test]
    fn language_vote_ignores_missing_or_blank_labels() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["bonjour"], 2.0, None),
            hypothesis_with_language(&["bonjour"], 2.0, Some("  ")),
            hypothesis_with_language(&["bonjour"], 0.5, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("fr"));
    }

    #[test]
    fn language_tie_preserves_first_reported_language() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["bonjour"], 1.0, Some("en")),
            hypothesis_with_language(&["bonjour"], 1.0, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("en"));
    }

    fn timed_hypothesis(words: &[(&str, u64, u64, bool, f32)], weight: f32) -> (Transcript, f32) {
        let words: Vec<Word> = words
            .iter()
            .map(|(text, start_ms, end_ms, estimated, confidence)| Word {
                id: uuid::Uuid::new_v4(),
                start_ms: *start_ms,
                end_ms: *end_ms,
                text: (*text).to_owned(),
                confidence: Some(*confidence),
                estimated: *estimated,
            })
            .collect();
        let end_ms = words.iter().map(|word| word.end_ms).max().unwrap_or(0);
        (
            Transcript {
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms,
                    text: words
                        .iter()
                        .map(|word| word.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                    speaker: None,
                    words,
                }],
            },
            weight,
        )
    }

    #[test]
    fn timing_comes_from_a_model_with_real_timestamps() {
        let merged = rover_vote(vec![
            timed_hypothesis(&[("hello", 0, 7_500, true, 0.99)], 1.0),
            timed_hypothesis(&[("hello", 0, 1_000, false, 0.5)], 1.0),
        ])
        .unwrap();
        let word = &merged.utterances[0].words[0];
        assert_eq!((word.start_ms, word.end_ms), (0, 1_000));
        assert!(!word.estimated);
    }

    #[test]
    fn estimated_only_words_are_placed_between_neighbours() {
        let merged = rover_vote(vec![
            timed_hypothesis(
                &[
                    ("hello", 0, 3_000, true, 0.99),
                    ("there", 3_000, 6_000, true, 0.99),
                    ("world", 6_000, 9_000, true, 0.99),
                ],
                1.0,
            ),
            timed_hypothesis(&[("hello", 0, 500, false, 0.8)], 1.0),
            timed_hypothesis(&[("world", 2_000, 2_500, false, 0.8)], 1.0),
        ])
        .unwrap();
        let words = &merged.utterances[0].words;
        assert_eq!(words.len(), 3);
        assert_eq!((words[0].start_ms, words[0].end_ms), (0, 500));
        assert!(!words[0].estimated);
        assert_eq!((words[1].start_ms, words[1].end_ms), (500, 2_000));
        assert!(words[1].estimated);
        assert_eq!((words[2].start_ms, words[2].end_ms), (2_000, 2_500));
        assert!(!words[2].estimated);
    }

    #[test]
    fn estimated_only_consensus_stays_marked_estimated() {
        let merged = rover_vote(vec![timed_hypothesis(
            &[
                ("hello", 0, 500, true, 0.9),
                ("world", 500, 1_000, true, 0.9),
            ],
            1.0,
        )])
        .unwrap();
        assert!(merged.utterances[0].words.iter().all(|word| word.estimated));
        assert_eq!(merged.utterances[0].words[1].start_ms, 500);
    }

    #[test]
    fn output_word_times_never_go_backwards() {
        let merged = rover_vote(vec![
            timed_hypothesis(
                &[
                    ("hello", 0, 1_000, false, 0.9),
                    ("world", 2_000, 3_000, false, 0.9),
                ],
                2.0,
            ),
            timed_hypothesis(
                &[
                    ("hello", 0, 100, false, 0.9),
                    ("big", 100, 900, false, 0.9),
                    ("world", 900, 1_000, false, 0.9),
                ],
                1.0,
            ),
        ])
        .unwrap();
        let words = &merged.utterances[0].words;
        for pair in words.windows(2) {
            assert!(
                pair[0].end_ms <= pair[1].start_ms,
                "{} ends {} after {} starts {}",
                pair[0].text,
                pair[0].end_ms,
                pair[1].text,
                pair[1].start_ms
            );
        }
        for word in words {
            assert!(word.start_ms <= word.end_ms);
        }
    }
}
