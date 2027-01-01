//! Removes invented model output (prompt echoes and trailing subtitle credits).

use std::sync::OnceLock;

use sap_domain::{FlagReason, InventedTextRemovals, KeytermEntry, Transcript, Utterance};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::rewrite::{TextEdit, apply_utterance_edits};
use crate::{
    AudioInput, TranscribeError, TranscribePolicy, Transcriber, TranscriptionOutput,
    expand_keyterms, modes,
};

const PROMPT_ECHO_RULES_VERSION: u32 = 2;
const CREDITS_JSON: &str = include_str!("../data/subtitle_credits.json");

/// Stable identity version for invented-output filters.
///
/// It includes a hash of the embedded subtitle credit data so changing the data
/// file invalidates saved ASR segments.
#[must_use]
pub fn filter_identity_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let mut hasher = Sha256::new();
        hasher.update(PROMPT_ECHO_RULES_VERSION.to_le_bytes());
        hasher.update(CREDITS_JSON.as_bytes());
        let digest = hasher.finalize();
        let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("{PROMPT_ECHO_RULES_VERSION}-{hash}")
    })
}

const WRAPPER_PREFIXES: &[&str] = &[
    "vocabulary",
    "glossary",
    "hotwords",
    "hotword list",
    "terms",
    "keywords",
    "context",
    "prompt",
    "词汇",
    "詞彙",
    "词表",
    "詞表",
    "热词列表",
    "熱詞列表",
    "热词",
    "熱詞",
];

#[derive(Debug, Deserialize)]
struct CreditFile {
    #[allow(dead_code)]
    version: u32,
    credits: Vec<CreditEntry>,
}

#[derive(Debug, Deserialize)]
struct CreditEntry {
    #[allow(dead_code)]
    #[serde(default)]
    language: String,
    text: String,
    #[serde(default)]
    requires_no_speech_evidence: bool,
}

struct ParsedCredit {
    tokens: Vec<String>,
    requires_no_speech_evidence: bool,
}

fn parsed_credits() -> &'static [ParsedCredit] {
    static CREDITS: OnceLock<Vec<ParsedCredit>> = OnceLock::new();
    CREDITS.get_or_init(|| {
        let file: CreditFile =
            serde_json::from_str(CREDITS_JSON).expect("embedded subtitle credit data is valid");
        file.credits
            .into_iter()
            .map(|entry| ParsedCredit {
                tokens: credit_tokens(&entry.text)
                    .into_iter()
                    .map(|(_, token)| token)
                    .collect(),
                requires_no_speech_evidence: entry.requires_no_speech_evidence,
            })
            .filter(|credit| !credit.tokens.is_empty())
            .collect()
    })
}

fn is_combining(character: char) -> bool {
    matches!(character, '\u{0300}'..='\u{036F}')
}

fn is_han(character: char) -> bool {
    matches!(
        character,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2FA1F}'
    )
}

fn fold_char(character: char) -> Option<char> {
    if is_combining(character) {
        return None;
    }
    character
        .to_lowercase()
        .next()
        .map(|folded| if folded == 'ı' { 'i' } else { folded })
}

fn fold_text(text: &str) -> String {
    text.chars()
        .filter_map(fold_char)
        .map(|character| {
            let lower = character.to_lowercase().next().unwrap_or(character);
            if lower == 'ı' { 'i' } else { lower }
        })
        .collect()
}

/// Letter-or-digit runs with character offsets, matching Hex's credit logic.
fn credit_tokens(text: &str) -> Vec<(usize, String)> {
    let mut tokens = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (char_index, character) in text.chars().enumerate() {
        if is_han(character) {
            if let Some((start, token)) = current.take() {
                tokens.push((start, token));
            }
            tokens.push((char_index, fold_text(&character.to_string())));
        } else if character.is_alphanumeric() {
            let (_, token) = current.get_or_insert_with(|| (char_index, String::new()));
            if let Some(folded) = fold_char(character) {
                token.push(folded);
            }
        } else if is_combining(character) && current.is_some() {
            // Combining marks stay inside the word.
        } else if let Some((start, token)) = current.take() {
            tokens.push((start, token));
        }
    }
    if let Some((start, token)) = current {
        tokens.push((start, token));
    }
    tokens
}

fn is_separator(character: char) -> bool {
    matches!(character, ',' | ';' | '\n' | '，' | '；' | '、')
}

fn normalize_spoken(text: &str) -> String {
    text.split_whitespace()
        .filter_map(|word| {
            let word = word.trim_matches(|character: char| {
                character.is_ascii_punctuation()
                    || matches!(
                        character,
                        '，' | '。' | '？' | '！' | '；' | '：' | '、' | '[' | ']' | '【' | '】'
                    )
            });
            if word.is_empty() {
                return None;
            }
            let lowered = fold_text(word);
            Some(match lowered.as_str() {
                "zero" => "0".into(),
                "one" => "1".into(),
                "two" => "2".into(),
                "three" => "3".into(),
                "four" => "4".into(),
                "five" => "5".into(),
                "six" => "6".into(),
                "seven" => "7".into(),
                "eight" => "8".into(),
                "nine" => "9".into(),
                _ => lowered,
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_chunk(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|character| {
            if is_separator(character) {
                ' '
            } else {
                character
            }
        })
        .collect();
    normalize_spoken(&replaced)
}

fn strip_wrapper_prefix(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    for prefix in WRAPPER_PREFIXES {
        if let Some(rest) = trimmed
            .get(..prefix.len())
            .filter(|value| value.eq_ignore_ascii_case(prefix))
            .and_then(|_| trimmed.get(prefix.len()..))
            && let Some(after) = rest.trim_start().strip_prefix([':', '：'])
        {
            return Some(after.trim_start());
        }
    }
    None
}

fn matches_slice(candidate: &str, spaceless_han: bool, slice: &[String]) -> bool {
    candidate == slice.join(" ") || (spaceless_han && candidate == slice.concat())
}

fn is_repeated_term(candidate: &str, single: &str) -> bool {
    if single.is_empty() || candidate.chars().count() <= single.chars().count() {
        return false;
    }
    let (mut rest, mut count) = (candidate, 0_usize);
    while let Some(after) = rest.strip_prefix(single) {
        count += 1;
        if after.is_empty() {
            return count >= 2;
        }
        match after.strip_prefix(' ') {
            Some(next) => rest = next,
            None if single.chars().all(is_han) => rest = after,
            None => return false,
        }
    }
    false
}

/// Whether `text` is a whole-utterance prompt echo of the term list.
///
/// Only the complete term list, a run from its start or end of at least two
/// terms, or one term repeated twice or more counts. A single spoken term is kept.
#[must_use]
pub fn is_prompt_echo(text: &str, terms: &[String]) -> bool {
    if terms.is_empty() {
        return false;
    }
    let wrapped = strip_wrapper_prefix(text);
    let candidate = normalize_chunk(wrapped.unwrap_or(text));
    if candidate.is_empty() {
        return false;
    }
    if terms.len() == 1 {
        let single = &terms[0];
        return (wrapped.is_some() && candidate == *single) || is_repeated_term(&candidate, single);
    }
    if terms.iter().any(|term| is_repeated_term(&candidate, term)) {
        return true;
    }
    let spaceless_han = !candidate.contains(' ') && candidate.chars().any(is_han);
    if matches_slice(&candidate, spaceless_han, terms) {
        return true;
    }
    if terms.len() >= 3 {
        for length in 2..terms.len() {
            if matches_slice(&candidate, spaceless_han, &terms[..length])
                || matches_slice(&candidate, spaceless_han, &terms[terms.len() - length..])
            {
                return true;
            }
        }
    }
    false
}

/// Normalizes keyterm spellings into the prompt-echo term list.
#[must_use]
pub fn prompt_echo_terms(keyterms: Option<&[KeytermEntry]>) -> Vec<String> {
    expand_keyterms(keyterms)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|entry| {
            entry
                .split(is_separator)
                .map(normalize_chunk)
                .filter(|term| !term.is_empty())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn trim_credit_separators(text: &str) -> &str {
    text.trim_end_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                ',' | ';' | ':' | '-' | '–' | '—' | '，' | '；' | '：' | '、'
            )
    })
}

fn strip_credit_at_end(text: &str, no_speech_evidence: bool) -> Option<usize> {
    let tokens = credit_tokens(text);
    if tokens.is_empty() {
        return None;
    }
    let credits = parsed_credits();
    let mut end = tokens.len();
    loop {
        let mut removed = false;
        for credit in credits {
            let length = credit.tokens.len();
            if length <= end
                && (no_speech_evidence || !credit.requires_no_speech_evidence)
                && tokens[end - length..end]
                    .iter()
                    .map(|(_, token)| token)
                    .eq(credit.tokens.iter())
            {
                end -= length;
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }
    if end == tokens.len() {
        return None;
    }
    let char_start = tokens[end].0;
    let prefix: String = text.chars().take(char_start).collect();
    Some(trim_credit_separators(&prefix).chars().count())
}

fn add_flag(utterance: &mut Utterance, reason: FlagReason) {
    utterance.flagged_for_review = true;
    if !utterance.flag_reasons.contains(&reason) {
        utterance.flag_reasons.push(reason);
    }
}

fn remap_keyterms_after_trailing_delete(utterance: &mut Utterance, kept_chars: usize) {
    let kept = i32::try_from(kept_chars).unwrap_or(i32::MAX);
    utterance
        .keyterms
        .retain(|entry| entry.end_index <= kept && entry.start_index < entry.end_index);
}

fn filter_utterance(
    utterance: &mut Utterance,
    terms: &[String],
    no_speech_evidence: bool,
) -> InventedTextRemovals {
    let mut removals = InventedTextRemovals::default();
    if is_prompt_echo(&utterance.text, terms) {
        utterance.text.clear();
        utterance.words.clear();
        utterance.keyterms.clear();
        utterance.contested_spans.clear();
        add_flag(utterance, FlagReason::PromptEcho);
        removals.prompt_echo = 1;
        return removals;
    }
    if let Some(kept_chars) = strip_credit_at_end(&utterance.text, no_speech_evidence) {
        let total_chars = utterance.text.chars().count();
        apply_utterance_edits(utterance, &[TextEdit::new(kept_chars, total_chars, "")]);
        remap_keyterms_after_trailing_delete(utterance, kept_chars);
        add_flag(utterance, FlagReason::SubtitleCredit);
        removals.subtitle_credit = 1;
        if is_prompt_echo(&utterance.text, terms) {
            utterance.text.clear();
            utterance.words.clear();
            utterance.keyterms.clear();
            utterance.contested_spans.clear();
            add_flag(utterance, FlagReason::PromptEcho);
            removals.prompt_echo = 1;
        }
    }
    removals
}

/// Removes prompt echoes and trailing subtitle credits from every utterance.
///
/// Words, word times, contested spans, and keyterm positions are updated with
/// the text. Removals are flagged on utterances and counted on the transcript;
/// no transcript text is logged.
pub fn filter_transcript(
    transcript: &mut Transcript,
    keyterms: Option<&[KeytermEntry]>,
    no_speech_evidence: bool,
) -> InventedTextRemovals {
    let terms = prompt_echo_terms(keyterms);
    let mut total = InventedTextRemovals::default();
    for utterance in &mut transcript.utterances {
        let evidence = no_speech_evidence
            || utterance
                .flag_reasons
                .contains(&FlagReason::UncertainSpeechDetection);
        total.add(filter_utterance(utterance, &terms, evidence));
    }
    if !total.is_empty() {
        transcript.invented_text_removed.add(total);
        tracing::info!(
            prompt_echo = total.prompt_echo,
            subtitle_credit = total.subtitle_credit,
            "removed invented model output"
        );
    }
    total
}

/// Wraps a transcriber and removes invented model output from its raw segments.
pub struct FilteredTranscriber {
    inner: Box<dyn Transcriber>,
    enabled: bool,
}

impl FilteredTranscriber {
    /// Creates a filter wrapper; `false` leaves model output untouched.
    #[must_use]
    pub fn new(inner: Box<dyn Transcriber>, enabled: bool) -> Self {
        Self { inner, enabled }
    }

    fn apply(&self, mut transcript: Transcript, policy: &TranscribePolicy) -> Transcript {
        if self.enabled {
            let keyterms = modes::resolve(policy).keyterms;
            filter_transcript(&mut transcript, keyterms.as_deref(), false);
        }
        transcript
    }
}

#[async_trait::async_trait]
impl Transcriber for FilteredTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self.inner.transcribe(audio, policy).await?;
        Ok(self.apply(transcript, policy))
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self.inner.transcribe_tracked(audio, policy, stages).await?;
        Ok(self.apply(transcript, policy))
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self
            .inner
            .transcribe_with_boundaries(audio, policy, stages, speaker_boundaries_ms)
            .await?;
        Ok(self.apply(transcript, policy))
    }

    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        let mut output = self.inner.transcribe_output(audio, policy, stages).await?;
        output.transcript = self.apply(output.transcript, policy);
        Ok(output)
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self.inner.transcribe_source(url, policy).await?;
        Ok(self.apply(transcript, policy))
    }

    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "invented_text_filter",
            "version": filter_identity_version(),
            "enabled": self.enabled,
            "inner": self.inner.model_identity(),
        })
    }

    fn models(&self) -> Vec<crate::ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn crate::streaming::StreamingSession>, TranscribeError> {
        self.inner.open_stream(language).await
    }
}

#[cfg(test)]
mod tests {
    use sap_domain::{
        FlagReason, InventedTextRemovals, KeytermEntry, KeytermMatch, Speaker, Transcript,
        TranscriptStatus, Utterance, Word,
    };

    use super::*;
    use crate::{AudioInput, TranscribeError, TranscribePolicy, Transcriber, expand_keyterms};

    fn make_transcript(utterances: Vec<Utterance>) -> Transcript {
        Transcript {
            language_evidence: None,
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: InventedTextRemovals::default(),
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances,
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        }
    }

    fn utterance(text: &str, words: &[&str]) -> Utterance {
        let step = if words.is_empty() {
            0
        } else {
            1_000 / words.len() as u64
        };
        Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            text: text.into(),
            speaker: Some(Speaker {
                id: "spk_0".into(),
                external_id: None,
                name: None,
            }),
            words: words
                .iter()
                .enumerate()
                .map(|(index, word)| Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: index as u64 * step,
                    end_ms: (index as u64 + 1) * step,
                    text: (*word).into(),
                    confidence: Some(0.9),
                    estimated: false,
                })
                .collect(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            language: None,
            language_confidence: None,
            language_source: None,
            echo: None,
        }
    }

    fn keyterms(terms: &[&str]) -> Vec<KeytermEntry> {
        terms
            .iter()
            .map(|term| KeytermEntry::Plain((*term).into()))
            .collect()
    }

    #[test]
    fn prompt_echo_requires_whole_text_list_edge_run_or_repeated_term() {
        let terms = keyterms(&["alpha", "beta", "gamma"]);
        let expanded = expand_keyterms(Some(&terms)).unwrap();
        assert!(is_prompt_echo("alpha, beta, gamma", &expanded));
        assert!(is_prompt_echo("Alpha beta gamma.", &expanded));
        assert!(is_prompt_echo("alpha beta", &expanded));
        assert!(is_prompt_echo("beta gamma", &expanded));
        assert!(is_prompt_echo("alpha alpha", &expanded));
        assert!(is_prompt_echo("Vocabulary: alpha, beta", &expanded));

        assert!(!is_prompt_echo("alpha", &expanded));
        assert!(!is_prompt_echo("gamma", &expanded));
        assert!(!is_prompt_echo("beta", &expanded));
        assert!(!is_prompt_echo("alpha beta delta", &expanded));
        assert!(!is_prompt_echo("the alpha beta report", &expanded));
        assert!(!is_prompt_echo("", &expanded));

        let two = expand_keyterms(Some(&keyterms(&["alpha", "beta"]))).unwrap();
        assert!(is_prompt_echo("alpha beta", &two));
        assert!(!is_prompt_echo("alpha", &two));
        assert!(!is_prompt_echo("beta", &two));
    }

    #[test]
    fn prompt_echo_filter_flags_and_removes_whole_utterance_without_touching_real_speech() {
        let mut echo = utterance("alpha alpha", &["alpha", " alpha"]);
        echo.keyterms = vec![KeytermMatch {
            key: "alpha".into(),
            value: "alpha".into(),
            start_index: 0,
            end_index: 5,
            confidence: 1.0,
            replaced: false,
        }];
        let real = utterance("the alpha report", &["the", " alpha", " report"]);
        let mut transcript = make_transcript(vec![echo, real]);
        let removed = filter_transcript(&mut transcript, Some(&keyterms(&["alpha"])), false);
        assert_eq!(
            removed,
            InventedTextRemovals {
                prompt_echo: 1,
                subtitle_credit: 0
            }
        );
        assert_eq!(transcript.invented_text_removed, removed);
        let removed_utterance = &transcript.utterances[0];
        assert!(removed_utterance.text.is_empty());
        assert!(removed_utterance.words.is_empty());
        assert!(removed_utterance.keyterms.is_empty());
        assert!(removed_utterance.flagged_for_review);
        assert!(
            removed_utterance
                .flag_reasons
                .contains(&FlagReason::PromptEcho)
        );
        assert_eq!(transcript.utterances[1].text, "the alpha report");
        assert_eq!(transcript.utterances[1].words.len(), 3);
        assert!(!transcript.utterances[1].flagged_for_review);
    }

    #[test]
    fn single_spoken_keyterm_is_kept() {
        let mut transcript = make_transcript(vec![utterance("alpha", &["alpha"])]);
        let removed = filter_transcript(&mut transcript, Some(&keyterms(&["alpha"])), false);
        assert!(removed.is_empty());
        assert_eq!(transcript.utterances[0].text, "alpha");
        assert_eq!(transcript.utterances[0].words.len(), 1);
        assert!(transcript.utterances[0].flag_reasons.is_empty());
    }

    #[test]
    fn trailing_subtitle_credit_is_removed_and_keeps_words_times_and_keyterms_aligned() {
        let mut u = utterance(
            "Hello alpha. Subtitles by the Amara.org community",
            &[
                "Hello",
                " alpha.",
                " Subtitles",
                " by",
                " the",
                " Amara.org",
                " community",
            ],
        );
        u.keyterms = vec![KeytermMatch {
            key: "alpha".into(),
            value: "alpha".into(),
            start_index: 6,
            end_index: 11,
            confidence: 1.0,
            replaced: false,
        }];
        let mut transcript = make_transcript(vec![u]);
        let removed = filter_transcript(&mut transcript, None, false);
        assert_eq!(
            removed,
            InventedTextRemovals {
                prompt_echo: 0,
                subtitle_credit: 1
            }
        );
        let u = &transcript.utterances[0];
        assert_eq!(u.text, "Hello alpha.");
        assert_eq!(
            u.words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Hello", " alpha."]
        );
        assert_eq!((u.words[0].start_ms, u.words[0].end_ms), (0, 142));
        assert_eq!((u.words[1].start_ms, u.words[1].end_ms), (142, 284));
        assert_eq!(u.keyterms.len(), 1);
        assert_eq!(
            (u.keyterms[0].start_index, u.keyterms[0].end_index),
            (6, 11)
        );
        assert!(u.flagged_for_review);
        assert!(u.flag_reasons.contains(&FlagReason::SubtitleCredit));
    }

    #[test]
    fn subtitle_credit_mid_sentence_or_followed_by_speech_is_kept() {
        for text in [
            "Subtitles by the Amara.org community is not what I said.",
            "Sous-titrage Société Radio-Canada, c'est ce qu'on voit à la fin.",
            "Merci. Sous-titrage Société Radio-Canada continue demain.",
        ] {
            let mut transcript = make_transcript(vec![utterance(text, &[])]);
            let removed = filter_transcript(&mut transcript, None, false);
            assert!(removed.is_empty(), "{text}");
            assert_eq!(transcript.utterances[0].text, text);
            assert!(transcript.utterances[0].flag_reasons.is_empty());
        }
    }

    #[test]
    fn real_thank_you_is_kept() {
        let mut transcript = make_transcript(vec![utterance("Thank you.", &["Thank", " you."])]);
        let removed = filter_transcript(&mut transcript, None, false);
        assert!(removed.is_empty());
        assert_eq!(transcript.utterances[0].text, "Thank you.");
        assert!(!transcript.utterances[0].flagged_for_review);
    }

    #[test]
    fn real_sentence_credits_require_no_speech_evidence() {
        let text = "Toplantı yarına kaldı. İzlediğiniz için teşekkür ederim.";
        let mut heard = make_transcript(vec![utterance(text, &[])]);
        heard.language = Some("tr".into());
        assert!(filter_transcript(&mut heard, None, false).is_empty());
        assert_eq!(heard.utterances[0].text, text);

        let mut silent = make_transcript(vec![utterance(text, &[])]);
        silent.language = Some("tr".into());
        let removed = filter_transcript(&mut silent, None, true);
        assert_eq!(removed.subtitle_credit, 1);
        assert_eq!(silent.utterances[0].text, "Toplantı yarına kaldı.");
        assert!(
            silent.utterances[0]
                .flag_reasons
                .contains(&FlagReason::SubtitleCredit)
        );

        let norwegian = "Møtet er flyttet. Takk for at du så på!";
        let mut heard = make_transcript(vec![utterance(norwegian, &[])]);
        assert!(filter_transcript(&mut heard, None, false).is_empty());
        let mut silent = make_transcript(vec![utterance(norwegian, &[])]);
        assert_eq!(
            filter_transcript(&mut silent, None, true).subtitle_credit,
            1
        );
        assert_eq!(silent.utterances[0].text, "Møtet er flyttet.");

        for (text, expected) in [
            ("会议改到明天。谢谢观看。", "会议改到明天。"),
            (
                "Встреча перенесена. Продолжение следует...",
                "Встреча перенесена.",
            ),
            ("会议改到明天。未完待续", "会议改到明天。"),
        ] {
            let mut heard = make_transcript(vec![utterance(text, &[])]);
            assert!(
                filter_transcript(&mut heard, None, false).is_empty(),
                "{text}"
            );
            assert_eq!(heard.utterances[0].text, text);

            let mut silent = make_transcript(vec![utterance(text, &[])]);
            assert_eq!(
                filter_transcript(&mut silent, None, true).subtitle_credit,
                1,
                "{text}"
            );
            assert_eq!(silent.utterances[0].text, expected);
        }
    }

    #[test]
    fn no_speech_evidence_can_come_from_utterance_flag() {
        let mut u = utterance(
            "Toplantı yarına kaldı. İzlediğiniz için teşekkür ederim.",
            &[],
        );
        u.flag_reasons.push(FlagReason::UncertainSpeechDetection);
        u.flagged_for_review = true;
        let mut transcript = make_transcript(vec![u]);
        let removed = filter_transcript(&mut transcript, None, false);
        assert_eq!(removed.subtitle_credit, 1);
        assert_eq!(transcript.utterances[0].text, "Toplantı yarına kaldı.");
    }

    #[test]
    fn chinese_subtitle_credit_is_end_only_and_requires_no_speech_for_real_sentence() {
        let mut heard = make_transcript(vec![utterance("会议改到明天。谢谢观看。", &[])]);
        assert!(filter_transcript(&mut heard, None, false).is_empty());
        assert_eq!(heard.utterances[0].text, "会议改到明天。谢谢观看。");

        let mut silent = make_transcript(vec![utterance("会议改到明天。谢谢观看。", &[])]);
        assert_eq!(
            filter_transcript(&mut silent, None, true).subtitle_credit,
            1
        );
        assert_eq!(silent.utterances[0].text, "会议改到明天。");

        let mut mid = make_transcript(vec![utterance("谢谢观看我们的产品演示。", &[])]);
        assert!(filter_transcript(&mut mid, None, true).is_empty());
        assert_eq!(mid.utterances[0].text, "谢谢观看我们的产品演示。");
    }

    #[test]
    fn filter_identity_version_is_derived_from_credit_data() {
        let version = filter_identity_version();
        assert!(version.starts_with("2-"));
        assert_eq!(version.len(), 2 + 64);
    }

    struct StubTranscriber {
        transcript: Transcript,
    }

    #[async_trait::async_trait]
    impl Transcriber for StubTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Ok(self.transcript.clone())
        }
    }

    #[tokio::test]
    async fn filtered_transcriber_honors_off_switch() {
        let raw = make_transcript(vec![utterance(
            "alpha alpha. Subtitles by the Amara.org community",
            &[
                "alpha",
                " alpha.",
                " Subtitles",
                " by",
                " the",
                " Amara.org",
                " community",
            ],
        )]);
        let policy = TranscribePolicy {
            keyterms: Some(keyterms(&["alpha"])),
            ..TranscribePolicy::default()
        };
        let audio = AudioInput {
            bytes: &[],
            media_type: "audio/wav",
        };
        let disabled = FilteredTranscriber::new(
            Box::new(StubTranscriber {
                transcript: raw.clone(),
            }),
            false,
        );
        let result = disabled.transcribe(audio, &policy).await.unwrap();
        assert_eq!(result.utterances[0].text, raw.utterances[0].text);
        assert!(result.invented_text_removed.is_empty());

        let enabled = FilteredTranscriber::new(Box::new(StubTranscriber { transcript: raw }), true);
        let result = enabled.transcribe(audio, &policy).await.unwrap();
        assert!(result.utterances[0].text.is_empty());
        assert_eq!(result.invented_text_removed.prompt_echo, 1);
        assert!(
            result.utterances[0]
                .flag_reasons
                .contains(&FlagReason::PromptEcho)
        );
    }
}
