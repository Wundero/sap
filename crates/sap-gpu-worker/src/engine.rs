//! Optional `transcribe-cpp` engine hosted inside the GPU child process.

#[cfg(any(test, feature = "engine"))]
use std::collections::{BTreeMap, BTreeSet};

#[cfg(any(test, feature = "engine"))]
use crate::protocol::ClipPolicy;
#[cfg(any(test, feature = "engine"))]
use sap_domain::{
    InventedTextRemovals, LanguageEvidence, Speaker, Transcript, TranscriptStatus, Utterance, Word,
};
#[cfg(any(test, feature = "engine"))]
use sap_processing::ExpectedLanguagesMode;
#[cfg(any(test, feature = "engine"))]
use uuid::Uuid;

/// How a model family can use `transcribe-cpp`'s batch entry point.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchStrategy {
    /// The library batches encoder/prefill and decode work.
    Batched,
    /// The library batches only the decoder; encoders run per utterance/clip.
    DecoderOnly,
    /// No batched path is known; clips run one at a time.
    SerialFallback,
}

/// Maps the loaded model architecture string to the batch strategy we rely on.
///
/// Uses `Model::arch()` from the loaded model rather than the manifest label.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn batch_strategy(architecture: Option<&str>) -> BatchStrategy {
    match architecture
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some(
            "qwen3_asr"
            | "qwen3-asr"
            | "parakeet"
            | "granite_speech"
            | "granite"
            | "granite_speech5_ctc"
            | "granite_speech_nar"
            | "voxtral"
            | "canary"
            | "canary_qwen"
            | "moonshine",
        ) => BatchStrategy::Batched,
        Some("cohere_asr" | "cohere-asr" | "cohere_v2" | "cohere-v2" | "cohere" | "whisper") => {
            BatchStrategy::DecoderOnly
        }
        Some(_) | None => BatchStrategy::SerialFallback,
    }
}

/// Groups clip indexes by identical policy while preserving first-seen order.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn batch_groups(policies: &[ClipPolicy]) -> Vec<Vec<usize>> {
    let mut groups: Vec<(ClipPolicy, Vec<usize>)> = Vec::new();
    for (index, policy) in policies.iter().enumerate() {
        if let Some((_, indexes)) = groups.iter_mut().find(|(existing, _)| existing == policy) {
            indexes.push(index);
        } else {
            groups.push((policy.clone(), vec![index]));
        }
    }
    groups.into_iter().map(|(_, indexes)| indexes).collect()
}

/// One segment row in engine-neutral form, used by pure transcript mapping tests.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SegmentRow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker_id: i32,
}

/// One word row in engine-neutral form, used by pure transcript mapping tests.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WordRow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub seg_index: i32,
    pub confidence: Option<f32>,
}

/// Engine-neutral transcript payload mapped into the canonical transcript.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EngineTranscript {
    pub text: String,
    pub language: Option<String>,
    pub language_allowed_mass: Option<f32>,
    pub language_fell_back: bool,
    pub segments: Vec<SegmentRow>,
    pub words: Vec<WordRow>,
}

/// Whether expected languages were requested and how the loaded model applies them.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ExpectedLanguagesContext {
    pub requested: bool,
    pub mode: ExpectedLanguagesMode,
    pub review_threshold: f32,
}

#[cfg(any(test, feature = "engine"))]
impl ExpectedLanguagesContext {
    /// Context for requests without an expected language list.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn none() -> Self {
        Self {
            requested: false,
            mode: ExpectedLanguagesMode::Unsupported,
            review_threshold: sap_processing::DEFAULT_EXPECTED_LANGUAGES_REVIEW_THRESHOLD,
        }
    }
}

/// Returns the allowed-languages list sent to the model, if the family uses it.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn expected_languages_for(
    policy: &ClipPolicy,
    mode: ExpectedLanguagesMode,
) -> Option<Vec<String>> {
    if mode == ExpectedLanguagesMode::Unsupported {
        return None;
    }
    policy
        .effective_expected_languages()
        .map(sap_processing::canonical_language_list)
}

/// Engine-neutral outcome variants for successful and degraded transcriptions.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EngineError {
    Aborted {
        message: String,
        partial: Option<Box<EngineTranscript>>,
    },
    OutputTruncated {
        message: String,
        partial: Option<Box<EngineTranscript>>,
    },
    OutputRepetition {
        message: String,
        partial: Option<Box<EngineTranscript>>,
    },
    InputTooShort(String),
    Other(String),
}

/// Runtime capability facts that decide how a clip's biasing inputs are applied.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BiasingSupport {
    pub vocabulary: bool,
    pub context_prompt: bool,
    pub sounds_like: bool,
    pub limits: sap_processing::KeytermLimits,
}

/// Biasing inputs actually sent to one model run, plus count-only warnings.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BiasingPlan {
    pub vocabulary: Vec<String>,
    pub sounds_like: Vec<(usize, String)>,
    pub prompt: Option<String>,
    pub warnings: Vec<String>,
}

#[cfg(any(test, feature = "engine"))]
fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        singular.to_owned()
    } else {
        plural.to_owned()
    }
}

#[cfg(any(test, feature = "engine"))]
fn folded(value: &str) -> String {
    value.trim().chars().flat_map(char::to_lowercase).collect()
}

#[cfg(any(test, feature = "engine"))]
const REDACTION_PLACEHOLDER: &str = "[redacted]";

#[cfg(any(test, feature = "engine"))]
fn folded_contains(haystack: &str, needle: &str) -> bool {
    let haystack = folded(haystack);
    let needle: String = folded(needle);
    !needle.is_empty() && haystack.contains(&needle)
}

#[cfg(any(test, feature = "engine"))]
fn replace_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    let needle_folded: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_folded.is_empty() {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut folded_chars = Vec::new();
    let mut origins = Vec::new();
    for (index, character) in chars.iter().enumerate() {
        for lower in character.to_lowercase() {
            folded_chars.push(lower);
            origins.push(index);
        }
    }
    let mut output = String::with_capacity(text.len());
    let mut copied = 0_usize;
    let mut position = 0_usize;
    while position + needle_folded.len() <= folded_chars.len() {
        let starts_at_char = position == 0 || origins[position] != origins[position - 1];
        let matches = starts_at_char
            && folded_chars[position..position + needle_folded.len()] == needle_folded[..];
        if matches {
            let start = origins[position];
            let end = origins[position + needle_folded.len() - 1] + 1;
            if start >= copied {
                for character in &chars[copied..start] {
                    output.push(*character);
                }
                output.push_str(replacement);
                copied = end;
                while position < folded_chars.len() && origins[position] < end {
                    position += 1;
                }
                continue;
            }
        }
        position += 1;
    }
    for character in &chars[copied..] {
        output.push(*character);
    }
    output
}

/// Removes policy keyterm, sounds-like, prompt, and hint text from a model error.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn sanitize_engine_error_message(message: &str, policy: &ClipPolicy) -> String {
    let mut secrets: Vec<&str> = Vec::new();
    secrets.extend(policy.keyterms.iter().map(String::as_str));
    for entry in &policy.sounds_like {
        secrets.push(entry.term.as_str());
        secrets.push(entry.spelling.as_str());
    }
    secrets.extend(policy.hints.iter().map(String::as_str));
    if let Some(prompt) = policy.prompt.as_deref() {
        secrets.push(prompt);
    }
    let mut secrets: Vec<&str> = secrets
        .into_iter()
        .map(str::trim)
        .filter(|secret| !secret.is_empty())
        .collect();
    secrets.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.chars().count()));
    let placeholder = if secrets
        .iter()
        .any(|secret| folded_contains(REDACTION_PLACEHOLDER, secret))
    {
        ""
    } else {
        REDACTION_PLACEHOLDER
    };
    let mut redacted = message.to_owned();
    for secret in secrets {
        redacted = replace_case_insensitive(&redacted, secret, placeholder);
    }
    redacted
}

/// Formats a redacted engine error, preserving raw OOM classification via a marker.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn format_engine_error_message(
    model_id: &str,
    raw_message: &str,
    policy: &ClipPolicy,
) -> String {
    let is_oom = sap_processing::is_out_of_memory_error(raw_message);
    let message = sanitize_engine_error_message(
        &format!("transcribe with '{model_id}': {raw_message}"),
        policy,
    );
    if is_oom {
        format!("{message}{}", sap_processing::OOM_ERROR_MARKER)
    } else {
        message
    }
}

/// Builds the model-safe vocabulary, sounds-like map, prompt, and warnings for one clip.
#[cfg(any(test, feature = "engine"))]
#[allow(clippy::too_many_lines)]
pub(crate) fn plan_biasing(
    policy: &ClipPolicy,
    model_id: &str,
    support: &BiasingSupport,
) -> BiasingPlan {
    let mut warnings = Vec::new();
    let keyterms_requested = !policy.keyterms.is_empty();
    if keyterms_requested && !support.vocabulary {
        warnings.push(format!(
            "{model_id} does not support keyterm biasing; keyterms ignored"
        ));
    }
    let prompt = match policy
        .prompt
        .as_deref()
        .filter(|prompt| !prompt.trim().is_empty())
    {
        Some(prompt) if support.context_prompt => Some(prompt.to_owned()),
        Some(_) => {
            warnings.push(format!(
                "{model_id} does not support prompts; prompt ignored"
            ));
            None
        }
        None => None,
    };

    let mut vocabulary = Vec::new();
    if support.vocabulary {
        let mut terms: Vec<String> = policy
            .keyterms
            .iter()
            .filter(|term| !term.trim().is_empty())
            .cloned()
            .collect();
        if support.limits.hints_as_vocabulary {
            terms.extend(
                policy
                    .hints
                    .iter()
                    .filter(|term| !term.trim().is_empty())
                    .cloned(),
            );
        }
        let total = terms.len();
        let mut dropped = 0_usize;
        for term in terms {
            if support
                .limits
                .max_term_bytes
                .is_some_and(|max| term.len() > max)
                || support
                    .limits
                    .max_terms
                    .is_some_and(|max| vocabulary.len() >= max)
            {
                dropped += 1;
                continue;
            }
            vocabulary.push(term);
        }
        if dropped > 0 {
            warnings.push(format!(
                "{model_id} keyterm vocabulary limit dropped {dropped} of {total} terms"
            ));
        }
    }

    let mut sounds_like: Vec<(usize, String)> = Vec::new();
    if support.vocabulary && !support.sounds_like && !policy.sounds_like.is_empty() {
        let count = policy.sounds_like.len();
        let noun = plural(count, "spelling", "spellings");
        warnings.push(format!(
            "{model_id} does not support sounds-like keyterm spellings; {count} {noun} ignored"
        ));
    }
    if support.vocabulary && support.sounds_like {
        let resolved: Vec<Option<usize>> = policy
            .sounds_like
            .iter()
            .map(|entry| vocabulary.iter().position(|term| term == &entry.term))
            .collect();
        let mut owners: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (entry, index) in policy.sounds_like.iter().zip(&resolved) {
            if let Some(index) = index {
                let key = folded(&entry.spelling);
                let indices = owners.entry(key).or_default();
                if !indices.contains(index) {
                    indices.push(*index);
                }
            }
        }
        let ambiguous: BTreeSet<String> = owners
            .into_iter()
            .filter(|(_, indices)| indices.len() > 1)
            .map(|(key, _)| key)
            .collect();
        let mut refused_ambiguous = BTreeSet::new();
        let mut dropped = 0_usize;
        for (entry, index) in policy.sounds_like.iter().zip(resolved) {
            let Some(index) = index else {
                dropped += 1;
                continue;
            };
            let key = folded(&entry.spelling);
            if ambiguous.contains(&key) {
                refused_ambiguous.insert(key);
                continue;
            }
            let too_long = support
                .limits
                .max_term_bytes
                .is_some_and(|max| entry.spelling.len() > max);
            let too_short = entry.spelling.chars().count() < 2;
            let at_limit = support
                .limits
                .max_sounds_like
                .is_some_and(|max| sounds_like.len() >= max);
            if too_long || too_short || at_limit {
                dropped += 1;
                continue;
            }
            if !sounds_like
                .iter()
                .any(|(existing, spelling)| *existing == index && folded(spelling) == key)
            {
                sounds_like.push((index, entry.spelling.clone()));
            }
        }
        if dropped > 0 {
            let noun = plural(dropped, "spelling", "spellings");
            warnings.push(format!(
                "{model_id} sounds-like vocabulary limit dropped {dropped} {noun}"
            ));
        }
        if !refused_ambiguous.is_empty() {
            warnings.push(format!(
                "{model_id} ambiguous sounds-like spellings ignored: {}",
                refused_ambiguous.len()
            ));
        }
    }

    BiasingPlan {
        vocabulary,
        sounds_like,
        prompt,
        warnings,
    }
}

#[cfg(any(test, feature = "engine"))]
/// Appends count-only biasing warnings once per transcript.
pub(crate) fn append_biasing_warnings(transcript: &mut Transcript, warnings: &[String]) {
    for warning in warnings {
        if !transcript.warnings.contains(warning) {
            transcript.warnings.push(warning.clone());
        }
    }
}

#[cfg(any(test, feature = "engine"))]
fn timestamp(value: i64) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

/// Computes mean token confidence for a word, ignoring unavailable (NaN) values.
///
/// Returns `None` when the token range is invalid or every token probability is
/// unavailable, so missing confidence is never coerced to `0.0` or `1.0`.
#[cfg(any(test, feature = "engine"))]
#[allow(clippy::cast_precision_loss)]
pub(crate) fn word_confidence(token_probs: &[f32], first_token: i32, n_tokens: i32) -> Option<f32> {
    let start = usize::try_from(first_token).ok()?;
    let count = usize::try_from(n_tokens).ok()?;
    if count == 0 {
        return None;
    }
    let end = start.checked_add(count)?;
    let probabilities = token_probs.get(start..end)?;
    let mut sum = 0.0_f32;
    let mut used = 0_usize;
    for probability in probabilities {
        if !probability.is_nan() {
            sum += *probability;
            used += 1;
        }
    }
    (used > 0).then_some(sum / used as f32)
}

#[cfg(any(test, feature = "engine"))]
fn canonical_word(word: &WordRow) -> Word {
    Word {
        id: Uuid::new_v4(),
        start_ms: timestamp(word.start_ms),
        end_ms: timestamp(word.end_ms),
        text: word.text.clone(),
        confidence: word.confidence,
        estimated: false,
    }
}

/// Maps engine segments/words to the canonical transcript structure.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn build_transcript(
    text: &str,
    language: Option<String>,
    fallback_language: Option<&str>,
    segments: &[SegmentRow],
    words: &[WordRow],
) -> Transcript {
    let mut utterances = Vec::new();
    if segments.is_empty() {
        if !text.is_empty() {
            let start_ms = words
                .iter()
                .map(|word| timestamp(word.start_ms))
                .min()
                .unwrap_or(0);
            let end_ms = words
                .iter()
                .map(|word| timestamp(word.end_ms))
                .max()
                .unwrap_or(start_ms);
            utterances.push(Utterance {
                id: Uuid::new_v4(),
                start_ms,
                end_ms,
                text: text.to_owned(),
                speaker: None,
                words: words.iter().map(canonical_word).collect(),
                agreement_score: None,
                confidence_score: None,
                flagged_for_review: false,
                flag_reasons: Vec::new(),
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: language
                    .clone()
                    .or_else(|| fallback_language.map(str::to_owned)),
                language_confidence: None,
                language_source: None,
            });
        }
    } else {
        for (index, segment) in segments.iter().enumerate() {
            let speaker = (segment.speaker_id > 0).then(|| Speaker {
                id: format!("speaker_{}", segment.speaker_id),
                external_id: None,
                name: None,
            });
            let segment_words = words
                .iter()
                .filter(|word| word.seg_index == i32::try_from(index).unwrap_or(i32::MAX))
                .map(canonical_word)
                .collect();
            utterances.push(Utterance {
                id: Uuid::new_v4(),
                start_ms: timestamp(segment.start_ms),
                end_ms: timestamp(segment.end_ms),
                text: segment.text.clone(),
                speaker,
                words: segment_words,
                agreement_score: None,
                confidence_score: None,
                flagged_for_review: false,
                flag_reasons: Vec::new(),
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: language
                    .clone()
                    .or_else(|| fallback_language.map(str::to_owned)),
                language_confidence: None,
                language_source: None,
            });
        }
    }
    Transcript {
        language_evidence: None,
        status: TranscriptStatus::Final,
        language: language.or_else(|| fallback_language.map(str::to_owned)),
        languages: Vec::new(),
        utterances,
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        invented_text_removed: InventedTextRemovals::default(),
    }
}

#[cfg(any(test, feature = "engine"))]
fn transcript_from_engine(data: EngineTranscript, fallback_language: Option<&str>) -> Transcript {
    build_transcript(
        &data.text,
        data.language,
        fallback_language,
        &data.segments,
        &data.words,
    )
}

#[cfg(any(test, feature = "engine"))]
fn empty_transcript(fallback_language: Option<&str>) -> Transcript {
    build_transcript("", None, fallback_language, &[], &[])
}

#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, Copy)]
struct RawLanguageEvidence {
    allowed_mass: Option<f32>,
    fell_back: bool,
}

#[cfg(any(test, feature = "engine"))]
fn degraded_transcript(
    partial: Option<Box<EngineTranscript>>,
    fallback_language: Option<&str>,
    warning: &str,
) -> (Transcript, Option<RawLanguageEvidence>) {
    let (mut transcript, raw) = partial.map_or_else(
        || (empty_transcript(fallback_language), None),
        |data| {
            let raw = Some(RawLanguageEvidence {
                allowed_mass: data.language_allowed_mass,
                fell_back: data.language_fell_back,
            });
            (transcript_from_engine(*data, fallback_language), raw)
        },
    );
    transcript.warnings.push(warning.to_owned());
    (transcript, raw)
}

#[cfg(any(test, feature = "engine"))]
fn apply_expected_language_outcome(
    mut transcript: Transcript,
    raw: Option<RawLanguageEvidence>,
    context: ExpectedLanguagesContext,
    model_id: &str,
) -> Transcript {
    if !context.requested {
        return transcript;
    }
    match context.mode {
        ExpectedLanguagesMode::Unsupported => transcript.warnings.push(format!(
            "{model_id} does not support expected_languages; expected_languages ignored"
        )),
        ExpectedLanguagesMode::Pick => {
            let Some(raw) = raw else {
                return transcript;
            };
            if raw.allowed_mass.is_none() && !raw.fell_back {
                return transcript;
            }
            let allowed_mass = raw.allowed_mass;
            let fallback_used = raw.fell_back;
            let low_score =
                fallback_used || allowed_mass.is_some_and(|mass| mass < context.review_threshold);
            transcript.language_evidence = Some(LanguageEvidence {
                allowed_mass,
                fallback_used,
                low_score,
            });
            sap_processing::apply_language_review_flag(&mut transcript);
        }
        ExpectedLanguagesMode::Script => {
            transcript.language_evidence = Some(LanguageEvidence::default());
        }
    }
    transcript
}

/// Maps an engine-neutral transcription outcome to a canonical transcript.
///
/// Truncated and repetition-stopped decodes keep their partial transcript (when
/// present) and succeed with a stable warning instead of failing or retrying
/// the job. Too-short input is an empty transcript. Genuine failures and
/// cancellation remain errors. Both single-clip and future batch paths should
/// call this function so degraded outcomes are handled identically.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn map_transcribe_result(
    result: Result<EngineTranscript, EngineError>,
    fallback_language: Option<&str>,
    context: ExpectedLanguagesContext,
    model_id: &str,
) -> Result<Transcript, String> {
    let (transcript, raw) = match result {
        Ok(data) => {
            let raw = Some(RawLanguageEvidence {
                allowed_mass: data.language_allowed_mass,
                fell_back: data.language_fell_back,
            });
            (transcript_from_engine(data, fallback_language), raw)
        }
        Err(EngineError::OutputTruncated { partial, .. }) => {
            degraded_transcript(partial, fallback_language, "output_truncated")
        }
        Err(EngineError::OutputRepetition { partial, .. }) => {
            degraded_transcript(partial, fallback_language, "output_repetition")
        }
        Err(EngineError::InputTooShort(_)) => (empty_transcript(fallback_language), None),
        Err(EngineError::Aborted { message, .. }) => {
            return Err(format!("transcription aborted: {message}"));
        }
        Err(EngineError::Other(message)) => return Err(message),
    };
    Ok(apply_expected_language_outcome(
        transcript, raw, context, model_id,
    ))
}

/// Maps a batch of engine-neutral outcomes through the shared single-clip mapping.
///
/// Truncated/repetition partials therefore succeed with their warning in batch
/// mode exactly like single-clip mode instead of failing the job.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn map_batch_results(
    results: Vec<Result<EngineTranscript, EngineError>>,
    fallback_languages: &[Option<&str>],
    context: ExpectedLanguagesContext,
    model_id: &str,
) -> Vec<Result<Transcript, String>> {
    results
        .into_iter()
        .enumerate()
        .map(|(index, result)| {
            let fallback = fallback_languages.get(index).copied().flatten();
            map_transcribe_result(result, fallback, context, model_id)
        })
        .collect()
}

#[cfg(feature = "engine")]
mod native {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::{
        BatchStrategy, BiasingPlan, BiasingSupport, EngineError, EngineTranscript,
        ExpectedLanguagesContext, SegmentRow, WordRow, append_biasing_warnings, batch_groups,
        batch_strategy, expected_languages_for, format_engine_error_message, map_batch_results,
        map_transcribe_result, plan_biasing, word_confidence,
    };
    use crate::child::{CancelHandle, Engine};
    use crate::protocol::{Clip, ClipPolicy, LoadedModel, ModelSpec};
    use sap_domain::Transcript;
    use sap_processing::ExpectedLanguagesMode;
    use transcribe_cpp::{
        Backend, Device, ExtSlot, Feature, ModelOptions, ParakeetVocabularyOptions, RunExtension,
        RunOptions, Session,
    };

    struct LoadedEngineModel {
        session: Session,
        strategy: BatchStrategy,
        expected_languages_mode: ExpectedLanguagesMode,
        expected_languages_threshold: f32,
        biasing: BiasingSupport,
    }

    /// `transcribe-cpp` engine. One session per loaded model; `transcribe-cpp`
    /// 0.6.0 serializes compute per model and permits one active run at a time.
    pub struct TranscribeCppEngine {
        models: Mutex<BTreeMap<String, LoadedEngineModel>>,
    }

    impl Default for TranscribeCppEngine {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TranscribeCppEngine {
        /// Creates an empty engine; backends initialize on the first load.
        #[must_use]
        pub fn new() -> Self {
            // Native warnings can quote skipped vocabulary terms; keep them out of logs.
            transcribe_cpp::disable_logging();
            Self {
                models: Mutex::new(BTreeMap::new()),
            }
        }
    }

    fn parse_backend(value: &str) -> Result<Backend, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Backend::Auto),
            "cpu" => Ok(Backend::Cpu),
            "cpu_accel" | "cpu-accel" => Ok(Backend::CpuAccel),
            "metal" => Ok(Backend::Metal),
            "vulkan" => Ok(Backend::Vulkan),
            "cuda" => Ok(Backend::Cuda),
            "rocm" => Ok(Backend::Rocm),
            other => Err(format!("unknown transcribe-cpp backend '{other}'")),
        }
    }

    fn select_device(selector: &str) -> Result<Device, String> {
        transcribe_cpp::init_backends_default()
            .map_err(|error| format!("initialize transcribe-cpp backends: {error}"))?;
        let devices = transcribe_cpp::devices();
        devices
            .into_iter()
            .find(|device| {
                device.name == selector
                    || device.description == selector
                    || device.device_id.as_deref() == Some(selector)
                    || device.device_uuid.as_deref() == Some(selector)
                    || device.index.is_some_and(|index| {
                        format!("{}:{index}", device.kind) == selector
                            || index.to_string() == selector
                    })
            })
            .ok_or_else(|| format!("transcribe-cpp device '{selector}' was not found"))
    }

    fn engine_transcript(result: &transcribe_cpp::Transcript) -> EngineTranscript {
        let token_probs: Vec<f32> = result.tokens.iter().map(|token| token.p).collect();
        let segments = result
            .segments
            .iter()
            .map(|segment| SegmentRow {
                start_ms: segment.t0_ms,
                end_ms: segment.t1_ms,
                text: segment.text.clone(),
                speaker_id: segment.speaker_id,
            })
            .collect();
        let words = result
            .words
            .iter()
            .map(|word| WordRow {
                start_ms: word.t0_ms,
                end_ms: word.t1_ms,
                text: word.text.clone(),
                seg_index: word.seg_index,
                confidence: word_confidence(&token_probs, word.first_token, word.n_tokens),
            })
            .collect();
        EngineTranscript {
            text: result.text.clone(),
            language: result.language.clone(),
            language_allowed_mass: result.language_allowed_mass,
            language_fell_back: result.language_fell_back,
            segments,
            words,
        }
    }

    fn engine_error(
        model_id: &str,
        error: transcribe_cpp::Error,
        policy: &ClipPolicy,
    ) -> EngineError {
        let format = |message: &str| format_engine_error_message(model_id, message, policy);
        match error {
            transcribe_cpp::Error::Aborted { message, partial } => EngineError::Aborted {
                message: format(&message),
                partial: partial.map(|transcript| Box::new(engine_transcript(&transcript))),
            },
            transcribe_cpp::Error::OutputTruncated { message, partial } => {
                EngineError::OutputTruncated {
                    message: format(&message),
                    partial: partial.map(|transcript| Box::new(engine_transcript(&transcript))),
                }
            }
            transcribe_cpp::Error::OutputRepetition { message, partial } => {
                EngineError::OutputRepetition {
                    message: format(&message),
                    partial: partial.map(|transcript| Box::new(engine_transcript(&transcript))),
                }
            }
            transcribe_cpp::Error::InputTooShort(message) => {
                EngineError::InputTooShort(format(&message))
            }
            other => EngineError::Other(format(&other.to_string())),
        }
    }

    fn decode_clip_pcm(clip: &Clip) -> Result<Vec<f32>, String> {
        if !clip.audio.len().is_multiple_of(4) {
            return Err("clip PCM byte length is not a multiple of 4".into());
        }
        Ok(clip
            .audio
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect())
    }

    fn run_options(
        clip: &Clip,
        expected_mode: ExpectedLanguagesMode,
        plan: &BiasingPlan,
        support: &BiasingSupport,
    ) -> RunOptions {
        let family = (support.sounds_like && !plan.sounds_like.is_empty()).then(|| {
            RunExtension::ParakeetVocabulary(ParakeetVocabularyOptions {
                boost: None,
                sounds_like: plan.sounds_like.clone(),
                contextual_terms: Vec::new(),
            })
        });
        RunOptions {
            language: clip.policy.language.clone(),
            prompt: plan.prompt.clone(),
            vocabulary: plan.vocabulary.clone(),
            family,
            allowed_languages: expected_languages_for(&clip.policy, expected_mode),
            ..RunOptions::default()
        }
    }

    fn engine_error_text(error: &EngineError) -> String {
        match error {
            EngineError::Aborted { message, .. }
            | EngineError::OutputTruncated { message, .. }
            | EngineError::OutputRepetition { message, .. }
            | EngineError::InputTooShort(message)
            | EngineError::Other(message) => message.clone(),
        }
    }

    fn transcribe_one(
        session: &mut Session,
        model_id: &str,
        clip: &Clip,
        pcm: &[f32],
        cancel: &CancelHandle,
        expected: ExpectedLanguagesContext,
        support: BiasingSupport,
    ) -> Result<Transcript, String> {
        let plan = plan_biasing(&clip.policy, model_id, &support);
        session.set_cancel_token(cancel);
        let outcome = session
            .run(pcm, &run_options(clip, expected.mode, &plan, &support))
            .map(|result| engine_transcript(&result))
            .map_err(|error| engine_error(model_id, error, &clip.policy));
        session.clear_cancel_token();
        let mut transcript =
            map_transcribe_result(outcome, clip.policy.language.as_deref(), expected, model_id)?;
        append_biasing_warnings(&mut transcript, &plan.warnings);
        Ok(transcript)
    }

    impl Engine for TranscribeCppEngine {
        fn load(&self, spec: &ModelSpec) -> Result<LoadedModel, String> {
            let mut backend = parse_backend(&spec.backend)?;
            let device = match spec
                .device
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(selector) => {
                    let device = select_device(selector)?;
                    if backend == Backend::Auto {
                        backend = match device.kind.as_str() {
                            "cpu" => Backend::Cpu,
                            "cuda" => Backend::Cuda,
                            "metal" => Backend::Metal,
                            "vulkan" => Backend::Vulkan,
                            "rocm" => Backend::Rocm,
                            other => return Err(format!("unsupported device kind '{other}'")),
                        };
                    }
                    Some(device)
                }
                None => None,
            };
            let options = ModelOptions {
                backend,
                device,
                ..ModelOptions::default()
            };
            let model = transcribe_cpp::Model::load_with(&spec.weights_path, &options).map_err(
                |error| {
                    format!(
                        "load model '{}' from {}: {error}",
                        spec.id,
                        spec.weights_path.display()
                    )
                },
            )?;
            let loaded = LoadedModel {
                id: spec.id.clone(),
                version: spec.version.clone(),
                precision: spec.precision.clone(),
                backend: Some(model.backend()),
                device: model.device().ok().map(|device| {
                    if device.description.is_empty() {
                        device.name
                    } else {
                        device.description
                    }
                }),
            };
            let arch = model.arch();
            let capabilities = model
                .capabilities()
                .map_err(|error| format!("read capabilities for '{}': {error}", spec.id))?;
            let expected_languages_mode = match capabilities.allowed_languages {
                transcribe_cpp::AllowedLanguages::Pick => ExpectedLanguagesMode::Pick,
                transcribe_cpp::AllowedLanguages::Script => ExpectedLanguagesMode::Script,
                transcribe_cpp::AllowedLanguages::None => ExpectedLanguagesMode::Unsupported,
            };
            let expected_languages_threshold =
                sap_processing::expected_languages_support(Some(&arch)).review_threshold;
            let mut limits = sap_processing::keyterm_limits(Some(&arch));
            limits.sounds_like = limits.sounds_like
                && model.accepts_ext(
                    ExtSlot::Run,
                    transcribe_cpp::sys::TRANSCRIBE_EXT_KIND_PARAKEET_VOCABULARY,
                );
            let biasing = BiasingSupport {
                vocabulary: model.supports(Feature::Vocabulary),
                context_prompt: model.supports(Feature::ContextPrompt),
                sounds_like: limits.sounds_like,
                limits,
            };
            let session = model
                .session()
                .map_err(|error| format!("open session for '{}': {error}", spec.id))?;
            let strategy = batch_strategy(Some(&arch));
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            models.insert(
                spec.id.clone(),
                LoadedEngineModel {
                    session,
                    strategy,
                    expected_languages_mode,
                    expected_languages_threshold,
                    biasing,
                },
            );
            drop(models);
            Ok(loaded)
        }

        fn unload(&self, model_id: &str) -> Result<(), String> {
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            models
                .remove(model_id)
                .map(|_| ())
                .ok_or_else(|| format!("model '{model_id}' is not loaded"))
        }

        #[allow(clippy::significant_drop_tightening)]
        fn transcribe(
            &self,
            model_id: &str,
            clip: &Clip,
            cancel: &CancelHandle,
        ) -> Result<Transcript, String> {
            let pcm = decode_clip_pcm(clip)?;
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let loaded = models
                .get_mut(model_id)
                .ok_or_else(|| format!("model '{model_id}' is not loaded"))?;
            let expected = ExpectedLanguagesContext {
                requested: clip.policy.effective_expected_languages().is_some(),
                mode: loaded.expected_languages_mode,
                review_threshold: loaded.expected_languages_threshold,
            };
            let biasing = loaded.biasing;
            transcribe_one(
                &mut loaded.session,
                model_id,
                clip,
                &pcm,
                cancel,
                expected,
                biasing,
            )
        }

        #[allow(clippy::too_many_lines, clippy::significant_drop_tightening)]
        fn transcribe_batch(
            &self,
            model_id: &str,
            clips: &[Clip],
            cancel: &CancelHandle,
        ) -> Vec<Result<Transcript, String>> {
            if clips.len() <= 1 {
                if let Some(clip) = clips.first() {
                    return vec![self.transcribe(model_id, clip, cancel)];
                }
                return Vec::new();
            }
            let mut results: Vec<Option<Result<Transcript, String>>> =
                (0..clips.len()).map(|_| None).collect();
            let mut pcms = Vec::with_capacity(clips.len());
            for (index, clip) in clips.iter().enumerate() {
                match decode_clip_pcm(clip) {
                    Ok(pcm) => pcms.push(Some(pcm)),
                    Err(message) => {
                        results[index] = Some(Err(message));
                        pcms.push(None);
                    }
                }
            }
            let policies: Vec<_> = clips.iter().map(|clip| clip.policy.clone()).collect();
            let groups = batch_groups(&policies);
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(loaded) = models.get_mut(model_id) else {
                return clips
                    .iter()
                    .map(|_| Err(format!("model '{model_id}' is not loaded")))
                    .collect();
            };
            let strategy = loaded.strategy;
            let expected_mode = loaded.expected_languages_mode;
            let expected_threshold = loaded.expected_languages_threshold;
            let biasing = loaded.biasing;
            for group in groups {
                let indexes: Vec<usize> = group
                    .into_iter()
                    .filter(|index| pcms.get(*index).is_some_and(Option::is_some))
                    .collect();
                if indexes.is_empty() {
                    continue;
                }
                let fallbacks: Vec<Option<&str>> = indexes
                    .iter()
                    .map(|index| clips[*index].policy.language.as_deref())
                    .collect();
                let expected = ExpectedLanguagesContext {
                    requested: clips[indexes[0]]
                        .policy
                        .effective_expected_languages()
                        .is_some(),
                    mode: expected_mode,
                    review_threshold: expected_threshold,
                };
                if strategy == BatchStrategy::SerialFallback || indexes.len() == 1 {
                    for index in indexes {
                        let clip = &clips[index];
                        let pcm = pcms[index].as_deref().unwrap_or(&[]);
                        results[index] = Some(transcribe_one(
                            &mut loaded.session,
                            model_id,
                            clip,
                            pcm,
                            cancel,
                            expected,
                            biasing,
                        ));
                    }
                    continue;
                }
                let pcm_refs: Vec<&[f32]> = indexes
                    .iter()
                    .map(|index| pcms[*index].as_deref().unwrap_or(&[]))
                    .collect();
                let group_policy = &clips[indexes[0]].policy;
                let plan = plan_biasing(group_policy, model_id, &biasing);
                let options = run_options(&clips[indexes[0]], expected_mode, &plan, &biasing);
                loaded.session.set_cancel_token(cancel);
                let outcome = loaded.session.run_batch(&pcm_refs, &options);
                loaded.session.clear_cancel_token();
                match outcome {
                    Ok(batch_results) => {
                        let mut batch_iter = batch_results.into_iter();
                        let mut mapped_outcomes = Vec::with_capacity(indexes.len());
                        for _ in &indexes {
                            let outcome = match batch_iter.next() {
                                Some(Ok(result)) => Ok(engine_transcript(&result)),
                                Some(Err(error)) => {
                                    Err(engine_error(model_id, error, group_policy))
                                }
                                None => Err(EngineError::Other(format!(
                                    "transcribe with '{model_id}': batch returned fewer results than clips"
                                ))),
                            };
                            mapped_outcomes.push(outcome);
                        }
                        let mut mapped =
                            map_batch_results(mapped_outcomes, &fallbacks, expected, model_id);
                        for transcript in mapped.iter_mut().flatten() {
                            append_biasing_warnings(transcript, &plan.warnings);
                        }
                        for (index, result) in indexes.iter().zip(mapped) {
                            results[*index] = Some(result);
                        }
                    }
                    Err(error) => {
                        let mapped_error = engine_error(model_id, error, group_policy);
                        let is_oom = sap_processing::is_out_of_memory_error(&engine_error_text(
                            &mapped_error,
                        ));
                        if is_oom || matches!(mapped_error, EngineError::Aborted { .. }) {
                            let mapped_outcomes =
                                indexes.iter().map(|_| Err(mapped_error.clone())).collect();
                            let mapped =
                                map_batch_results(mapped_outcomes, &fallbacks, expected, model_id);
                            for (index, result) in indexes.iter().zip(mapped) {
                                results[*index] = Some(result);
                            }
                        } else {
                            for index in indexes {
                                let clip = &clips[index];
                                let pcm = pcms[index].as_deref().unwrap_or(&[]);
                                results[index] = Some(transcribe_one(
                                    &mut loaded.session,
                                    model_id,
                                    clip,
                                    pcm,
                                    cancel,
                                    expected,
                                    biasing,
                                ));
                            }
                        }
                    }
                }
            }
            drop(models);
            results
                .into_iter()
                .map(|result| {
                    result.unwrap_or_else(|| {
                        Err(format!("transcribe with '{model_id}': missing clip result"))
                    })
                })
                .collect()
        }
    }
}

#[cfg(feature = "engine")]
pub use native::TranscribeCppEngine;

#[cfg(test)]
mod tests {
    use super::*;

    const PARTIAL_TEXT: &str = "partial";

    fn partial_transcript() -> EngineTranscript {
        EngineTranscript {
            text: PARTIAL_TEXT.into(),
            language: Some("en".into()),
            language_allowed_mass: None,
            language_fell_back: false,
            segments: Vec::new(),
            words: Vec::new(),
        }
    }

    fn support(
        architecture: Option<&str>,
        vocabulary: bool,
        context_prompt: bool,
        sounds_like: bool,
    ) -> BiasingSupport {
        let mut limits = sap_processing::keyterm_limits(architecture);
        limits.sounds_like = limits.sounds_like && sounds_like;
        BiasingSupport {
            vocabulary,
            context_prompt,
            sounds_like: limits.sounds_like,
            limits,
        }
    }

    fn parakeet_support() -> BiasingSupport {
        support(Some("parakeet"), true, false, true)
    }

    fn qwen_support() -> BiasingSupport {
        support(Some("qwen3_asr"), true, true, false)
    }

    fn cohere_support() -> BiasingSupport {
        support(Some("cohere_v2"), false, false, false)
    }

    #[test]
    fn parakeet_plan_excludes_hints_maps_sounds_like_and_drops_prompt() {
        let policy = ClipPolicy {
            language: Some("en".into()),
            prompt: Some("context".into()),
            keyterms: vec!["abattoir".into(), " ".into(), "CBT".into()],
            sounds_like: vec![
                sap_processing::KeytermSoundsLike {
                    term: "abattoir".into(),
                    spelling: "a bat war".into(),
                },
                sap_processing::KeytermSoundsLike {
                    term: "missing".into(),
                    spelling: "x y".into(),
                },
            ],
            hints: vec!["see BT".into()],
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&policy, "parakeet", &parakeet_support());
        assert_eq!(plan.vocabulary, vec!["abattoir", "CBT"]);
        assert_eq!(plan.sounds_like, vec![(0, "a bat war".to_owned())]);
        assert_eq!(plan.prompt, None);
        assert!(
            plan.warnings
                .contains(&"parakeet does not support prompts; prompt ignored".to_owned())
        );
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("sounds-like vocabulary limit dropped 1 spelling"))
        );
        for secret in ["abattoir", "a bat war", "CBT", "see BT", "context"] {
            assert!(
                plan.warnings
                    .iter()
                    .all(|warning| !warning.contains(secret)),
                "warnings leaked {secret}: {:?}",
                plan.warnings
            );
        }
    }

    #[test]
    fn unsupported_gpu_model_warns_without_echoing_terms_or_prompt() {
        let policy = ClipPolicy {
            prompt: Some("secret prompt".into()),
            keyterms: vec!["secret-term".into()],
            sounds_like: vec![sap_processing::KeytermSoundsLike {
                term: "secret-term".into(),
                spelling: "secret sound".into(),
            }],
            hints: vec!["secret hint".into()],
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&policy, "cohere_v2", &cohere_support());
        assert_eq!(plan.vocabulary, Vec::<String>::new());
        assert_eq!(plan.sounds_like, Vec::<(usize, String)>::new());
        assert_eq!(plan.prompt, None);
        assert_eq!(
            plan.warnings,
            vec![
                "cohere_v2 does not support keyterm biasing; keyterms ignored".to_owned(),
                "cohere_v2 does not support prompts; prompt ignored".to_owned(),
            ]
        );
        for warning in &plan.warnings {
            assert!(!warning.contains("secret"));
        }
    }

    #[test]
    fn qwen_plan_keeps_hints_prompt_and_skips_sounds_like() {
        let policy = ClipPolicy {
            prompt: Some("context".into()),
            keyterms: vec!["CBT".into(), " ".into()],
            sounds_like: vec![sap_processing::KeytermSoundsLike {
                term: "CBT".into(),
                spelling: "see BT".into(),
            }],
            hints: vec!["draft".into()],
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&policy, "qwen3_asr", &qwen_support());
        assert_eq!(plan.vocabulary, vec!["CBT", "draft"]);
        assert_eq!(plan.sounds_like, Vec::<(usize, String)>::new());
        assert_eq!(plan.prompt.as_deref(), Some("context"));
        assert_eq!(
            plan.warnings,
            vec![
                "qwen3_asr does not support sounds-like keyterm spellings; 1 spelling ignored"
                    .to_owned()
            ]
        );
        assert!(!plan.warnings[0].contains("CBT"));
        assert!(!plan.warnings[0].contains("see BT"));
    }

    #[test]
    fn supported_vocabulary_without_sounds_like_warns_and_keeps_terms() {
        let policy = ClipPolicy {
            keyterms: vec!["CBT".into()],
            sounds_like: vec![
                sap_processing::KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: "see BT".into(),
                },
                sap_processing::KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: "see bee tee".into(),
                },
            ],
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&policy, "whisper", &qwen_support());
        assert_eq!(plan.vocabulary, vec!["CBT"]);
        assert_eq!(plan.sounds_like, Vec::<(usize, String)>::new());
        assert_eq!(
            plan.warnings,
            vec![
                "whisper does not support sounds-like keyterm spellings; 2 spellings ignored"
                    .to_owned()
            ]
        );
    }

    #[test]
    fn ambiguous_sounds_like_spellings_are_refused_with_count_warning() {
        let policy = ClipPolicy {
            keyterms: vec!["abattoir".into(), "CBT".into()],
            sounds_like: vec![
                sap_processing::KeytermSoundsLike {
                    term: "abattoir".into(),
                    spelling: "a bat war".into(),
                },
                sap_processing::KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: " A BAT WAR ".into(),
                },
                sap_processing::KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: "see bee tee".into(),
                },
                sap_processing::KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: "see bee tee".into(),
                },
            ],
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&policy, "parakeet", &parakeet_support());
        assert_eq!(plan.sounds_like, vec![(1, "see bee tee".to_owned())]);
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("ambiguous sounds-like spellings ignored: 1")),
            "{:?}",
            plan.warnings
        );
        for warning in &plan.warnings {
            for secret in ["abattoir", "CBT", "a bat war", "A BAT WAR", "see bee tee"] {
                assert!(!warning.contains(secret), "{warning}");
            }
        }
    }

    #[test]
    fn engine_errors_redact_policy_text() {
        let policy = ClipPolicy {
            keyterms: vec!["SecretTerm".into()],
            sounds_like: vec![sap_processing::KeytermSoundsLike {
                term: "SecretTerm".into(),
                spelling: "Secret sound".into(),
            }],
            prompt: Some("Secret prompt".into()),
            hints: vec!["Secret hint".into()],
            ..ClipPolicy::default()
        };
        let sanitized = sanitize_engine_error_message(
            "native failure SecretTerm / Secret sound / Secret prompt / Secret hint",
            &policy,
        );
        assert_eq!(
            sanitized,
            "native failure [redacted] / [redacted] / [redacted] / [redacted]"
        );
        for secret in ["SecretTerm", "Secret sound", "Secret prompt", "Secret hint"] {
            assert!(!sanitized.contains(secret));
        }
        let normalized = sanitize_engine_error_message(
            "failure SECRETTERM / secret sound / SECRET PROMPT",
            &policy,
        );
        assert!(!normalized.to_ascii_lowercase().contains("secretterm"));
        assert!(!normalized.to_ascii_lowercase().contains("secret sound"));
        assert!(!normalized.to_ascii_lowercase().contains("secret prompt"));
    }

    #[test]
    fn redacted_oom_error_keeps_classification_without_leaking_policy_text() {
        let policy = ClipPolicy {
            keyterms: vec!["memory".into()],
            ..ClipPolicy::default()
        };
        let error = format_engine_error_message("parakeet", "CUDA out of memory", &policy);
        assert!(!error.to_ascii_lowercase().contains("memory"), "{error}");
        assert!(sap_processing::is_out_of_memory_error(&error), "{error}");
        assert!(error.contains(sap_processing::OOM_ERROR_MARKER), "{error}");

        let uppercase = format_engine_error_message("parakeet", "CUDA OUT OF MEMORY", &policy);
        assert!(
            !uppercase.to_ascii_lowercase().contains("memory"),
            "{uppercase}"
        );
        assert!(
            sap_processing::is_out_of_memory_error(&uppercase),
            "{uppercase}"
        );

        let one_char = ClipPolicy {
            keyterms: vec!["e".into()],
            ..ClipPolicy::default()
        };
        let error = format_engine_error_message("model", "CUDA out of memory", &one_char);
        assert!(!error.to_ascii_lowercase().contains('e'), "{error}");
        assert!(sap_processing::is_out_of_memory_error(&error), "{error}");
    }

    #[test]
    fn parakeet_truncates_terms_and_sound_limit_with_count_only_warnings() {
        let policy = ClipPolicy {
            keyterms: (0..130).map(|index| format!("term{index}")).collect(),
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&policy, "parakeet", &parakeet_support());
        assert_eq!(plan.vocabulary.len(), 128);
        assert_eq!(plan.vocabulary[0], "term0");
        assert_eq!(plan.vocabulary[127], "term127");
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("dropped 2 of 130 terms")),
            "{:?}",
            plan.warnings
        );
        for warning in &plan.warnings {
            assert!(!warning.contains("term0"));
        }

        let byte_policy = ClipPolicy {
            keyterms: vec!["é".repeat(65), "ok".into()],
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&byte_policy, "parakeet", &parakeet_support());
        assert_eq!(plan.vocabulary, vec!["ok"]);
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("dropped 1 of 2 terms")),
            "{:?}",
            plan.warnings
        );

        let sound_policy = ClipPolicy {
            keyterms: vec!["CBT".into()],
            sounds_like: (0..257)
                .map(|index| sap_processing::KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: format!("see bee tee {index}"),
                })
                .collect(),
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&sound_policy, "parakeet", &parakeet_support());
        assert_eq!(plan.sounds_like.len(), 256);
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("dropped 1 spelling")),
            "{:?}",
            plan.warnings
        );
    }

    #[test]
    fn no_keyterms_plan_leaves_vocabulary_empty_without_warnings() {
        let policy = ClipPolicy {
            language: Some("en".into()),
            ..ClipPolicy::default()
        };
        for support in [parakeet_support(), qwen_support(), cohere_support()] {
            let plan = plan_biasing(&policy, "model", &support);
            assert_eq!(plan.vocabulary, Vec::<String>::new());
            assert_eq!(plan.sounds_like, Vec::<(usize, String)>::new());
            assert_eq!(plan.prompt, None);
            assert_eq!(plan.warnings, Vec::<String>::new());
        }
        let prompt_only = ClipPolicy {
            prompt: Some("scene".into()),
            ..ClipPolicy::default()
        };
        let plan = plan_biasing(&prompt_only, "qwen3_asr", &qwen_support());
        assert_eq!(plan.prompt.as_deref(), Some("scene"));
        assert_eq!(plan.warnings, Vec::<String>::new());
    }

    #[test]
    fn biasing_warnings_append_once_without_duplicates() {
        let mut transcript = build_transcript("hello", None, None, &[], &[]);
        let warnings = vec!["model does not support prompts; prompt ignored".to_owned()];
        append_biasing_warnings(&mut transcript, &warnings);
        append_biasing_warnings(&mut transcript, &warnings);
        assert_eq!(transcript.warnings, warnings);
    }

    #[test]
    fn maps_segments_and_words_with_speaker_labels() {
        let transcript = build_transcript(
            "unused",
            None,
            Some("fr"),
            &[
                SegmentRow {
                    start_ms: -5,
                    end_ms: 1_200,
                    text: "bonjour".into(),
                    speaker_id: 2,
                },
                SegmentRow {
                    start_ms: 1_200,
                    end_ms: 2_000,
                    text: "monde".into(),
                    speaker_id: 0,
                },
            ],
            &[
                WordRow {
                    start_ms: 0,
                    end_ms: 500,
                    text: " bonjour".into(),
                    seg_index: 0,
                    confidence: Some(0.75),
                },
                WordRow {
                    start_ms: 1_300,
                    end_ms: 1_800,
                    text: " monde".into(),
                    seg_index: 1,
                    confidence: None,
                },
            ],
        );
        assert_eq!(transcript.language.as_deref(), Some("fr"));
        assert_eq!(transcript.utterances.len(), 2);
        let utterance_ids: Vec<_> = transcript.utterances.iter().map(|u| u.id).collect();
        assert!(utterance_ids.iter().all(|id| !id.is_nil()));
        assert_ne!(utterance_ids[0], utterance_ids[1]);
        let word_ids: Vec<_> = transcript
            .utterances
            .iter()
            .flat_map(|utterance| utterance.words.iter().map(|word| word.id))
            .collect();
        assert_eq!(word_ids.len(), 2);
        assert!(word_ids.iter().all(|id| !id.is_nil()));
        assert_ne!(word_ids[0], word_ids[1]);
        assert_eq!(transcript.utterances[0].start_ms, 0);
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_2"
        );
        assert_eq!(transcript.utterances[0].words.len(), 1);
        assert_eq!(transcript.utterances[0].words[0].confidence, Some(0.75));
        assert_eq!(transcript.utterances[1].words[0].text, " monde");
        assert_eq!(transcript.utterances[1].words[0].confidence, None);
        assert!(transcript.utterances[1].speaker.is_none());
    }

    #[test]
    fn falls_back_to_one_utterance_when_segments_are_absent() {
        let transcript = build_transcript(
            "hello world",
            Some("en".into()),
            Some("fr"),
            &[],
            &[
                WordRow {
                    start_ms: 100,
                    end_ms: 400,
                    text: "hello".into(),
                    seg_index: 0,
                    confidence: None,
                },
                WordRow {
                    start_ms: 400,
                    end_ms: 900,
                    text: "world".into(),
                    seg_index: 0,
                    confidence: None,
                },
            ],
        );
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].text, "hello world");
        assert_eq!(transcript.utterances[0].start_ms, 100);
        assert_eq!(transcript.utterances[0].end_ms, 900);
        assert_eq!(transcript.utterances[0].words.len(), 2);
        assert!(!transcript.utterances[0].id.is_nil());
        assert!(
            transcript.utterances[0]
                .words
                .iter()
                .all(|word| !word.id.is_nil())
        );
        assert_ne!(
            transcript.utterances[0].words[0].id,
            transcript.utterances[0].words[1].id
        );
    }

    #[test]
    fn empty_result_has_no_utterances() {
        let transcript = build_transcript("", None, None, &[], &[]);
        assert_eq!(transcript.utterances.len(), 0);
        assert!(transcript.language.is_none());
    }

    #[test]
    fn word_confidence_averages_available_token_probabilities() {
        let probs = [0.2, f32::NAN, 0.8, f32::NAN];
        let mean = word_confidence(&probs, 0, 3).unwrap();
        assert!((mean - 0.5).abs() < 1e-6);
        assert!((word_confidence(&probs, 2, 1).unwrap() - 0.8).abs() < 1e-6);
        assert_eq!(word_confidence(&probs, 1, 1), None);
        assert_eq!(word_confidence(&probs, 3, 1), None);
        assert_eq!(word_confidence(&[], 0, 1), None);
        assert_eq!(word_confidence(&probs, 0, 0), None);
        assert_eq!(word_confidence(&probs, -1, 1), None);
        assert_eq!(word_confidence(&probs, 0, 9), None);
    }

    #[test]
    fn output_truncated_with_partial_returns_transcript_and_warning() {
        let transcript = map_transcribe_result(
            Err(EngineError::OutputTruncated {
                message: "truncated".into(),
                partial: Some(Box::new(partial_transcript())),
            }),
            Some("fr"),
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap();
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].text, PARTIAL_TEXT);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.warnings, vec!["output_truncated".to_owned()]);
    }

    #[test]
    fn output_truncated_without_partial_returns_empty_transcript_and_warning() {
        let transcript = map_transcribe_result(
            Err(EngineError::OutputTruncated {
                message: "truncated".into(),
                partial: None,
            }),
            Some("fr"),
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap();
        assert_eq!(transcript.utterances.len(), 0);
        assert_eq!(transcript.language.as_deref(), Some("fr"));
        assert_eq!(transcript.warnings, vec!["output_truncated".to_owned()]);
    }

    #[test]
    fn output_repetition_with_partial_returns_transcript_and_warning() {
        let transcript = map_transcribe_result(
            Err(EngineError::OutputRepetition {
                message: "repeated".into(),
                partial: Some(Box::new(partial_transcript())),
            }),
            None,
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap();
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].text, PARTIAL_TEXT);
        assert_eq!(transcript.warnings, vec!["output_repetition".to_owned()]);
    }

    #[test]
    fn output_repetition_without_partial_returns_empty_transcript_and_warning() {
        let transcript = map_transcribe_result(
            Err(EngineError::OutputRepetition {
                message: "repeated".into(),
                partial: None,
            }),
            Some("de"),
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap();
        assert_eq!(transcript.utterances.len(), 0);
        assert_eq!(transcript.language.as_deref(), Some("de"));
        assert_eq!(transcript.warnings, vec!["output_repetition".to_owned()]);
    }

    #[test]
    fn input_too_short_returns_empty_transcript() {
        let transcript = map_transcribe_result(
            Err(EngineError::InputTooShort("too short".into())),
            Some("en"),
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap();
        assert_eq!(transcript.utterances.len(), 0);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.warnings.len(), 0);
    }

    #[test]
    fn aborted_and_genuine_errors_remain_errors() {
        let aborted_partial = map_transcribe_result(
            Err(EngineError::Aborted {
                message: "cancelled".into(),
                partial: Some(Box::new(partial_transcript())),
            }),
            None,
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap_err();
        assert!(aborted_partial.contains("aborted"), "{aborted_partial}");
        let aborted = map_transcribe_result(
            Err(EngineError::Aborted {
                message: "cancelled".into(),
                partial: None,
            }),
            None,
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap_err();
        assert!(aborted.contains("aborted"), "{aborted}");
        let genuine = map_transcribe_result(
            Err(EngineError::Other("boom".into())),
            None,
            ExpectedLanguagesContext::none(),
            "test",
        )
        .unwrap_err();
        assert_eq!(genuine, "boom");
    }

    #[test]
    fn successful_result_without_token_confidence_keeps_none() {
        let data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: None,
            language_fell_back: false,
            segments: Vec::new(),
            words: vec![WordRow {
                start_ms: 0,
                end_ms: 500,
                text: " hello".into(),
                seg_index: 0,
                confidence: word_confidence(&[f32::NAN], 0, 1),
            }],
        };
        let transcript =
            map_transcribe_result(Ok(data), None, ExpectedLanguagesContext::none(), "test")
                .unwrap();
        assert_eq!(transcript.utterances[0].words[0].confidence, None);
        assert_eq!(transcript.warnings.len(), 0);
        assert_eq!(transcript.language_evidence, None);
    }

    #[test]
    fn expected_languages_for_only_applies_to_supported_models_without_language_hint() {
        let policy = ClipPolicy {
            expected_languages: vec!["iw".into(), "EN-us".into(), "es_MX".into(), "he".into()],
            ..ClipPolicy::default()
        };
        assert_eq!(
            expected_languages_for(&policy, ExpectedLanguagesMode::Pick),
            Some(vec!["he".to_owned(), "en".to_owned(), "es".to_owned()])
        );
        assert_eq!(
            expected_languages_for(&policy, ExpectedLanguagesMode::Script),
            Some(vec!["he".to_owned(), "en".to_owned(), "es".to_owned()])
        );
        assert_eq!(
            expected_languages_for(&policy, ExpectedLanguagesMode::Unsupported),
            None
        );
        let with_language = ClipPolicy {
            language: Some("fr".into()),
            expected_languages: vec!["en".into()],
            ..ClipPolicy::default()
        };
        assert_eq!(
            expected_languages_for(&with_language, ExpectedLanguagesMode::Pick),
            None
        );
    }

    #[test]
    fn supported_pick_evidence_flags_low_allowed_mass() {
        let data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: Some(0.4),
            language_fell_back: false,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let context = ExpectedLanguagesContext {
            requested: true,
            mode: ExpectedLanguagesMode::Pick,
            review_threshold: 0.7,
        };
        let transcript = map_transcribe_result(Ok(data), None, context, "qwen3-asr").unwrap();
        let evidence = transcript.language_evidence.expect("pick evidence");
        assert_eq!(evidence.allowed_mass, Some(0.4));
        assert!(!evidence.fallback_used);
        assert!(evidence.low_score);
        assert!(transcript.utterances[0].flagged_for_review);
        assert_eq!(transcript.warnings.len(), 0);

        let data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: Some(0.95),
            language_fell_back: false,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let transcript = map_transcribe_result(Ok(data), None, context, "qwen3-asr").unwrap();
        let evidence = transcript.language_evidence.expect("pick evidence");
        assert!(!evidence.low_score);
        assert!(!transcript.utterances[0].flagged_for_review);
    }

    #[test]
    fn pick_with_ignored_language_list_or_short_input_omits_evidence() {
        let context = ExpectedLanguagesContext {
            requested: true,
            mode: ExpectedLanguagesMode::Pick,
            review_threshold: 0.7,
        };
        let data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: None,
            language_fell_back: false,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let transcript = map_transcribe_result(Ok(data), None, context, "qwen3-asr").unwrap();
        assert_eq!(transcript.language_evidence, None);
        assert!(!transcript.utterances[0].flagged_for_review);
        assert_eq!(transcript.warnings.len(), 0);

        let too_short = map_transcribe_result(
            Err(EngineError::InputTooShort("short".into())),
            None,
            context,
            "qwen3-asr",
        )
        .unwrap();
        assert_eq!(too_short.language_evidence, None);
        assert_eq!(too_short.utterances.len(), 0);

        let fallback_data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: None,
            language_fell_back: true,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let fallback =
            map_transcribe_result(Ok(fallback_data), None, context, "qwen3-asr").unwrap();
        let evidence = fallback.language_evidence.expect("fallback pick evidence");
        assert_eq!(evidence.allowed_mass, None);
        assert!(evidence.fallback_used);
        assert!(evidence.low_score);
    }

    #[test]
    fn script_evidence_has_no_mass_and_unsupported_model_warns() {
        let script_context = ExpectedLanguagesContext {
            requested: true,
            mode: ExpectedLanguagesMode::Script,
            review_threshold: 0.7,
        };
        let data = EngineTranscript {
            text: "hello".into(),
            language: None,
            language_allowed_mass: None,
            language_fell_back: false,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let transcript = map_transcribe_result(Ok(data), None, script_context, "parakeet").unwrap();
        assert_eq!(
            transcript.language_evidence,
            Some(LanguageEvidence::default())
        );
        assert_eq!(transcript.warnings.len(), 0);

        let unsupported = ExpectedLanguagesContext {
            requested: true,
            mode: ExpectedLanguagesMode::Unsupported,
            review_threshold: 0.7,
        };
        let data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: Some(0.1),
            language_fell_back: false,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let transcript = map_transcribe_result(Ok(data), None, unsupported, "canary").unwrap();
        assert_eq!(transcript.language_evidence, None);
        assert!(!transcript.utterances[0].flagged_for_review);
        assert_eq!(
            transcript.warnings,
            vec![
                "canary does not support expected_languages; expected_languages ignored".to_owned()
            ]
        );
    }

    #[test]
    fn no_expected_languages_context_leaves_evidence_and_flags_unchanged() {
        let data = EngineTranscript {
            text: "hello".into(),
            language: Some("en".into()),
            language_allowed_mass: Some(0.1),
            language_fell_back: true,
            segments: Vec::new(),
            words: Vec::new(),
        };
        let transcript =
            map_transcribe_result(Ok(data), None, ExpectedLanguagesContext::none(), "whisper")
                .unwrap();
        assert_eq!(transcript.language_evidence, None);
        assert_eq!(transcript.warnings.len(), 0);
        assert!(!transcript.utterances[0].flagged_for_review);
    }
    #[test]
    fn batch_strategy_covers_qwen_parakeet_cohere_whisper_and_unknown() {
        assert_eq!(batch_strategy(Some("qwen3_asr")), BatchStrategy::Batched);
        assert_eq!(batch_strategy(Some("parakeet")), BatchStrategy::Batched);
        assert_eq!(
            batch_strategy(Some("cohere_asr")),
            BatchStrategy::DecoderOnly
        );
        assert_eq!(
            batch_strategy(Some("cohere_v2")),
            BatchStrategy::DecoderOnly
        );
        assert_eq!(batch_strategy(Some("whisper")), BatchStrategy::DecoderOnly);
        assert_eq!(
            batch_strategy(Some("mystery")),
            BatchStrategy::SerialFallback
        );
        assert_eq!(batch_strategy(None), BatchStrategy::SerialFallback);
    }

    #[test]
    fn batch_groups_only_identical_policies_and_preserve_indexes() {
        let base = ClipPolicy {
            language: Some("en".into()),
            ..ClipPolicy::default()
        };
        let other = ClipPolicy {
            language: Some("de".into()),
            ..ClipPolicy::default()
        };
        let policies = [base.clone(), other, base.clone(), base];
        let groups = batch_groups(&policies);
        assert_eq!(groups, vec![vec![0, 2, 3], vec![1]]);
    }

    #[test]
    fn batch_truncated_or_repeated_clip_returns_transcript_and_warning() {
        let results = map_batch_results(
            vec![
                Err(EngineError::OutputTruncated {
                    message: "truncated".into(),
                    partial: Some(Box::new(partial_transcript())),
                }),
                Err(EngineError::OutputRepetition {
                    message: "repeated".into(),
                    partial: Some(Box::new(partial_transcript())),
                }),
                Ok(EngineTranscript {
                    text: "finished".into(),
                    language: Some("en".into()),
                    language_allowed_mass: None,
                    language_fell_back: false,
                    segments: Vec::new(),
                    words: Vec::new(),
                }),
            ],
            &[Some("fr"), Some("fr"), Some("en")],
            ExpectedLanguagesContext::none(),
            "test",
        );
        assert_eq!(results.len(), 3);
        let truncated = results[0].as_ref().expect("truncated clip must succeed");
        assert_eq!(truncated.utterances[0].text, PARTIAL_TEXT);
        assert_eq!(truncated.warnings, vec!["output_truncated".to_owned()]);
        let repeated = results[1].as_ref().expect("repeated clip must succeed");
        assert_eq!(repeated.utterances[0].text, PARTIAL_TEXT);
        assert_eq!(repeated.warnings, vec!["output_repetition".to_owned()]);
        assert_eq!(results[2].as_ref().unwrap().utterances[0].text, "finished");
    }
}
