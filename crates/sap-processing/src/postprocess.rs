//! Combined post-processing over final transcripts.
//!
//! Order per utterance:
//! 1. Detect keyterm matches on the original text.
//! 2. Run find/replace on the original text, rewriting text and words.
//! 3. Remap all reported matches into the final text coordinates.
//!
//! Every match is reported whether or not it was rewritten: annotate-only
//! find/replace entries and keyterms keep `replaced = false`, while rewritten
//! entries report `replaced = true` spanning the replacement text.

use sap_domain::{FindReplaceEntry, KeytermEntry, KeytermMatch, Transcript, Utterance};

use crate::TranscribePolicy;
use crate::find_replace::{process_text, to_i32, to_usize};
use crate::keyterms::detect_keyterm_matches;
use crate::modes;
use crate::rewrite::{TextEdit, apply_utterance_edits, remap_offset};

/// Runs mode resolution, keyterm annotation, and find/replace over a transcript.
pub fn postprocess_transcript(transcript: &mut Transcript, policy: &TranscribePolicy) {
    let merged = modes::resolve(policy);
    postprocess_with(
        transcript,
        merged.keyterms.as_deref(),
        merged.find_replace.as_deref(),
    );
}

/// Runs keyterm annotation and find/replace with explicit merged inputs.
///
/// When both inputs are absent or empty this is a no-op and leaves existing
/// transcript annotations untouched.
pub fn postprocess_with(
    transcript: &mut Transcript,
    keyterms: Option<&[KeytermEntry]>,
    find_replace: Option<&[FindReplaceEntry]>,
) {
    let has_keyterms = keyterms.is_some_and(|list| !list.is_empty());
    let has_find_replace = find_replace.is_some_and(|list| !list.is_empty());
    if !has_keyterms && !has_find_replace {
        return;
    }
    for utterance in &mut transcript.utterances {
        process_utterance(utterance, keyterms, find_replace);
    }
}

/// Applies keyterm annotation and find/replace to one utterance.
///
/// Offsets in the resulting `keyterms` refer to the final (post-rewrite)
/// utterance text. Text and word timings are updated consistently by rewrites.
pub fn process_utterance(
    utterance: &mut Utterance,
    keyterms: Option<&[KeytermEntry]>,
    find_replace: Option<&[FindReplaceEntry]>,
) {
    let original = utterance.text.clone();
    let keyterm_matches = detect_keyterm_matches(&original, keyterms);
    let find_replace_matches = find_replace
        .filter(|entries| !entries.is_empty())
        .map(|entries| process_text(&original, entries).1)
        .unwrap_or_default();

    let edits: Vec<TextEdit> = find_replace_matches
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

    let mut combined = Vec::with_capacity(keyterm_matches.len() + find_replace_matches.len());
    for entry in keyterm_matches {
        combined.push(remap_match(entry, &edits));
    }
    for entry in find_replace_matches {
        combined.push(remap_find_replace_match(entry, &edits));
    }
    utterance.keyterms = combined;
}

fn remap_match(mut entry: KeytermMatch, edits: &[TextEdit]) -> KeytermMatch {
    let start = remap_offset(to_usize(entry.start_index), edits);
    let end = remap_offset(to_usize(entry.end_index), edits);
    entry.start_index = to_i32(start);
    entry.end_index = to_i32(end);
    entry
}

fn remap_find_replace_match(mut entry: KeytermMatch, edits: &[TextEdit]) -> KeytermMatch {
    if entry.replaced {
        let start = remap_offset(to_usize(entry.start_index), edits);
        let end = start + entry.value.chars().count();
        entry.start_index = to_i32(start);
        entry.end_index = to_i32(end);
        entry
    } else {
        remap_match(entry, edits)
    }
}

#[cfg(test)]
mod tests {
    use sap_domain::{Speaker, TranscriptStatus, Utterance, Word};

    use super::*;

    fn transcript(text: &str) -> Transcript {
        Transcript {
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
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
                flagged_for_review: false,
                contested_spans: Vec::new(),
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn find_replace(key: &str, value: &str, replace: bool) -> FindReplaceEntry {
        FindReplaceEntry {
            key: key.into(),
            value: value.into(),
            replace,
            keys: None,
        }
    }

    #[test]
    fn no_work_leaves_segments_byte_identical() {
        let mut transcript = transcript("keep me");
        postprocess_with(&mut transcript, None, None);
        assert_eq!(transcript.utterances[0].text, "keep me");
        assert!(transcript.utterances[0].keyterms.is_empty());
        postprocess_with(&mut transcript, Some(&[]), Some(&[]));
        assert_eq!(transcript.utterances[0].text, "keep me");
        assert!(transcript.utterances[0].keyterms.is_empty());
    }

    #[test]
    fn keyterms_and_find_replace_offsets_point_into_final_text() {
        let mut transcript = transcript("acme report");
        postprocess_with(
            &mut transcript,
            Some(&[KeytermEntry::Plain("report".into())]),
            Some(&[find_replace("acme", "ACME Corp", true)]),
        );
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "ACME Corp report");
        assert_eq!(utterance.keyterms.len(), 2);
        let keyterm = utterance
            .keyterms
            .iter()
            .find(|entry| entry.value == "report")
            .expect("keyterm match");
        assert!(!keyterm.replaced);
        assert_eq!((keyterm.start_index, keyterm.end_index), (10, 16));
        let rewritten = utterance
            .keyterms
            .iter()
            .find(|entry| entry.replaced)
            .expect("rewritten match");
        assert_eq!(rewritten.key, "acme");
        assert_eq!(rewritten.value, "ACME Corp");
        assert_eq!((rewritten.start_index, rewritten.end_index), (0, 9));
        let start = usize::try_from(rewritten.start_index).unwrap();
        let end = usize::try_from(rewritten.end_index).unwrap();
        let slice: String = utterance
            .text
            .chars()
            .skip(start)
            .take(end - start)
            .collect();
        assert_eq!(slice, "ACME Corp");
    }

    #[test]
    fn matches_after_rewrite_shift_into_final_coordinates() {
        let mut transcript = transcript("alpha beta gamma");
        postprocess_with(
            &mut transcript,
            Some(&[KeytermEntry::Plain("gamma".into())]),
            Some(&[
                find_replace("alpha", "A", true),
                find_replace("gamma", "G", false),
            ]),
        );
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "A beta gamma");
        let keyterm = utterance
            .keyterms
            .iter()
            .find(|entry| entry.value == "gamma" && !entry.replaced)
            .expect("gamma keyterm");
        assert_eq!((keyterm.start_index, keyterm.end_index), (7, 12));
    }

    #[test]
    fn full_pipeline_uses_mode_find_replace_and_keyterm() {
        let policy = TranscribePolicy {
            mode: Some("legal".into()),
            prompt: Some("custom prompt".into()),
            keyterms: Some(vec![KeytermEntry::Plain("acme".into())]),
            find_replace: Some(vec![
                find_replace("§", "Section", true),
                find_replace("um acme", "UM ACME", false),
            ]),
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("um acme under § 5");
        postprocess_transcript(&mut transcript, &policy);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "um acme under Section 5");
        let keyterms = &utterance.keyterms;
        for entry in keyterms {
            let start = usize::try_from(entry.start_index).unwrap_or(0);
            let end = usize::try_from(entry.end_index).unwrap_or(0);
            let slice: String = utterance
                .text
                .chars()
                .skip(start)
                .take(end - start)
                .collect();
            assert!(
                !slice.is_empty(),
                "match {start}..{end} must be non-empty in final text"
            );
        }
        assert!(
            keyterms
                .iter()
                .any(|entry| entry.key == "acme" && entry.start_index == 3 && entry.end_index == 7)
        );
        assert!(
            keyterms
                .iter()
                .any(|entry| entry.key == "um acme" && !entry.replaced)
        );
        assert!(
            keyterms
                .iter()
                .any(|entry| entry.key == "§" && entry.replaced && entry.value == "Section")
        );
    }

    #[test]
    fn unknown_mode_treated_as_no_mode() {
        let policy = TranscribePolicy {
            mode: Some("unknown".into()),
            keyterms: Some(vec![KeytermEntry::Plain("acme".into())]),
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("the acme report");
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "the acme report");
        let keyterms = &transcript.utterances[0].keyterms;
        assert_eq!(keyterms.len(), 1);
        assert_eq!(keyterms[0].key, "acme");
    }

    #[test]
    fn user_find_replace_overrides_mode_entry() {
        let policy = TranscribePolicy {
            mode: Some("legal".into()),
            find_replace: Some(vec![find_replace("§", "SECTION", true)]),
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("see § 1");
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "see SECTION 1");
    }

    #[test]
    fn rewrite_updates_words_consistently() {
        let mut transcript = transcript("the acme report");
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "the".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 100,
                end_ms: 400,
                text: " acme".into(),
                confidence: Some(0.8),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 400,
                end_ms: 900,
                text: " report".into(),
                confidence: Some(0.9),
                estimated: false,
            },
        ];
        postprocess_with(
            &mut transcript,
            None,
            Some(&[find_replace("acme", "ACME Corp", true)]),
        );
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
            (100, 400)
        );
        assert_eq!(utterance.speaker.as_ref().unwrap().id, "spk_0");
    }
}
