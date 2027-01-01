//! Word-level ROVER voting across multiple ASR hypotheses.

use sap_domain::{
    ContestedSpan, LanguageSource, ModelProvenance, ModelStatus, Transcript, TranscriptStatus,
    Utterance, Word,
};

use crate::qa::{
    ConfidenceConfig, DEFAULT_QA_FLAG_THRESHOLD, QaScore, compute_three_way_from_margins,
    score_single_model_utterance, should_flag, two_way_score,
};
use crate::{
    TranscribeError, apply_language_review_flag, merge_language_evidence, merge_model_provenance,
};

/// Language codes supported by Qwen3-ASR.
pub const QWEN3_LANGUAGES: &[&str] = &[
    "ar", "cs", "da", "de", "el", "en", "es", "fa", "fi", "fil", "fr", "hi", "hu", "id", "it",
    "ja", "ko", "mk", "ms", "nl", "pl", "pt", "ro", "ru", "sv", "th", "tr", "vi", "yue", "zh",
];

/// Language codes supported by Parakeet-TDT 0.6B v3 (European languages only).
pub const PARAKEET_LANGUAGES: &[&str] = &[
    "bg", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hr", "hu", "it", "lt", "lv", "mt",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "uk",
];

/// Language codes supported by Whisper large-v3.
pub const WHISPER_LANGUAGES: &[&str] = &[
    "af", "am", "ar", "as", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "cs", "cy", "da",
    "de", "el", "en", "es", "et", "eu", "fa", "fi", "fo", "fr", "gl", "gu", "ha", "haw", "he",
    "hi", "hr", "ht", "hu", "hy", "id", "is", "it", "ja", "jw", "ka", "kk", "km", "kn", "ko", "la",
    "lb", "ln", "lo", "lt", "lv", "mg", "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "ne", "nl",
    "nn", "no", "oc", "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk", "sl", "sn", "so",
    "sq", "sr", "su", "sv", "sw", "ta", "te", "tg", "th", "tk", "tl", "tt", "uk", "ur", "uz", "vi",
    "yi", "yo", "yue", "zh",
];

/// A weighted ASR hypothesis together with the model's declared language support.
#[derive(Debug, Clone)]
pub struct WeightedHypothesis {
    /// Transcript produced by the model.
    pub transcript: Transcript,
    /// Voting weight for this model.
    pub weight: f32,
    /// Lowercase language codes the model supports, or `None` when unrestricted.
    pub supported_languages: Option<&'static [&'static str]>,
    /// Whether this backend/runtime emits calibrated per-word confidence.
    pub word_confidence_available: bool,
}

const LANGUAGE_ALIASES: &[(&str, &str)] =
    &[("cmn", "zh"), ("fil", "tl"), ("in", "id"), ("iw", "he")];

struct Vote {
    id: uuid::Uuid,
    text: String,
    normalized: String,
    weight: f32,
    confidence: Option<f32>,
    margin: f32,
    start_ms: u64,
    end_ms: u64,
    estimated: bool,
    glue_to_previous: bool,
}

struct TokenizedWord {
    word: Word,
    glue_to_previous: bool,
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

    fn winner(&self, model_total_weight: f32) -> Vote {
        let mut totals: Vec<(String, f32, f64, f64)> = Vec::new();
        for vote in &self.votes {
            let weighted_confidence = vote.confidence.map_or(0.0, |confidence| {
                f64::from(vote.weight) * f64::from(confidence)
            });
            let known_weight = if vote.confidence.is_some() {
                f64::from(vote.weight)
            } else {
                0.0
            };
            if let Some((_, weight, confidence_sum, confidence_weight)) = totals
                .iter_mut()
                .find(|(normalized, _, _, _)| normalized == &vote.normalized)
            {
                *weight += vote.weight;
                *confidence_sum += weighted_confidence;
                *confidence_weight += known_weight;
            } else {
                totals.push((
                    vote.normalized.clone(),
                    vote.weight,
                    weighted_confidence,
                    known_weight,
                ));
            }
        }
        let (normalized, total_weight, confidence_sum, confidence_weight) = totals
            .into_iter()
            .fold(
                None,
                |best: Option<(String, f32, f64, f64)>, current: (String, f32, f64, f64)| match best
                {
                    Some(best)
                        if best.1 > current.1
                            || (best.1 == current.1
                                && known_confidence(best.2, best.3)
                                    >= known_confidence(current.2, current.3)) =>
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
                    .then_with(|| compare_confidence(a.confidence, b.confidence))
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
        let support_weight = self
            .votes
            .iter()
            .filter(|vote| vote.normalized == normalized)
            .map(|vote| vote.weight)
            .sum::<f32>();
        let glued_weight = self
            .votes
            .iter()
            .filter(|vote| vote.normalized == normalized && vote.glue_to_previous)
            .map(|vote| vote.weight)
            .sum::<f32>();
        let glue_to_previous = match (glued_weight * 2.0).partial_cmp(&support_weight) {
            Some(std::cmp::Ordering::Greater) => true,
            Some(std::cmp::Ordering::Less) => false,
            _ => !representative
                .text
                .chars()
                .find(|character| character.is_alphanumeric())
                .is_some_and(is_space_separated_script),
        };
        Vote {
            id: representative.id,
            text: representative.text.clone(),
            normalized,
            weight: total_weight,
            confidence: (confidence_weight > 0.0)
                .then_some((confidence_sum / confidence_weight) as f32),
            margin: (total_weight / model_total_weight.max(f32::EPSILON)).clamp(0.0, 1.0),
            start_ms: timing.start_ms,
            end_ms: timing.end_ms,
            estimated: timing.estimated,
            glue_to_previous,
        }
    }
}

/// Merges transcripts with weighted word voting. Higher weights break ties toward
/// the preferred model (for example primary ASR over Whisper).
pub fn rover_vote(hypotheses: Vec<(Transcript, f32)>) -> Result<Transcript, TranscribeError> {
    rover_vote_hypotheses(
        hypotheses
            .into_iter()
            .map(|(transcript, weight)| WeightedHypothesis {
                transcript,
                weight,
                supported_languages: None,
                word_confidence_available: true,
            })
            .collect(),
    )
}

/// Merges weighted hypotheses with language-aware ROVER voting.
///
/// A model only votes when its declared languages include the consensus detected
/// language, and hypotheses are only merged within that language.
pub fn rover_vote_hypotheses(
    hypotheses: Vec<WeightedHypothesis>,
) -> Result<Transcript, TranscribeError> {
    rover_vote_hypotheses_with_threshold(hypotheses, DEFAULT_QA_FLAG_THRESHOLD)
}

/// Merges weighted hypotheses and flags utterances below `qa_flag_threshold`.
pub fn rover_vote_hypotheses_with_threshold(
    hypotheses: Vec<WeightedHypothesis>,
    qa_flag_threshold: f64,
) -> Result<Transcript, TranscribeError> {
    if !qa_flag_threshold.is_finite() || !(0.0..=1.0).contains(&qa_flag_threshold) {
        return Err(TranscribeError::new(
            "qa_flag_threshold must be between 0 and 1",
        ));
    }
    rover_vote_hypotheses_with_review(
        hypotheses,
        &ConfidenceConfig::default(),
        Some(qa_flag_threshold),
    )
}

/// Merges weighted hypotheses using per-model confidence calibration and an optional
/// request-level review threshold override.
///
/// Invented-text removal counts are deduplicated across hypotheses per field and
/// removal flags are unioned across matched contributing hypotheses.
pub fn rover_vote_hypotheses_with_review(
    hypotheses: Vec<WeightedHypothesis>,
    confidence_config: &ConfidenceConfig,
    qa_flag_threshold: Option<f64>,
) -> Result<Transcript, TranscribeError> {
    if let Some(threshold) = qa_flag_threshold
        && (!threshold.is_finite() || !(0.0..=1.0).contains(&threshold))
    {
        return Err(TranscribeError::new(
            "qa_flag_threshold must be between 0 and 1",
        ));
    }
    confidence_config.validate().map_err(TranscribeError::new)?;
    let agreement_threshold = qa_flag_threshold.unwrap_or(confidence_config.default.threshold);
    if hypotheses.is_empty() {
        return Err(TranscribeError::new("no ASR hypotheses were provided"));
    }
    let fallback_language = weighted_language(&hypotheses);
    let has_words = hypotheses
        .iter()
        .any(|hypothesis| !words(&hypothesis.transcript).is_empty());
    // Dedupe invented-text counts across merged hypotheses by taking the maximum per field.
    let mut invented = sap_domain::InventedTextRemovals::default();
    for hypothesis in &hypotheses {
        let counts = hypothesis.transcript.invented_text_removed;
        invented.prompt_echo = invented.prompt_echo.max(counts.prompt_echo);
        invented.subtitle_credit = invented.subtitle_credit.max(counts.subtitle_credit);
    }
    let mut preserved_reasons: Vec<sap_domain::FlagReason> = Vec::new();
    let mut provenance = Vec::new();
    let mut language_evidence = None;
    let mut inputs = Vec::with_capacity(hypotheses.len());
    for hypothesis in hypotheses {
        merge_language_evidence(
            &mut language_evidence,
            hypothesis.transcript.language_evidence.clone(),
        );
        if words(&hypothesis.transcript).is_empty() {
            merge_model_provenance(
                &mut provenance,
                skipped_provenance(
                    hypothesis.transcript.model_provenance,
                    "no recognized words",
                ),
            );
            continue;
        }
        if detected_language(&hypothesis.transcript).is_some_and(|language| {
            hypothesis
                .supported_languages
                .is_some_and(|supported| !language_supported(supported, &language))
        }) {
            merge_model_provenance(
                &mut provenance,
                skipped_provenance(
                    hypothesis.transcript.model_provenance,
                    "model does not support the detected language",
                ),
            );
            continue;
        }
        inputs.push(hypothesis);
    }
    if inputs.is_empty() {
        if has_words {
            return Err(TranscribeError::new(
                "no ASR hypothesis supported the detected language",
            ));
        }
        let mut transcript = Transcript {
            invented_text_removed: invented,
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence,
            status: TranscriptStatus::Final,
            language: fallback_language.clone(),
            utterances: Vec::new(),
            model_provenance: provenance,
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: fallback_language.into_iter().collect(),
        };
        apply_language_review_flag(&mut transcript);
        return Ok(transcript);
    }
    let language = weighted_language(&inputs);
    let target = language.as_deref().and_then(normalize_language);
    let mut matched = Vec::with_capacity(inputs.len());
    for hypothesis in inputs {
        let detected = detected_language(&hypothesis.transcript);
        let matches = match (detected.as_deref(), target.as_deref()) {
            (Some(detected), Some(target)) => detected == target,
            (None, Some(target)) => hypothesis
                .supported_languages
                .is_none_or(|supported| language_supported(supported, target)),
            (Some(_), None) => false,
            (None, None) => true,
        };
        if matches {
            // Flags are unioned across matched contributing hypotheses.
            for utterance in &hypothesis.transcript.utterances {
                for reason in &utterance.flag_reasons {
                    if matches!(
                        reason,
                        sap_domain::FlagReason::PromptEcho | sap_domain::FlagReason::SubtitleCredit
                    ) && !preserved_reasons.contains(reason)
                    {
                        preserved_reasons.push(*reason);
                    }
                }
            }
            merge_model_provenance(
                &mut provenance,
                hypothesis.transcript.model_provenance.iter().cloned(),
            );
            matched.push(hypothesis);
        } else {
            merge_model_provenance(
                &mut provenance,
                skipped_provenance(
                    hypothesis.transcript.model_provenance,
                    "hypothesis language did not match the consensus language",
                ),
            );
        }
    }
    let mut inputs = matched;
    if inputs.is_empty() {
        return Err(TranscribeError::new(
            "no ASR hypothesis matched the consensus language",
        ));
    }
    for hypothesis in &mut inputs {
        if !hypothesis.word_confidence_available {
            for utterance in &mut hypothesis.transcript.utterances {
                for word in &mut utterance.words {
                    word.confidence = None;
                }
            }
        }
    }
    let input_count = inputs.len();
    let single_model = (input_count == 1).then(|| {
        inputs.first().map_or_else(
            || ("unknown".to_owned(), false, Vec::new()),
            |hypothesis| {
                (
                    transcript_model_name(&hypothesis.transcript, &[]),
                    hypothesis.word_confidence_available,
                    hypothesis.transcript.warnings.clone(),
                )
            },
        )
    });
    let model_total_weight: f32 = inputs.iter().map(|hypothesis| hypothesis.weight).sum();
    let two_way_text = (input_count == 2).then(|| {
        (
            normalized_tokens(&inputs[0].transcript),
            normalized_tokens(&inputs[1].transcript),
        )
    });
    let timeline_end = inputs
        .iter()
        .flat_map(|hypothesis| hypothesis.transcript.utterances.iter())
        .map(|utterance| utterance.end_ms)
        .chain(
            inputs
                .iter()
                .flat_map(|hypothesis| words(&hypothesis.transcript))
                .map(|word| word.end_ms),
        )
        .max()
        .unwrap_or(0);
    let first = inputs.remove(0);
    let mut slots: Vec<Slot> = tokenized_words(&first.transcript)
        .into_iter()
        .map(|word| Slot {
            votes: vec![vote_from_word(&word, first.weight)],
        })
        .collect();
    for hypothesis in inputs {
        let incoming = tokenized_words(&hypothesis.transcript);
        let normalized: Vec<String> = incoming
            .iter()
            .map(|word| normalize(&word.word.text))
            .collect();
        let alignment = align(&slots, &normalized);
        let mut merged = Vec::with_capacity(slots.len().max(incoming.len()));
        let mut existing = 0_usize;
        for (old_index, new_index) in alignment {
            match (old_index, new_index) {
                (Some(old), Some(new)) => {
                    while existing < old {
                        merged.push(std::mem::replace(&mut slots[existing], empty_slot()));
                        existing += 1;
                    }
                    let mut slot = std::mem::replace(&mut slots[old], empty_slot());
                    slot.add(vote_from_word(&incoming[new], hypothesis.weight));
                    merged.push(slot);
                    existing = old + 1;
                }
                (None, Some(new)) => {
                    merged.push(Slot {
                        votes: vec![vote_from_word(&incoming[new], hypothesis.weight)],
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
    let mut unit_words: Vec<Word> = Vec::with_capacity(slots.len());
    let mut unit_margins: Vec<f64> = Vec::with_capacity(slots.len());
    let mut glues: Vec<bool> = Vec::with_capacity(slots.len());
    for slot in &slots {
        let winner = slot.winner(model_total_weight);
        unit_margins.push(f64::from(winner.margin));
        glues.push(winner.glue_to_previous);
        unit_words.push(Word {
            id: winner.id,
            start_ms: winner.start_ms,
            end_ms: winner.end_ms,
            text: winner.text.trim().to_owned(),
            confidence: winner.confidence,
            estimated: winner.estimated,
        });
    }
    place_estimated_words(&mut unit_words, timeline_end);
    enforce_monotonic_times(&mut unit_words);
    let unit_words = unit_words
        .into_iter()
        .zip(glues)
        .map(|(word, glue_to_previous)| TokenizedWord {
            word,
            glue_to_previous,
        })
        .collect();
    let (words_out, margins_out) = group_words(unit_words, unit_margins);
    let text = words_out
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let start_ms = words_out.first().map_or(0, |word| word.start_ms);
    let end_ms = words_out.last().map_or(0, |word| word.end_ms);
    let mut utterance = Utterance {
        id: uuid::Uuid::new_v4(),
        start_ms,
        end_ms,
        text,
        speaker: None,
        words: words_out,
        agreement_score: None,
        confidence_score: None,
        flagged_for_review: false,
        flag_reasons: Vec::new(),
        contested_spans: Vec::new(),
        keyterms: Vec::new(),
        echo: None,
        language: language.clone(),
        language_confidence: language.as_ref().map(|_| 1.0),
        language_source: language.as_ref().map(|_| LanguageSource::Detected),
    };
    if input_count >= 3 {
        let score = compute_three_way_from_margins(&margins_out);
        let spans = match &score {
            QaScore::ThreeWay {
                contested_spans, ..
            } => contested_spans
                .iter()
                .filter_map(|span| contested_span(span, &utterance.words))
                .collect(),
            QaScore::TwoWay { .. } => Vec::new(),
        };
        let flagged = should_flag(&score, agreement_threshold);
        utterance.agreement_score = Some(score.quality());
        utterance.flagged_for_review = flagged;
        utterance.flag_reasons = if flagged {
            vec![sap_domain::FlagReason::LowAgreement]
        } else {
            Vec::new()
        };
        utterance.contested_spans = spans;
    } else if input_count == 2 {
        let (reference, hypothesis) = two_way_text.unwrap_or_default();
        let score = two_way_score(&reference, &hypothesis);
        let flagged = should_flag(&score, agreement_threshold);
        utterance.agreement_score = Some(score.quality());
        utterance.flagged_for_review = flagged;
        utterance.flag_reasons = if flagged {
            vec![sap_domain::FlagReason::LowAgreement]
        } else {
            Vec::new()
        };
    } else {
        let fallback = ("unknown".to_owned(), false, Vec::new());
        let (model, capability, warnings) = single_model.as_ref().unwrap_or(&fallback);
        let review = score_single_model_utterance(
            &utterance,
            model,
            *capability,
            warnings,
            confidence_config,
            qa_flag_threshold,
        );
        utterance.confidence_score = review.confidence_score;
        utterance.flagged_for_review = review.flagged;
        utterance.flag_reasons = review.reasons;
        utterance.contested_spans = review
            .spans
            .iter()
            .filter_map(|span| contested_span(span, &utterance.words))
            .collect();
    }
    if !preserved_reasons.is_empty() {
        utterance.flagged_for_review = true;
        for reason in preserved_reasons {
            if !utterance.flag_reasons.contains(&reason) {
                utterance.flag_reasons.push(reason);
            }
        }
    }
    let mut transcript = Transcript {
        invented_text_removed: invented,
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        language_evidence,
        status: TranscriptStatus::Final,
        language: language.clone(),
        utterances: vec![utterance],
        model_provenance: provenance,
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        languages: Vec::new(),
    };
    apply_language_review_flag(&mut transcript);
    transcript.update_language_summary();
    Ok(transcript)
}

fn transcript_model_name(transcript: &Transcript, fallback: &[crate::ModelInfo]) -> String {
    transcript
        .model_provenance
        .iter()
        .find(|entry| {
            entry.purpose == sap_domain::ModelPurpose::Asr
                && entry.status == sap_domain::ModelStatus::Succeeded
        })
        .or_else(|| {
            transcript
                .model_provenance
                .iter()
                .find(|entry| entry.purpose == sap_domain::ModelPurpose::Asr)
        })
        .map(|entry| entry.model.clone())
        .or_else(|| fallback.first().map(|info| info.model.clone()))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn normalized_tokens(transcript: &Transcript) -> Vec<String> {
    tokenized_words(transcript)
        .into_iter()
        .map(|word| normalize(&word.word.text))
        .filter(|word| !word.is_empty())
        .collect()
}

pub(crate) fn contested_span(
    span: &crate::qa::ContestedSpan,
    words: &[Word],
) -> Option<ContestedSpan> {
    let slice = words.get(span.start_word_idx..=span.end_word_idx)?;
    let first = slice.first()?;
    let last = slice.last()?;
    let mut text = String::new();
    for word in slice {
        let trimmed = word.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !text.is_empty() && !joins_without_space(&text, trimmed, false) {
            text.push(' ');
        }
        text.push_str(trimmed);
    }
    Some(ContestedSpan {
        start_word: span.start_word_idx,
        end_word: span.end_word_idx,
        start_ms: first.start_ms,
        end_ms: last.end_ms,
        text,
        margin: span.margin,
    })
}

fn skipped_provenance(
    entries: impl IntoIterator<Item = ModelProvenance>,
    reason: &str,
) -> Vec<ModelProvenance> {
    entries
        .into_iter()
        .map(|mut entry| {
            if entry.status == ModelStatus::Succeeded {
                entry.status = ModelStatus::Skipped;
                entry.error = Some(reason.to_owned());
            }
            entry
        })
        .collect()
}
fn weighted_language(inputs: &[WeightedHypothesis]) -> Option<String> {
    let mut totals: Vec<(String, String, f32)> = Vec::new();
    for hypothesis in inputs {
        let Some(raw) = hypothesis
            .transcript
            .language
            .as_deref()
            .map(str::trim)
            .filter(|language| !language.is_empty())
        else {
            continue;
        };
        let Some(normalized) = normalize_language(raw) else {
            continue;
        };
        if let Some((_, _, total)) = totals
            .iter_mut()
            .find(|(candidate, _, _)| candidate == &normalized)
        {
            *total += hypothesis.weight;
        } else {
            totals.push((normalized, raw.to_owned(), hypothesis.weight));
        }
    }
    totals
        .into_iter()
        .fold(
            None,
            |best: Option<(String, String, f32)>, current| match best {
                Some(best) if best.2 >= current.2 => Some(best),
                _ => Some(current),
            },
        )
        .map(|(_, language, _)| language)
}

fn detected_language(transcript: &Transcript) -> Option<String> {
    transcript.language.as_deref().and_then(normalize_language)
}

pub(crate) fn normalize_language(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_ascii_lowercase().replace('_', "-");
    let primary = lowered.split('-').next().unwrap_or_default();
    if primary.is_empty() || matches!(primary, "auto" | "unknown") {
        return None;
    }
    let canonical = LANGUAGE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == primary)
        .map_or(primary, |(_, target)| *target);
    Some(canonical.to_owned())
}

pub(crate) fn language_supported(supported: &[&str], target: &str) -> bool {
    supported
        .iter()
        .any(|code| normalize_language(code).as_deref() == Some(target))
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

fn vote_from_word(token: &TokenizedWord, weight: f32) -> Vote {
    Vote {
        id: token.word.id,
        text: token.word.text.clone(),
        normalized: normalize(&token.word.text),
        weight,
        confidence: token.word.confidence,
        margin: 0.0,
        start_ms: token.word.start_ms,
        end_ms: token.word.end_ms,
        estimated: token.word.estimated,
        glue_to_previous: token.glue_to_previous,
    }
}

fn compare_votes(a: &Vote, b: &Vote) -> std::cmp::Ordering {
    a.weight
        .partial_cmp(&b.weight)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| compare_confidence(a.confidence, b.confidence))
}

fn known_confidence(sum: f64, weight: f64) -> f32 {
    if weight > 0.0 {
        (sum / weight) as f32
    } else {
        f32::NEG_INFINITY
    }
}

fn compare_confidence(a: Option<f32>, b: Option<f32>) -> std::cmp::Ordering {
    a.unwrap_or(f32::NEG_INFINITY)
        .total_cmp(&b.unwrap_or(f32::NEG_INFINITY))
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

fn tokenized_words(transcript: &Transcript) -> Vec<TokenizedWord> {
    words(transcript)
        .into_iter()
        .flat_map(|word| split_word(&word))
        .collect()
}

fn split_word(word: &Word) -> Vec<TokenizedWord> {
    if !word.text.chars().any(is_unspaced_char) {
        return vec![TokenizedWord {
            word: word.clone(),
            glue_to_previous: false,
        }];
    }
    let mut parts: Vec<(String, bool)> = Vec::new();
    let mut pending_space = false;
    for character in word.text.chars() {
        let Some((last, _)) = parts.last_mut() else {
            parts.push((character.to_string(), false));
            pending_space = character.is_whitespace();
            continue;
        };
        let last_alphanumeric = last.chars().find(|value| value.is_alphanumeric());
        let last_is_unspaced = last_alphanumeric.is_some_and(is_unspaced_char);
        let split = if is_unspaced_char(character) {
            last_alphanumeric.is_some()
        } else if character.is_alphanumeric() {
            !(last_alphanumeric.is_some() && !last_is_unspaced)
        } else {
            false
        };
        if split {
            parts.push((character.to_string(), !pending_space));
            pending_space = false;
        } else {
            last.push(character);
            if character.is_whitespace() {
                pending_space = true;
            } else if last_alphanumeric.is_none() {
                pending_space = false;
            }
        }
    }
    let count = parts.len();
    let total = u64::try_from(count).unwrap_or(u64::MAX);
    let span = word.end_ms.saturating_sub(word.start_ms);
    parts
        .into_iter()
        .enumerate()
        .map(|(index, (text, glue_to_previous))| {
            let offset = u64::try_from(index).unwrap_or(u64::MAX);
            let start_ms = word
                .start_ms
                .saturating_add(span.saturating_mul(offset) / total);
            let end_ms = if index + 1 == count {
                word.end_ms
            } else {
                word.start_ms
                    .saturating_add(span.saturating_mul(offset.saturating_add(1)) / total)
            };
            TokenizedWord {
                word: Word {
                    id: word.id,
                    start_ms,
                    end_ms: end_ms.max(start_ms),
                    text,
                    confidence: word.confidence,
                    estimated: word.estimated,
                },
                glue_to_previous,
            }
        })
        .collect()
}

fn group_words(units: Vec<TokenizedWord>, margins: Vec<f64>) -> (Vec<Word>, Vec<f64>) {
    struct Group {
        id: uuid::Uuid,
        start_ms: u64,
        end_ms: u64,
        text: String,
        confidence_sum: f64,
        confidence_count: f64,
        count: f32,
        margin_sum: f64,
        estimated: bool,
    }

    let mut groups: Vec<Group> = Vec::new();
    for (unit, margin) in units.into_iter().zip(margins) {
        let text = unit.word.text.trim();
        if text.is_empty() {
            continue;
        }
        let (known_confidence, known_count) = unit
            .word
            .confidence
            .map_or((0.0, 0.0), |confidence| (f64::from(confidence), 1.0));
        if let Some(group) = groups.last_mut()
            && joins_without_space(&group.text, text, unit.glue_to_previous)
        {
            group.text.push_str(text);
            group.end_ms = group.end_ms.max(unit.word.end_ms);
            group.confidence_sum += known_confidence;
            group.confidence_count += known_count;
            group.count += 1.0;
            group.margin_sum += margin;
            group.estimated &= unit.word.estimated;
            continue;
        }
        groups.push(Group {
            id: unit.word.id,
            start_ms: unit.word.start_ms,
            end_ms: unit.word.end_ms,
            text: text.to_owned(),
            confidence_sum: known_confidence,
            confidence_count: known_count,
            count: 1.0,
            margin_sum: margin,
            estimated: unit.word.estimated,
        });
    }
    groups
        .into_iter()
        .map(|group| {
            (
                Word {
                    id: group.id,
                    start_ms: group.start_ms,
                    end_ms: group.end_ms,
                    text: group.text,
                    confidence: (group.confidence_count > 0.0)
                        .then_some((group.confidence_sum / group.confidence_count) as f32),
                    estimated: group.estimated,
                },
                group.margin_sum / f64::from(group.count),
            )
        })
        .unzip()
}

pub(crate) fn joins_without_space(previous: &str, current: &str, glue_to_previous: bool) -> bool {
    if glue_to_previous {
        return true;
    }
    let previous_char = previous
        .chars()
        .rev()
        .find(|character| character.is_alphanumeric());
    let current_char = current
        .chars()
        .find(|character| character.is_alphanumeric());
    let joins_without_space =
        |character: char| is_unspaced_char(character) && !is_space_separated_script(character);
    match (previous_char, current_char) {
        (Some(previous), Some(current)) => {
            joins_without_space(previous) && joins_without_space(current)
        }
        (Some(previous), None) => joins_without_space(previous),
        (None, Some(current)) => joins_without_space(current),
        (None, None) => false,
    }
}

fn is_space_separated_script(character: char) -> bool {
    matches!(
        character,
        '\u{0E00}'..='\u{0EFF}' // Thai and Lao
            | '\u{0F00}'..='\u{0FFF}' // Tibetan
            | '\u{1000}'..='\u{109F}' // Myanmar
            | '\u{1780}'..='\u{17FF}' // Khmer
    )
}

fn is_unspaced_char(character: char) -> bool {
    matches!(
        character,
        '\u{0E00}'..='\u{0E7F}' // Thai
            | '\u{0E80}'..='\u{0EFF}' // Lao
            | '\u{0F00}'..='\u{0FFF}' // Tibetan
            | '\u{1000}'..='\u{109F}' // Myanmar
            | '\u{1780}'..='\u{17FF}' // Khmer
            | '\u{3040}'..='\u{30FF}' // Hiragana and Katakana
            | '\u{31F0}'..='\u{31FF}' // Katakana phonetic extensions
            | '\u{3400}'..='\u{4DBF}' // CJK extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK unified ideographs
            | '\u{F900}'..='\u{FAFF}' // CJK compatibility ideographs
            | '\u{FF66}'..='\u{FF9D}' // Halfwidth Katakana
            | '\u{20000}'..='\u{2FA1F}' // CJK extensions B-F
    )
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            },
            weight,
        )
    }

    #[test]
    fn all_empty_hypotheses_produce_an_empty_transcript() {
        let empty = |language: Option<&str>| {
            (
                Transcript {
                    invented_text_removed: Default::default(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    language_evidence: None,
                    status: TranscriptStatus::Final,
                    language: language.map(str::to_owned),
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    languages: Vec::new(),
                },
                1.0,
            )
        };
        let merged = rover_vote(vec![empty(Some("en")), empty(None)]).unwrap();
        assert_eq!(merged.status, TranscriptStatus::Final);
        assert_eq!(merged.language.as_deref(), Some("en"));
        assert!(merged.utterances.is_empty());
    }

    #[test]
    fn no_hypotheses_is_still_an_error() {
        assert!(rover_vote(vec![]).is_err());
    }

    #[test]
    fn empty_hypotheses_do_not_block_non_empty_ones() {
        let merged = rover_vote(vec![hypothesis(&[], 1.0), hypothesis(&["hello"], 1.0)]).unwrap();
        assert_eq!(merged.utterances[0].text, "hello");
    }

    #[test]
    fn non_empty_hypotheses_filtered_by_language_still_error() {
        let error = rover_vote_hypotheses(vec![weighted_hypothesis(
            &["你好"],
            1.0,
            Some("zh"),
            Some(&["en"]),
        )])
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("supported the detected language")
        );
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
    fn language_vote_populates_utterance_language_metadata() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["bonjour"], 1.0, Some("en")),
            hypothesis_with_language(&["bonjour"], 1.0, Some("fr")),
            hypothesis_with_language(&["bonjour"], 0.8, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("fr"));
        assert_eq!(merged.languages, vec!["fr".to_owned()]);
        assert_eq!(merged.utterances[0].language.as_deref(), Some("fr"));
        assert_eq!(
            merged.utterances[0].language_source,
            Some(sap_domain::LanguageSource::Detected)
        );
        assert_eq!(merged.utterances[0].language_confidence, Some(1.0));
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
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

    fn weighted_hypothesis(
        words: &[&str],
        weight: f32,
        language: Option<&str>,
        supported_languages: Option<&'static [&'static str]>,
    ) -> WeightedHypothesis {
        let (transcript, weight) = hypothesis_with_language(words, weight, language);
        WeightedHypothesis {
            transcript,
            weight,
            supported_languages,
            word_confidence_available: true,
        }
    }

    #[test]
    fn hypotheses_in_different_languages_are_not_merged() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["hello"], 2.0, Some("en")),
            hypothesis_with_language(&["bonjour"], 1.0, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("en"));
        assert_eq!(merged.utterances[0].text, "hello");
        assert_eq!(merged.utterances[0].words.len(), 1);
    }

    #[test]
    fn language_tags_with_regions_merge_with_their_base_language() {
        let merged = rover_vote_hypotheses(vec![
            weighted_hypothesis(&["我今天很焦虑"], 1.0, Some("zh-CN"), Some(QWEN3_LANGUAGES)),
            weighted_hypothesis(
                &["我今天感觉很焦虑"],
                0.8,
                Some("zh"),
                Some(WHISPER_LANGUAGES),
            ),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("zh-CN"));
        assert_eq!(merged.utterances[0].text, "我今天感觉很焦虑");
    }

    #[test]
    fn wrong_language_model_does_not_vote() {
        let merged = rover_vote_hypotheses(vec![
            weighted_hypothesis(
                &["我今天感觉很焦虑"],
                1.0,
                Some("zh"),
                Some(QWEN3_LANGUAGES),
            ),
            weighted_hypothesis(
                &["我今天感觉很焦虑"],
                0.8,
                Some("zh"),
                Some(WHISPER_LANGUAGES),
            ),
            weighted_hypothesis(
                &["Watching", "tender"],
                1.0,
                Some("en"),
                Some(PARAKEET_LANGUAGES),
            ),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("zh"));
        assert_eq!(merged.utterances[0].text, "我今天感觉很焦虑");
        assert!(
            merged.utterances[0]
                .words
                .iter()
                .all(|word| word.text != "Watching" && word.text != "tender")
        );
    }

    #[test]
    fn model_without_language_support_does_not_vote_in_unsupported_language() {
        let merged = rover_vote_hypotheses(vec![
            weighted_hypothesis(
                &["我今天感觉很焦虑"],
                1.0,
                Some("zh"),
                Some(QWEN3_LANGUAGES),
            ),
            weighted_hypothesis(&["Watching", "tender"], 2.0, None, Some(PARAKEET_LANGUAGES)),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("zh"));
        assert_eq!(merged.utterances[0].text, "我今天感觉很焦虑");
    }

    #[test]
    fn model_reporting_an_unsupported_language_is_ignored() {
        let merged = rover_vote_hypotheses(vec![
            weighted_hypothesis(&["你好"], 1.0, Some("zh"), Some(QWEN3_LANGUAGES)),
            weighted_hypothesis(
                &["Watching", "tender"],
                2.0,
                Some("zh"),
                Some(PARAKEET_LANGUAGES),
            ),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "你好");
    }

    #[test]
    fn missing_language_can_merge_when_model_supports_consensus_language() {
        let merged = rover_vote_hypotheses(vec![
            weighted_hypothesis(&["hello"], 1.0, Some("en"), Some(QWEN3_LANGUAGES)),
            weighted_hypothesis(&["world"], 2.0, None, Some(PARAKEET_LANGUAGES)),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("en"));
        assert_eq!(merged.utterances[0].text, "world");
    }

    #[test]
    fn mandarin_text_without_spaces_aligns_by_character() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["我今天感觉很焦虑"], 1.0, Some("zh")),
            hypothesis_with_language(&["我", "今天", "感觉很", "焦虑"], 1.0, Some("zh")),
            hypothesis_with_language(&["我今天感觉很焦绿"], 0.8, Some("zh")),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "我今天感觉很焦虑");
        assert_eq!(merged.utterances[0].words.len(), 1);
    }

    #[test]
    fn character_alignment_keeps_single_model_words_in_the_same_language() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["我今天很焦虑"], 1.0, Some("zh")),
            hypothesis_with_language(&["我今天感觉很焦虑"], 1.0, Some("zh")),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "我今天感觉很焦虑");
    }

    #[test]
    fn single_model_words_are_kept_within_the_same_language() {
        let merged = rover_vote_hypotheses(vec![
            weighted_hypothesis(&["hello"], 1.0, Some("en"), Some(QWEN3_LANGUAGES)),
            weighted_hypothesis(
                &["hello", "extra"],
                1.0,
                Some("en"),
                Some(WHISPER_LANGUAGES),
            ),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "hello extra");
    }

    #[test]
    fn mixed_cjk_and_latin_text_has_no_artificial_spaces() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["我用iPhone手机"], 1.0, Some("zh")),
            hypothesis_with_language(&["我用iPhone手机"], 0.8, Some("zh")),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "我用iPhone手机");

        let merged = rover_vote(vec![
            hypothesis_with_language(&["你好hello世界"], 1.0, Some("zh")),
            hypothesis_with_language(&["你好hello世界"], 0.8, Some("zh")),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "你好hello世界");
    }

    #[test]
    fn spaced_thai_and_lao_text_keeps_word_separators() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["ฉัน", "รัก", "เธอ"], 1.0, Some("th")),
            hypothesis_with_language(&["ฉัน", "รัก", "เธอ"], 0.8, Some("th")),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "ฉัน รัก เธอ");

        let merged = rover_vote(vec![
            hypothesis_with_language(&["ສະບາຍດີ", "ຄົນ"], 1.0, Some("lo")),
            hypothesis_with_language(&["ສະບາຍດີ", "ຄົນ"], 0.8, Some("lo")),
        ])
        .unwrap();
        assert_eq!(merged.utterances[0].text, "ສະບາຍດີ ຄົນ");
    }

    #[test]
    fn unrestricted_wrapper_keeps_missing_language_votes() {
        let merged = rover_vote(vec![
            hypothesis_with_language(&["bonjour", "monde"], 2.0, None),
            hypothesis_with_language(&["bonjour"], 0.5, Some("  ")),
            hypothesis_with_language(&["bonjour"], 0.5, Some("fr")),
        ])
        .unwrap();
        assert_eq!(merged.language.as_deref(), Some("fr"));
        assert_eq!(merged.utterances[0].text, "bonjour monde");
    }

    #[test]
    fn merges_language_evidence_and_preserves_low_score_review_flag() {
        let mut first = weighted_hypothesis(&["hello"], 1.0, Some("en"), None);
        first.transcript.language_evidence = Some(sap_domain::LanguageEvidence {
            allowed_mass: Some(0.95),
            fallback_used: false,
            low_score: false,
        });
        let mut second = weighted_hypothesis(&["hello"], 1.0, Some("en"), None);
        second.transcript.language_evidence = Some(sap_domain::LanguageEvidence {
            allowed_mass: Some(0.4),
            fallback_used: true,
            low_score: true,
        });
        let merged = rover_vote_hypotheses_with_threshold(vec![first, second], 0.7).unwrap();
        let evidence = merged.language_evidence.expect("evidence must be retained");
        assert_eq!(evidence.allowed_mass, Some(0.4));
        assert!(evidence.fallback_used);
        assert!(evidence.low_score);
        assert!(merged.utterances[0].flagged_for_review);
    }

    #[test]
    fn model_language_capabilities_cover_expected_languages() {
        for language in ["en", "zh", "hi", "ko"] {
            assert!(QWEN3_LANGUAGES.contains(&language), "qwen {language}");
            assert!(WHISPER_LANGUAGES.contains(&language), "whisper {language}");
        }
        for language in ["en", "fr", "de", "es", "ru"] {
            assert!(
                PARAKEET_LANGUAGES.contains(&language),
                "parakeet {language}"
            );
        }
        for language in ["zh", "hi", "ko"] {
            assert!(
                !PARAKEET_LANGUAGES.contains(&language),
                "parakeet {language}"
            );
        }
    }

    #[test]
    fn single_model_result_is_unscored() {
        let merged = rover_vote(vec![hypothesis(&["hello"], 1.0)]).unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.agreement_score, None);
        assert!(!utterance.flagged_for_review);
        assert!(utterance.contested_spans.is_empty());
    }

    #[test]
    fn single_surviving_model_is_unscored() {
        let merged = rover_vote(vec![hypothesis(&["hello"], 1.0), hypothesis(&[], 1.0)]).unwrap();
        assert_eq!(merged.utterances[0].agreement_score, None);
        assert!(!merged.utterances[0].flagged_for_review);
    }

    #[test]
    fn two_models_use_wer_and_custom_threshold() {
        let identical = rover_vote(vec![
            hypothesis(&["hello", "world"], 1.0),
            hypothesis(&["hello", "world"], 1.0),
        ])
        .unwrap();
        let utterance = &identical.utterances[0];
        assert!((utterance.agreement_score.unwrap() - 1.0).abs() < 1e-9);
        assert!(!utterance.flagged_for_review);
        assert!(utterance.contested_spans.is_empty());

        let dropped = rover_vote_hypotheses_with_threshold(
            vec![
                WeightedHypothesis {
                    transcript: hypothesis(&["hello", "world"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
                WeightedHypothesis {
                    transcript: hypothesis(&["hello"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
            ],
            0.4,
        )
        .unwrap();
        let utterance = &dropped.utterances[0];
        assert!((utterance.agreement_score.unwrap() - 0.5).abs() < 1e-9);
        assert!(!utterance.flagged_for_review);
    }

    #[test]
    fn three_models_score_by_margin_and_reduce_single_model_words() {
        let merged = rover_vote(vec![
            hypothesis(&["hello"], 1.0),
            hypothesis(&["hello", "extra"], 1.0),
            hypothesis(&["hello"], 1.0),
        ])
        .unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.text, "hello extra");
        let expected = (1.0 + 1.0 / 3.0) / 2.0;
        assert!((utterance.agreement_score.unwrap() - expected).abs() < 1e-6);
        assert!(utterance.flagged_for_review);
    }

    #[test]
    fn three_models_report_contested_spans_with_times() {
        let merged = rover_vote_hypotheses_with_threshold(
            vec![
                WeightedHypothesis {
                    transcript: hypothesis(&["hello", "alpha", "beta"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
                WeightedHypothesis {
                    transcript: hypothesis(&["hello"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
                WeightedHypothesis {
                    transcript: hypothesis(&["hello"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
            ],
            0.7,
        )
        .unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.text, "hello alpha beta");
        let expected = (1.0 + 1.0 / 3.0 + 1.0 / 3.0) / 3.0;
        assert!((utterance.agreement_score.unwrap() - expected).abs() < 1e-6);
        assert!(utterance.flagged_for_review);
        assert_eq!(utterance.contested_spans.len(), 1);
        let span = &utterance.contested_spans[0];
        assert_eq!(span.start_word, 1);
        assert_eq!(span.end_word, 2);
        assert_eq!(span.start_ms, 100);
        assert_eq!(span.end_ms, 300);
        assert_eq!(span.text, "alpha beta");
        assert!((span.margin - 1.0 / 3.0).abs() < 1e-6);
    }

    #[test]
    fn custom_threshold_changes_review_flag() {
        let hypotheses = || {
            vec![
                WeightedHypothesis {
                    transcript: hypothesis(&["hello", "alpha", "beta"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
                WeightedHypothesis {
                    transcript: hypothesis(&["hello"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
                WeightedHypothesis {
                    transcript: hypothesis(&["hello"], 1.0).0,
                    weight: 1.0,
                    supported_languages: None,
                    word_confidence_available: true,
                },
            ]
        };
        let strict = rover_vote_hypotheses_with_threshold(hypotheses(), 0.6).unwrap();
        let lenient = rover_vote_hypotheses_with_threshold(hypotheses(), 0.5).unwrap();
        assert!(strict.utterances[0].flagged_for_review);
        assert!(!lenient.utterances[0].flagged_for_review);
    }

    #[test]
    fn single_model_low_confidence_is_flagged_with_reason_and_spans() {
        let (mut transcript, weight) = hypothesis(&["hello", "brave", "world"], 1.0);
        transcript
            .model_provenance
            .push(sap_domain::ModelProvenance {
                model: "qwen3-asr".into(),
                version: "1.7b".into(),
                purpose: sap_domain::ModelPurpose::Asr,
                status: sap_domain::ModelStatus::Succeeded,
                error: None,
                manifest_id: None,
            });
        transcript.utterances[0].words[1].confidence = Some(0.2);
        transcript.utterances[0].words[2].confidence = Some(0.3);
        let merged = rover_vote(vec![(transcript, weight)]).unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.agreement_score, None);
        assert!(utterance.confidence_score.unwrap() < 0.6);
        assert!(utterance.flagged_for_review);
        assert_eq!(
            utterance.flag_reasons,
            vec![sap_domain::FlagReason::LowWordConfidence]
        );
        assert_eq!(utterance.contested_spans.len(), 1);
        assert_eq!(utterance.contested_spans[0].start_word, 1);
        assert_eq!(utterance.contested_spans[0].end_word, 2);
    }

    #[test]
    fn single_model_without_word_confidence_capability_is_unknown_not_certain() {
        let (mut transcript, weight) = hypothesis(&["hello", "world"], 1.0);
        transcript.utterances[0].end_ms = 1_000;
        transcript
            .model_provenance
            .push(sap_domain::ModelProvenance {
                model: "whisper-large-v3".into(),
                version: "large-v3".into(),
                purpose: sap_domain::ModelPurpose::Asr,
                status: sap_domain::ModelStatus::Succeeded,
                error: None,
                manifest_id: None,
            });
        transcript.utterances[0].words[0].confidence = Some(0.1);
        transcript.utterances[0].words[1].confidence = Some(0.1);
        let merged = rover_vote_hypotheses_with_review(
            vec![WeightedHypothesis {
                transcript,
                weight,
                supported_languages: None,
                word_confidence_available: false,
            }],
            &ConfidenceConfig::default(),
            None,
        )
        .unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.confidence_score, None);
        assert!(!utterance.flagged_for_review);
        assert_eq!(
            utterance.flag_reasons,
            vec![sap_domain::FlagReason::UnknownWordConfidence]
        );
        assert!(
            !utterance
                .flag_reasons
                .contains(&sap_domain::FlagReason::LowWordConfidence)
        );
        assert!(utterance.contested_spans.is_empty());
        assert!(utterance.words.iter().all(|word| word.confidence.is_none()));
    }

    #[test]
    fn single_model_unknown_confidence_flags_heavy_repetition() {
        let (transcript, weight) =
            hypothesis(&["thank", "you", "thank", "you", "thank", "you"], 1.0);
        let mut transcript = transcript;
        transcript.utterances[0].end_ms = 3_000;
        for word in &mut transcript.utterances[0].words {
            word.confidence = Some(1.0);
        }
        let merged = rover_vote_hypotheses_with_review(
            vec![WeightedHypothesis {
                transcript,
                weight,
                supported_languages: None,
                word_confidence_available: false,
            }],
            &ConfidenceConfig::default(),
            None,
        )
        .unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.confidence_score, None);
        assert!(utterance.flagged_for_review);
        assert!(
            utterance
                .flag_reasons
                .contains(&sap_domain::FlagReason::UnknownWordConfidence)
        );
        assert!(
            utterance
                .flag_reasons
                .contains(&sap_domain::FlagReason::Repetition)
        );
    }

    #[test]
    fn single_model_missing_words_confidence_stays_unknown_in_rover_output() {
        let (mut transcript, weight) = hypothesis(&["hello", "world"], 1.0);
        transcript
            .model_provenance
            .push(sap_domain::ModelProvenance {
                model: "qwen3-asr".into(),
                version: "1.7b".into(),
                purpose: sap_domain::ModelPurpose::Asr,
                status: sap_domain::ModelStatus::Succeeded,
                error: None,
                manifest_id: None,
            });
        for word in &mut transcript.utterances[0].words {
            word.confidence = None;
        }
        transcript.utterances[0].end_ms = 1_000;
        let merged = rover_vote(vec![(transcript, weight)]).unwrap();
        let utterance = &merged.utterances[0];
        assert_eq!(utterance.confidence_score, None);
        assert!(!utterance.flagged_for_review);
        assert_eq!(
            utterance.flag_reasons,
            vec![sap_domain::FlagReason::UnknownWordConfidence]
        );
        assert!(utterance.words.iter().all(|word| word.confidence.is_none()));
    }

    #[test]
    fn multi_model_unknown_word_confidence_stays_unknown() {
        let (mut first, first_weight) = hypothesis(&["hello"], 1.0);
        let (mut second, second_weight) = hypothesis(&["hello"], 1.0);
        first.utterances[0].words[0].confidence = None;
        second.utterances[0].words[0].confidence = None;
        let merged = rover_vote(vec![(first, first_weight), (second, second_weight)]).unwrap();
        let utterance = &merged.utterances[0];
        assert!(utterance.words.iter().all(|word| word.confidence.is_none()));
        assert_eq!(utterance.agreement_score, Some(1.0));
    }

    #[test]
    fn single_model_confidence_respects_threshold_override() {
        let make = || {
            let (mut transcript, weight) = hypothesis(&["hello", "world"], 1.0);
            transcript.utterances[0].end_ms = 1_000;
            transcript.utterances[0].words[0].confidence = Some(0.65);
            transcript.utterances[0].words[1].confidence = Some(0.65);
            vec![WeightedHypothesis {
                transcript,
                weight,
                supported_languages: None,
                word_confidence_available: true,
            }]
        };
        let strict = rover_vote_hypotheses_with_threshold(make(), 0.7).unwrap();
        assert!(strict.utterances[0].flagged_for_review);
        assert!(!strict.utterances[0].flag_reasons.is_empty());
        let lenient = rover_vote_hypotheses_with_threshold(make(), 0.5).unwrap();
        assert!(!lenient.utterances[0].flagged_for_review);
        assert!(lenient.utterances[0].flag_reasons.is_empty());
    }

    #[test]
    fn agreement_flags_carry_low_agreement_reason() {
        let merged = rover_vote(vec![
            hypothesis(&["hello"], 1.0),
            hypothesis(&["hello", "extra"], 1.0),
            hypothesis(&["hello"], 1.0),
        ])
        .unwrap();
        let utterance = &merged.utterances[0];
        assert!(utterance.flagged_for_review);
        assert_eq!(
            utterance.flag_reasons,
            vec![sap_domain::FlagReason::LowAgreement]
        );
        assert_eq!(utterance.confidence_score, None);
    }

    #[test]
    fn invalid_threshold_is_rejected() {
        assert!(rover_vote_hypotheses_with_threshold(vec![], -0.1).is_err());
        assert!(rover_vote_hypotheses_with_threshold(vec![], 1.5).is_err());
    }

    #[test]
    fn rover_preserves_invented_text_counts_and_flags() {
        let (mut transcript, weight) = hypothesis(&["hello"], 1.0);
        transcript.invented_text_removed = sap_domain::InventedTextRemovals {
            prompt_echo: 1,
            subtitle_credit: 2,
        };
        transcript.utterances[0].flagged_for_review = true;
        transcript.utterances[0]
            .flag_reasons
            .push(sap_domain::FlagReason::SubtitleCredit);
        let merged = rover_vote(vec![(transcript, weight)]).unwrap();
        assert_eq!(merged.invented_text_removed.subtitle_credit, 2);
        assert_eq!(merged.invented_text_removed.prompt_echo, 1);
        assert!(merged.utterances[0].flagged_for_review);
        assert!(
            merged.utterances[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::SubtitleCredit)
        );

        let (mut first, first_weight) = hypothesis(&["hello"], 1.0);
        let (mut second, second_weight) = hypothesis(&["hello"], 1.0);
        let counts = sap_domain::InventedTextRemovals {
            prompt_echo: 1,
            subtitle_credit: 2,
        };
        first.invented_text_removed = counts;
        second.invented_text_removed = counts;
        let merged = rover_vote(vec![(first, first_weight), (second, second_weight)]).unwrap();
        assert_eq!(merged.invented_text_removed.prompt_echo, 1);
        assert_eq!(merged.invented_text_removed.subtitle_credit, 2);
    }
}
