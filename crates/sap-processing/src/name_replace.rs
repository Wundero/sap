//! In-transcript speaker-name replacement.
//!
//! Matched speakers' stored candidate names are rewritten to their resolved
//! labels using the shared literal span engine and text-edit applier. Rewrites
//! update utterance text and words together so timestamps stay aligned.

use std::collections::{HashMap, HashSet};

use sap_domain::{Transcript, Utterance};

use crate::rewrite::{TextEdit, apply_utterance_edits};
use crate::text::{Rule, process};

/// A matched enrolled speaker's rewrite data for in-transcript name
/// replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpeaker {
    /// Enrolled speaker's stable external identifier.
    pub external_id: String,
    /// Final output label: the `speaker_labels` override when present,
    /// otherwise the enrolled display name.
    pub resolved_label: String,
    /// Candidate names to rewrite to `resolved_label` when detected spoken.
    pub candidate_names: Vec<String>,
}

/// Replaces in-transcript mentions of matched speakers' candidate names with
/// their resolved labels.
///
/// Matching is case-insensitive via the shared span engine. Candidate names
/// owned by speakers with different resolved labels (fold-equivalent) are
/// ambiguous and left unchanged. Identity replacements are skipped. Only text
/// and words are updated; keyterm annotations are left untouched.
pub fn replace_names_in_transcript(transcript: &mut Transcript, resolved: &[ResolvedSpeaker]) {
    replace_names_in_utterances(&mut transcript.utterances, resolved);
}

/// Replaces candidate-name mentions across a slice of utterances.
pub fn replace_names_in_utterances(utterances: &mut [Utterance], resolved: &[ResolvedSpeaker]) {
    if utterances.is_empty() || resolved.is_empty() {
        return;
    }

    // Fold-equivalent candidate names owned by two differently-labeled
    // speakers are ambiguous and must not be rewritten.
    let mut ambiguous: HashSet<String> = HashSet::new();
    let mut owner: HashMap<String, &str> = HashMap::new();
    for speaker in resolved {
        for name in &speaker.candidate_names {
            let folded = fold(name);
            if let Some(previous_label) = owner.get(&folded) {
                if *previous_label != speaker.resolved_label {
                    ambiguous.insert(folded);
                }
            } else {
                owner.insert(folded, speaker.resolved_label.as_str());
            }
        }
    }

    // Backing storage keeps rule borrows alive for the pass.
    let mut canonicals: Vec<String> = Vec::new();
    let mut patterns: Vec<Vec<String>> = Vec::new();
    let mut replacements: Vec<String> = Vec::new();
    let mut seen_patterns: HashSet<String> = HashSet::new();
    for speaker in resolved {
        if speaker.resolved_label.is_empty() {
            continue;
        }
        let label_folded = fold(&speaker.resolved_label);
        for name in &speaker.candidate_names {
            let folded = fold(name);
            if folded.is_empty()
                || ambiguous.contains(&folded)
                || folded == label_folded
                || !seen_patterns.insert(folded)
            {
                continue;
            }
            canonicals.push(name.clone());
            patterns.push(vec![name.clone()]);
            replacements.push(speaker.resolved_label.clone());
        }
    }

    let rules: Vec<Rule<'_>> = canonicals
        .iter()
        .zip(&patterns)
        .zip(&replacements)
        .map(|((canonical, patterns), replacement)| Rule {
            canonical,
            patterns,
            replacement: Some(replacement),
            report_value: None,
        })
        .collect();

    for utterance in utterances {
        if utterance.text.is_empty() || rules.is_empty() {
            continue;
        }
        let (_, matches) = process(&utterance.text, &rules);
        let edits: Vec<TextEdit> = matches
            .into_iter()
            .filter(|entry| entry.replaced)
            .map(|entry| {
                TextEdit::new(
                    usize::try_from(entry.start_index).unwrap_or(0),
                    usize::try_from(entry.end_index).unwrap_or(0),
                    entry.value,
                )
            })
            .collect();
        if !edits.is_empty() {
            apply_utterance_edits(utterance, &edits);
        }
    }
}

fn fold(value: &str) -> String {
    value.chars().flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use sap_domain::{KeytermMatch, Speaker, TranscriptStatus, Utterance, Word};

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

    fn speaker(external_id: &str, label: &str, names: &[&str]) -> ResolvedSpeaker {
        ResolvedSpeaker {
            external_id: external_id.into(),
            resolved_label: label.into(),
            candidate_names: names.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn candidate_name_replaced_with_label() {
        let mut transcript = transcript("thanks Dr. Alice Smith");
        let resolved = [speaker("alice", "Clinician", &["Dr. Alice Smith", "Alice"])];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "thanks Clinician");
    }

    #[test]
    fn case_insensitive_fold_match() {
        let mut transcript = transcript("Thanks, DR. SMITH");
        let resolved = [speaker("alice", "Clinician", &["dr. smith"])];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "Thanks, Clinician");
    }

    #[test]
    fn text_without_matches_unchanged() {
        let mut transcript = transcript("no names here");
        let resolved = [speaker("alice", "Clinician", &["Dr. Alice Smith"])];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "no names here");
    }

    #[test]
    fn ambiguous_shared_name_across_different_labels_untouched() {
        let mut transcript = transcript("thanks Dr. Smith");
        let resolved = [
            speaker("alice", "Clinician", &["Dr. Smith"]),
            speaker("bob", "Patient", &["Dr. Smith"]),
        ];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "thanks Dr. Smith");
    }

    #[test]
    fn shared_name_across_equal_labels_kept() {
        let mut transcript = transcript("thanks Dr. Smith");
        let resolved = [
            speaker("alice", "Clinician", &["Dr. Smith"]),
            speaker("bob", "Clinician", &["Dr. Smith"]),
        ];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "thanks Clinician");
    }

    #[test]
    fn identity_replacement_skipped() {
        let mut transcript = transcript("Alice spoke");
        let resolved = [speaker("alice", "Alice", &["Alice"])];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "Alice spoke");
    }

    #[test]
    fn empty_resolved_list_leaves_text_untouched() {
        let mut transcript = transcript("thanks Dr. Smith");
        replace_names_in_transcript(&mut transcript, &[]);
        assert_eq!(transcript.utterances[0].text, "thanks Dr. Smith");
    }

    #[test]
    fn keyterms_not_modified_by_pass() {
        let mut transcript = transcript("thanks Dr. Smith");
        transcript.utterances[0].keyterms = vec![KeytermMatch {
            key: "CBT".into(),
            value: "cognitive behavioural therapy".into(),
            start_index: 0,
            end_index: 1,
            confidence: 1.0,
            replaced: false,
        }];
        let resolved = [speaker("alice", "Clinician", &["Dr. Smith"])];
        replace_names_in_transcript(&mut transcript, &resolved);
        assert_eq!(transcript.utterances[0].text, "thanks Clinician");
        assert_eq!(transcript.utterances[0].keyterms.len(), 1);
        assert_eq!(transcript.utterances[0].keyterms[0].key, "CBT");
    }

    #[test]
    fn replacement_updates_words_and_preserves_timestamps() {
        let mut transcript = transcript("thanks Dr. Smith");
        transcript.utterances[0].words = vec![
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 200,
                text: "thanks".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 200,
                end_ms: 400,
                text: " Dr.".into(),
                confidence: Some(0.8),
                estimated: false,
            },
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms: 400,
                end_ms: 700,
                text: " Smith".into(),
                confidence: Some(0.85),
                estimated: false,
            },
        ];
        let resolved = [speaker("alice", "Clinician", &["Dr. Smith"])];
        replace_names_in_transcript(&mut transcript, &resolved);
        let utterance = &transcript.utterances[0];
        assert_eq!(utterance.text, "thanks Clinician");
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["thanks", " Clinician"]
        );
        assert_eq!(
            (utterance.words[1].start_ms, utterance.words[1].end_ms),
            (200, 700)
        );
        assert_eq!(utterance.speaker.as_ref().unwrap().id, "spk_0");
    }
}
