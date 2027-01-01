//! Find/replace post-processing over final transcript text.
//!
//! Matching is literal and case-insensitive via the shared literal span engine.
//! Each [`FindReplaceEntry`] matches its `key` and any alternate `keys` spellings.
//! `replace: true` rewrites matched spans to `value` and updates the utterance's
//! words consistently; `replace: false` leaves text untouched and only reports
//! the match. Every match is reported, whether or not it was rewritten.

use sap_domain::{FindReplaceEntry, KeytermMatch, Transcript, Utterance};

use crate::rewrite::{TextEdit, apply_utterance_edits};
use crate::text::{Rule, SpanMatch, process};

/// Detects and optionally rewrites matches in `text`.
///
/// Returns the rewritten text plus matches whose offsets are char indices into
/// the ORIGINAL (pre-rewrite) text. An empty entries list is a no-op.
#[must_use]
pub fn process_text(text: &str, entries: &[FindReplaceEntry]) -> (String, Vec<KeytermMatch>) {
    if entries.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let patterns: Vec<Vec<String>> = entries.iter().map(FindReplaceEntry::variants).collect();
    let rules: Vec<Rule<'_>> = entries
        .iter()
        .zip(&patterns)
        .map(|(entry, patterns)| Rule {
            canonical: &entry.key,
            patterns,
            replacement: entry.replace.then_some(entry.value.as_str()),
            report_value: (!entry.replace).then_some(entry.value.as_str()),
        })
        .collect();
    let (new_text, matches) = process(text, &rules);
    (
        new_text,
        matches.into_iter().map(keyterm_from_span).collect(),
    )
}

/// Alias for [`process_text`], preserving the pre-redesign helper name.
#[must_use]
pub fn process_segment(text: &str, entries: &[FindReplaceEntry]) -> (String, Vec<KeytermMatch>) {
    process_text(text, entries)
}

/// Applies find/replace over a transcript in place.
///
/// `None` or an empty entry list is a no-op. Rewrites update both utterance text
/// and words; matches are appended to existing `keyterms` with offsets into the
/// pre-rewrite utterance text (the combined post-processing pass remaps offsets
/// into the final text).
pub fn apply_find_replace(transcript: &mut Transcript, entries: Option<&[FindReplaceEntry]>) {
    apply_find_replace_to_utterances(&mut transcript.utterances, entries);
}

/// Applies find/replace over a slice of utterances in place.
pub fn apply_find_replace_to_utterances(
    utterances: &mut [Utterance],
    entries: Option<&[FindReplaceEntry]>,
) {
    let Some(entries) = entries.filter(|list| !list.is_empty()) else {
        return;
    };
    for utterance in utterances {
        let (_, matches) = process_text(&utterance.text, entries);
        if matches.is_empty() {
            continue;
        }
        let edits: Vec<TextEdit> = matches
            .iter()
            .filter(|entry| entry.replaced)
            .map(|entry| {
                TextEdit::new(
                    to_usize(entry.start_index),
                    to_usize(entry.end_index),
                    entry.value.clone(),
                )
            })
            .collect();
        if !edits.is_empty() {
            apply_utterance_edits(utterance, &edits);
        }
        utterance.keyterms.extend(matches);
    }
}

/// Converts a generic span match into the transcript-facing keyterm record.
pub(crate) fn keyterm_from_span(span: SpanMatch) -> KeytermMatch {
    KeytermMatch {
        key: span.key,
        value: span.value,
        start_index: span.start_index,
        end_index: span.end_index,
        confidence: span.confidence,
        replaced: span.replaced,
    }
}

pub(crate) fn to_usize(offset: i32) -> usize {
    usize::try_from(offset).unwrap_or(0)
}

pub(crate) fn to_i32(offset: usize) -> i32 {
    i32::try_from(offset).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use sap_domain::{Speaker, TranscriptStatus, Utterance, Word};

    use super::*;

    fn utterance(text: &str) -> Utterance {
        Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1000,
            text: text.into(),
            speaker: Some(Speaker {
                id: "spk_0".into(),
                external_id: None,
                name: None,
            }),
            words: Vec::new(),
            keyterms: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }
    }

    fn transcript(text: &str) -> Transcript {
        Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![utterance(text)],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        }
    }

    fn entry(key: &str, value: &str, replace: bool) -> FindReplaceEntry {
        FindReplaceEntry {
            key: key.into(),
            value: value.into(),
            replace,
            keys: None,
        }
    }

    #[test]
    fn replace_true_rewrites_text_and_records_match() {
        let mut transcript = transcript("the acme report");
        apply_find_replace(&mut transcript, Some(&[entry("acme", "ACME Corp", true)]));
        assert_eq!(transcript.utterances[0].text, "the ACME Corp report");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!(keyterms.len(), 1);
        assert_eq!(keyterms[0].key, "acme");
        assert_eq!(keyterms[0].value, "ACME Corp");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (4, 8));
        assert_eq!(keyterms[0].confidence, 1.0);
        assert!(keyterms[0].replaced);
    }

    #[test]
    fn replace_false_annotates_with_entry_value_but_keeps_text() {
        let mut transcript = transcript("the acme report");
        apply_find_replace(&mut transcript, Some(&[entry("acme", "ACME Corp", false)]));
        assert_eq!(transcript.utterances[0].text, "the acme report");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!(keyterms[0].value, "ACME Corp");
        assert_eq!(keyterms[0].key, "acme");
        assert!(!keyterms[0].replaced);
    }

    #[test]
    fn both_entry_kinds_record_in_one_segment() {
        let mut transcript = transcript("acme and globex inc");
        let entries = [
            entry("acme", "ACME Corp", true),
            entry("globex inc", "Globex Incorporated", false),
        ];
        apply_find_replace(&mut transcript, Some(&entries));
        assert_eq!(transcript.utterances[0].text, "ACME Corp and globex inc");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!(keyterms.len(), 2);
        assert!(keyterms[0].replaced);
        assert!(!keyterms[1].replaced);
        assert_eq!(keyterms[1].value, "Globex Incorporated");
    }

    #[test]
    fn keys_variants_trigger_match_and_rewrite() {
        let entry = FindReplaceEntry {
            key: "acme".into(),
            value: "ACME Corp".into(),
            replace: true,
            keys: Some(vec!["acme corp".into(), "acme co".into()]),
        };
        let mut transcript = transcript("we run Acme Co now");
        apply_find_replace(&mut transcript, Some(&[entry]));
        assert_eq!(transcript.utterances[0].text, "we run ACME Corp now");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!(keyterms[0].key, "acme");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (7, 14));
    }

    #[test]
    fn multiple_rewrites_offsets_refer_to_original_text() {
        let mut transcript = transcript("alpha beta gamma");
        let entries = [entry("alpha", "A", true), entry("gamma", "G", true)];
        apply_find_replace(&mut transcript, Some(&entries));
        assert_eq!(transcript.utterances[0].text, "A beta G");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (0, 5));
        assert_eq!((keyterms[1].start_index, keyterms[1].end_index), (11, 16));
    }

    #[test]
    fn preserves_existing_keyterms() {
        let mut transcript = transcript("acme rules");
        transcript.utterances[0].keyterms = vec![KeytermMatch {
            key: "older".into(),
            value: "older".into(),
            start_index: 0,
            end_index: 1,
            confidence: 1.0,
            replaced: false,
        }];
        apply_find_replace(&mut transcript, Some(&[entry("acme", "ACME Corp", true)]));
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!(keyterms.len(), 2);
        assert_eq!(keyterms[0].key, "older");
        assert_eq!(keyterms[1].key, "acme");
    }

    #[test]
    fn none_or_empty_entries_are_noop() {
        let mut transcript = transcript("keep me as is");
        apply_find_replace(&mut transcript, None);
        assert_eq!(transcript.utterances[0].text, "keep me as is");
        assert!(transcript.utterances[0].keyterms.is_empty());
        apply_find_replace(&mut transcript, Some(&[]));
        assert_eq!(transcript.utterances[0].text, "keep me as is");
        assert!(transcript.utterances[0].keyterms.is_empty());
    }

    #[test]
    fn mandarin_offsets_are_char_based() {
        let mut transcript = transcript("你好世界");
        let entries = [entry("世界", "earth", true)];
        apply_find_replace(&mut transcript, Some(&entries));
        assert_eq!(transcript.utterances[0].text, "你好earth");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (2, 4));
    }

    #[test]
    fn rewrite_updates_words_and_preserves_speaker_and_timestamps() {
        let mut transcript = transcript("the acme report");
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 200,
                text: "the".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 200,
                end_ms: 500,
                text: " acme".into(),
                confidence: Some(0.8),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 500,
                end_ms: 900,
                text: " report".into(),
                confidence: Some(0.95),
                estimated: false,
            },
        ];
        apply_find_replace(&mut transcript, Some(&[entry("acme", "ACME Corp", true)]));
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "the ACME Corp report");
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["the", " ACME Corp", " report"]
        );
        assert_eq!(
            (utterance.words[1].start_ms, utterance.words[1].end_ms),
            (200, 500)
        );
        assert_eq!(utterance.speaker.as_ref().unwrap().id, "spk_0");
    }
}
