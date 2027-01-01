//! Combined post-processing over final transcripts.
//!
//! Order per utterance:
//! 1. Detect keyterm matches on the original text.
//! 2. Run find/replace on the original text, rewriting text and words.
//! 3. Optionally remove filler words from the rewritten text.
//! 4. Remap all reported matches into the final text coordinates.
//!
//! Every match is reported whether or not it was rewritten: annotate-only
//! find/replace entries and keyterms keep `replaced = false`, while rewritten
//! entries report `replaced = true` spanning the replacement text. Matches whose
//! span overlaps a removed filler are omitted so published offsets always match
//! the final text.

use sap_domain::{FindReplaceEntry, KeytermEntry, KeytermMatch, Transcript, Utterance};

use crate::TranscribePolicy;
use crate::filler::remove_fillers;
use crate::find_replace::{process_text, to_i32, to_usize};
use crate::keyterms::detect_keyterm_matches;
use crate::modes;
use crate::rewrite::{TextEdit, apply_utterance_edits, remap_offset};

/// Runs mode resolution, keyterm annotation, find/replace, and optional filler
/// removal over a transcript.
pub fn postprocess_transcript(transcript: &mut Transcript, policy: &TranscribePolicy) {
    let merged = modes::resolve(policy);
    postprocess_with_filler(
        transcript,
        merged.keyterms.as_deref(),
        merged.find_replace.as_deref(),
        policy.filter_filler_words,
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
    postprocess_with_filler(transcript, keyterms, find_replace, false);
}

/// Runs keyterm annotation, find/replace, and optional filler removal with
/// explicit merged inputs, using each utterance's language falling back to the
/// transcript language for legacy transcripts.
///
/// When all inputs are absent or empty and filler removal is off this is a
/// no-op and leaves existing transcript annotations untouched.
pub fn postprocess_with_filler(
    transcript: &mut Transcript,
    keyterms: Option<&[KeytermEntry]>,
    find_replace: Option<&[FindReplaceEntry]>,
    filter_filler_words: bool,
) {
    let has_keyterms = keyterms.is_some_and(|list| !list.is_empty());
    let has_find_replace = find_replace.is_some_and(|list| !list.is_empty());
    if !has_keyterms && !has_find_replace && !filter_filler_words {
        return;
    }
    let transcript_language = transcript.language.as_deref();
    for utterance in &mut transcript.utterances {
        let language =
            effective_filler_language(utterance.language.as_deref(), transcript_language);
        process_utterance_with_filler(
            utterance,
            keyterms,
            find_replace,
            filter_filler_words,
            language.as_deref(),
        );
    }
}

fn effective_filler_language(
    utterance_language: Option<&str>,
    transcript_language: Option<&str>,
) -> Option<String> {
    for raw in [utterance_language, transcript_language]
        .into_iter()
        .flatten()
    {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(normalized) = crate::rover::normalize_language(trimmed) {
            return Some(normalized);
        }
    }
    None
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
    process_utterance_with_filler(utterance, keyterms, find_replace, false, None);
}

fn process_utterance_with_filler(
    utterance: &mut Utterance,
    keyterms: Option<&[KeytermEntry]>,
    find_replace: Option<&[FindReplaceEntry]>,
    filter_filler_words: bool,
    language: Option<&str>,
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

    let deletion_edits = if filter_filler_words {
        let (_, deletions) = remove_fillers(&utterance.text, language.unwrap_or(""));
        let deletion_edits: Vec<TextEdit> = deletions
            .iter()
            .map(|deletion| TextEdit::new(deletion.start, deletion.end, ""))
            .collect();
        if !deletion_edits.is_empty() {
            apply_utterance_edits(utterance, &deletion_edits);
        }
        deletion_edits
    } else {
        Vec::new()
    };

    let mut combined = Vec::with_capacity(keyterm_matches.len() + find_replace_matches.len());
    for entry in keyterm_matches {
        if let Some(entry) = remap_match(entry, &edits, &deletion_edits) {
            combined.push(entry);
        }
    }
    for entry in find_replace_matches {
        if let Some(entry) = remap_find_replace_match(entry, &edits, &deletion_edits) {
            combined.push(entry);
        }
    }
    utterance.keyterms = combined;
    crate::aligner::normalize_word_times(
        &mut utterance.words,
        utterance.start_ms,
        utterance.end_ms,
    );
}

fn remap_match(
    mut entry: KeytermMatch,
    edits: &[TextEdit],
    deletion_edits: &[TextEdit],
) -> Option<KeytermMatch> {
    let start = remap_offset(to_usize(entry.start_index), edits);
    let end = remap_offset(to_usize(entry.end_index), edits);
    if overlaps_deletion(start, end, deletion_edits) {
        return None;
    }
    entry.start_index = to_i32(remap_offset(start, deletion_edits));
    entry.end_index = to_i32(remap_offset(end, deletion_edits));
    Some(entry)
}

fn remap_find_replace_match(
    mut entry: KeytermMatch,
    edits: &[TextEdit],
    deletion_edits: &[TextEdit],
) -> Option<KeytermMatch> {
    if entry.replaced {
        let start = remap_offset(to_usize(entry.start_index), edits);
        let end = start + entry.value.chars().count();
        if overlaps_deletion(start, end, deletion_edits) {
            return None;
        }
        entry.start_index = to_i32(remap_offset(start, deletion_edits));
        entry.end_index = to_i32(remap_offset(end, deletion_edits));
        Some(entry)
    } else {
        remap_match(entry, edits, deletion_edits)
    }
}

fn overlaps_deletion(start: usize, end: usize, deletion_edits: &[TextEdit]) -> bool {
    deletion_edits
        .iter()
        .any(|deletion| deletion.start < end && deletion.end > start)
}

#[cfg(test)]
mod tests {
    use sap_domain::{Speaker, TranscriptStatus, Utterance, Word};

    use super::*;

    fn transcript(text: &str) -> Transcript {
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
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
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
    fn find_replace_and_filler_removal_remap_contested_spans() {
        let mut transcript = transcript("um hello acme report");
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "um".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 100,
                end_ms: 300,
                text: "hello".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 300,
                end_ms: 600,
                text: "acme".into(),
                confidence: Some(0.2),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 600,
                end_ms: 900,
                text: "report".into(),
                confidence: Some(0.2),
                estimated: false,
            },
        ];
        transcript.utterances[0].contested_spans = vec![sap_domain::ContestedSpan {
            start_word: 2,
            end_word: 3,
            start_ms: 300,
            end_ms: 900,
            text: "acme report".into(),
            margin: 0.2,
        }];
        transcript.utterances[0].language = Some("en".into());
        postprocess_with_filler(
            &mut transcript,
            None,
            Some(&[find_replace("acme", "ACME Corp", true)]),
            true,
        );
        assert_eq!(transcript.utterances[0].text, "hello ACME Corp report");
        assert_eq!(transcript.utterances[0].words.len(), 3);
        let span = &transcript.utterances[0].contested_spans[0];
        assert_eq!((span.start_word, span.end_word), (1, 2));
        assert_eq!(span.text, "ACME Corp report");
        assert_eq!(span.start_ms, 300);
        assert_eq!(span.end_ms, 900);
    }

    #[test]
    fn aligned_times_stay_ordered_and_inside_segment_after_find_replace_and_filler_removal() {
        let mut transcript = transcript("um hello acme report");
        transcript.utterances[0].start_ms = 1_000;
        transcript.utterances[0].end_ms = 5_000;
        transcript.utterances[0].language = Some("en".into());
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 1_000,
                end_ms: 1_200,
                text: "um".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 1_200,
                end_ms: 1_800,
                text: "hello".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 1_800,
                end_ms: 3_000,
                text: "acme".into(),
                confidence: Some(0.8),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 3_000,
                end_ms: 4_800,
                text: "report".into(),
                confidence: Some(0.8),
                estimated: false,
            },
        ];
        postprocess_with_filler(
            &mut transcript,
            None,
            Some(&[find_replace("acme", "ACME Corp", true)]),
            true,
        );
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "hello ACME Corp report");
        assert_eq!(utterance.words.len(), 3);
        let mut previous_end = utterance.start_ms;
        for word in &utterance.words {
            assert!(word.start_ms >= previous_end, "{word:?}");
            assert!(word.end_ms >= word.start_ms, "{word:?}");
            assert!(word.start_ms >= utterance.start_ms, "{word:?}");
            assert!(word.end_ms <= utterance.end_ms, "{word:?}");
            previous_end = word.end_ms;
        }
        assert_eq!(
            (utterance.words[0].start_ms, utterance.words[0].end_ms),
            (1_200, 1_800)
        );
        assert_eq!(
            (utterance.words[1].start_ms, utterance.words[1].end_ms),
            (1_800, 3_000)
        );
        assert_eq!(
            (utterance.words[2].start_ms, utterance.words[2].end_ms),
            (3_000, 4_800)
        );
    }

    #[test]
    fn postprocess_clamps_out_of_bounds_word_times() {
        let mut transcript = transcript("um hello");
        transcript.utterances[0].start_ms = 1_000;
        transcript.utterances[0].end_ms = 2_000;
        transcript.utterances[0].language = Some("en".into());
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 500,
                end_ms: 700,
                text: "um".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 3_000,
                end_ms: 4_000,
                text: "hello".into(),
                confidence: Some(0.9),
                estimated: false,
            },
        ];
        postprocess_with_filler(&mut transcript, None, None, true);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "hello");
        assert_eq!(utterance.words.len(), 1);
        assert_eq!(
            (utterance.words[0].start_ms, utterance.words[0].end_ms),
            (2_000, 2_000)
        );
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

    #[test]
    fn filter_filler_words_defaults_off_and_preserves_fillers() {
        let mut untouched = transcript("um hello uh world");
        postprocess_transcript(&mut untouched, &TranscribePolicy::default());
        assert_eq!(untouched.utterances[0].text, "um hello uh world");
        assert!(untouched.utterances[0].keyterms.is_empty());

        let policy = TranscribePolicy {
            keyterms: Some(vec![KeytermEntry::Plain("hello".into())]),
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("um hello uh world");
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "um hello uh world");
        assert_eq!(transcript.utterances[0].keyterms.len(), 1);
    }

    #[test]
    fn full_pipeline_mode_find_replace_keyterms_filler() {
        let policy = TranscribePolicy {
            mode: Some("legal".into()),
            prompt: Some("custom prompt".into()),
            keyterms: Some(vec![KeytermEntry::Plain("acme".into())]),
            find_replace: Some(vec![
                find_replace("§", "Section", true),
                find_replace("um acme", "UM ACME", false),
            ]),
            filter_filler_words: true,
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("um acme under § 5");
        postprocess_transcript(&mut transcript, &policy);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "acme under Section 5");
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
                .any(|entry| entry.key == "acme" && entry.start_index == 0 && entry.end_index == 4)
        );
        assert!(
            keyterms
                .iter()
                .any(|entry| entry.key == "§" && entry.replaced && entry.value == "Section")
        );
    }

    #[test]
    fn find_replace_then_filler_ordering_invariant() {
        let policy = TranscribePolicy {
            keyterms: Some(vec![KeytermEntry::Plain("um acme".into())]),
            find_replace: Some(vec![find_replace("acme", "ACME Corp", true)]),
            filter_filler_words: true,
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("um acme report");
        postprocess_transcript(&mut transcript, &policy);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "ACME Corp report");
        let keyterms = &utterance.keyterms;
        assert_eq!(keyterms.len(), 1);
        assert!(!keyterms.iter().any(|entry| entry.key == "um acme"));
        let replaced = keyterms
            .iter()
            .find(|entry| entry.replaced)
            .expect("replaced match");
        assert_eq!((replaced.start_index, replaced.end_index), (0, 9));
        let start = usize::try_from(replaced.start_index).unwrap();
        let end = usize::try_from(replaced.end_index).unwrap();
        let slice: String = utterance
            .text
            .chars()
            .skip(start)
            .take(end - start)
            .collect();
        assert_eq!(slice, replaced.value);
    }

    #[test]
    fn filler_removal_keeps_text_and_words_consistent() {
        let mut transcript = transcript("um hello uh world");
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 200,
                text: "um".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 200,
                end_ms: 500,
                text: " hello".into(),
                confidence: Some(0.8),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 500,
                end_ms: 700,
                text: " uh".into(),
                confidence: Some(0.7),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 700,
                end_ms: 1000,
                text: " world".into(),
                confidence: Some(0.95),
                estimated: false,
            },
        ];
        let policy = TranscribePolicy {
            filter_filler_words: true,
            ..TranscribePolicy::default()
        };
        postprocess_transcript(&mut transcript, &policy);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "hello world");
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["hello ", "world"]
        );
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<String>(),
            utterance.text
        );
        assert_eq!(
            (utterance.words[0].start_ms, utterance.words[0].end_ms),
            (200, 500)
        );
        assert_eq!(
            (utterance.words[1].start_ms, utterance.words[1].end_ms),
            (700, 1000)
        );
    }

    #[test]
    fn filler_filtering_leaves_unlisted_languages_unchanged() {
        let policy = TranscribePolicy {
            filter_filler_words: true,
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("um hello uh world");
        transcript.language = Some("xx".into());
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "um hello uh world");

        transcript.language = None;
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "um hello uh world");
    }

    #[test]
    fn filler_filtering_preserves_meaningful_like() {
        let policy = TranscribePolicy {
            filter_filler_words: true,
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("I like it like that");
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "I like it like that");
    }
    #[test]
    fn filler_and_postprocess_use_utterance_language_not_transcript_language() {
        let policy = TranscribePolicy {
            filter_filler_words: true,
            keyterms: Some(vec![KeytermEntry::Plain("hello".into())]),
            ..TranscribePolicy::default()
        };
        let mut transcript = transcript("um hello");
        transcript.language = Some("fr".into());
        transcript.utterances[0].language = Some("en".into());
        transcript.utterances[0].language_source = Some(sap_domain::LanguageSource::Detected);
        transcript.utterances.push(Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 1_000,
            end_ms: 2_000,
            text: "euh bonjour".into(),
            speaker: None,
            words: Vec::new(),
            keyterms: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            language: Some("fr".into()),
            language_confidence: Some(1.0),
            language_source: Some(sap_domain::LanguageSource::Detected),
            echo: None,
        });
        transcript.utterances.push(Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 2_000,
            end_ms: 3_000,
            text: "euh fallback".into(),
            speaker: None,
            words: Vec::new(),
            keyterms: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            language: None,
            language_confidence: None,
            language_source: None,
            echo: None,
        });
        transcript.utterances.push(Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 3_000,
            end_ms: 4_000,
            text: "um regional".into(),
            speaker: None,
            words: Vec::new(),
            keyterms: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            language: Some("en-US".into()),
            language_confidence: Some(1.0),
            language_source: Some(sap_domain::LanguageSource::Detected),
            echo: None,
        });
        transcript.utterances.push(Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 4_000,
            end_ms: 5_000,
            text: "euh blank".into(),
            speaker: None,
            words: Vec::new(),
            keyterms: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            language: Some("   ".into()),
            language_confidence: Some(1.0),
            language_source: Some(sap_domain::LanguageSource::Detected),
            echo: None,
        });
        postprocess_transcript(&mut transcript, &policy);
        assert_eq!(transcript.utterances[0].text, "hello");
        assert_eq!(transcript.utterances[0].keyterms.len(), 1);
        assert_eq!(transcript.utterances[1].text, "bonjour");
        assert_eq!(transcript.utterances[2].text, "fallback");
        assert_eq!(transcript.utterances[3].text, "regional");
        assert_eq!(transcript.utterances[4].text, "blank");
    }
}
