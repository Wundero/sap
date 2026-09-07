//! In-transcript name replacement for the in-cluster speaker tier (§13.2).
//!
//! After labeling, when `replace_labels_in_transcript` is `true`, a matched
//! speaker's stored candidate names are detected in the segment text and
//! rewritten to that speaker's resolved label. This reuses `sap_core::text`
//! (the §12.3 detect-and-replace engine) with one rule per candidate name.

use std::collections::{HashMap, HashSet};

use sap_core::text::Rule;
use sap_core::types::Segment;

/// A matched enrolled speaker's rewrite data for in-transcript name
/// replacement.
pub struct ResolvedSpeaker {
    /// Enrolled speaker's stable user id (the `speaker_labels` override key).
    pub user_id: String,
    /// Final output label: the `speaker_labels` override when present,
    /// otherwise the enrolled `display_name`.
    pub resolved_label: String,
    /// Candidate names to rewrite to `resolved_label` when detected spoken.
    pub candidate_names: Vec<String>,
}

/// Replace in-transcript mentions of matched speakers' candidate names with
/// their resolved labels. Runs AFTER labeling, only when
/// `replace_labels_in_transcript` is `true` (the caller gates invocation).
///
/// Rewrite rules are built per [`ResolvedSpeaker`]: each candidate name
/// becomes one rule rewriting that name to the speaker's `resolved_label`.
/// Matching is case-insensitive via the engine's Unicode fold.
///
/// Ambiguity: when the same candidate name (fold-equivalent) is owned by two
/// resolved speakers whose labels differ, that name is dropped entirely — no
/// replacement — rather than rewriting to an arbitrary label. A name shared by
/// equally-labeled speakers is kept (replacement is a no-op anyway).
///
/// Rules whose replacement equals the candidate name (fold-equivalent) are
/// skipped as identity no-ops. Only `segment.text` is touched; `keyterms` is
/// never modified by this pass.
pub fn replace_names_in_transcript(segments: &mut [Segment], resolved: &[ResolvedSpeaker]) {
    if segments.is_empty() || resolved.is_empty() {
        return;
    }

    // Fold-equivalent candidate names owned by two differently-labeled
    // speakers are ambiguous and must not be rewritten.
    let mut ambiguous: HashSet<String> = HashSet::new();
    let mut owner: HashMap<String, &str> = HashMap::new();
    for speaker in resolved {
        for name in &speaker.candidate_names {
            let folded = fold(name);
            if let Some(prev_label) = owner.get(&folded) {
                if *prev_label != speaker.resolved_label {
                    ambiguous.insert(folded);
                }
            } else {
                owner.insert(folded, speaker.resolved_label.as_str());
            }
        }
    }

    // Backing storage so the `Rule` borrows live for the whole pass.
    let mut canonicals: Vec<String> = Vec::new();
    let mut patterns: Vec<Vec<String>> = Vec::new();
    let mut replacements: Vec<String> = Vec::new();

    for speaker in resolved {
        if speaker.resolved_label.is_empty() {
            continue;
        }
        let label_folded = fold(&speaker.resolved_label);
        for name in &speaker.candidate_names {
            let folded = fold(name);
            if ambiguous.contains(&folded) || folded == label_folded {
                continue;
            }
            canonicals.push(name.clone());
            patterns.push(vec![name.clone()]);
            replacements.push(speaker.resolved_label.clone());
        }
    }

    let mut rules: Vec<Rule<'_>> = Vec::with_capacity(canonicals.len());
    for index in 0..canonicals.len() {
        rules.push(Rule {
            canonical: &canonicals[index],
            patterns: &patterns[index],
            replacement: Some(&replacements[index]),
            report_value: None,
        });
    }

    for segment in segments {
        if segment.text.is_empty() {
            continue;
        }
        let (rewritten, _matches) = sap_core::text::process(&segment.text, &rules);
        segment.text = rewritten;
    }
}

/// Fold `s` to lowercase, Unicode scalar by Unicode scalar (mirrors the
/// engine's case-insensitive fold).
fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(text: &str) -> Segment {
        Segment {
            start: 0.0,
            end: 1.0,
            speaker: sap_core::types::SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: text.into(),
            confidence: 0.9,
            snr: None,
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        }
    }

    fn speaker(user_id: &str, label: &str, names: &[&str]) -> ResolvedSpeaker {
        ResolvedSpeaker {
            user_id: user_id.into(),
            resolved_label: label.into(),
            candidate_names: names.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn candidate_name_replaced_with_label() {
        let mut segments = vec![segment("thanks Dr. Alice Smith")];
        let resolved = [speaker("alice", "Clinician", &["Dr. Alice Smith", "Alice"])];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "thanks Clinician");
    }

    #[test]
    fn case_insensitive_fold_match() {
        let mut segments = vec![segment("Thanks, DR. SMITH")];
        let resolved = [speaker("alice", "Clinician", &["dr. smith"])];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "Thanks, Clinician");
    }

    #[test]
    fn text_without_matches_unchanged() {
        let mut segments = vec![segment("no names here")];
        let resolved = [speaker("alice", "Clinician", &["Dr. Alice Smith"])];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "no names here");
    }

    #[test]
    fn ambiguous_shared_name_across_different_labels_untouched() {
        let mut segments = vec![segment("thanks Dr. Smith")];
        let resolved = [
            speaker("alice", "Clinician", &["Dr. Smith"]),
            speaker("bob", "Patient", &["Dr. Smith"]),
        ];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "thanks Dr. Smith");
    }

    #[test]
    fn shared_name_across_equal_labels_kept_but_identity_noop() {
        let mut segments = vec![segment("thanks Dr. Smith")];
        let resolved = [
            speaker("alice", "Clinician", &["Dr. Smith"]),
            speaker("bob", "Clinician", &["Dr. Smith"]),
        ];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "thanks Clinician");
    }

    #[test]
    fn identity_replacement_skipped() {
        let mut segments = vec![segment("Alice spoke")];
        let resolved = [speaker("alice", "Alice", &["Alice"])];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "Alice spoke");
    }

    #[test]
    fn empty_resolved_list_leaves_text_untouched() {
        let mut segments = vec![segment("thanks Dr. Smith")];
        replace_names_in_transcript(&mut segments, &[]);
        assert_eq!(segments[0].text, "thanks Dr. Smith");
    }

    #[test]
    fn keyterms_not_modified_by_pass() {
        let mut segments = vec![segment("thanks Dr. Smith")];
        segments[0].keyterms = Some(vec![sap_core::types::KeytermMatch {
            key: "CBT".into(),
            value: "cognitive behavioural therapy".into(),
            start_index: 0,
            end_index: 1,
            confidence: 1.0,
            replaced: false,
        }]);
        let resolved = [speaker("alice", "Clinician", &["Dr. Smith"])];
        replace_names_in_transcript(&mut segments, &resolved);
        assert_eq!(segments[0].text, "thanks Clinician");
        assert_eq!(segments[0].keyterms.as_ref().map(Vec::len), Some(1));
        assert_eq!(
            segments[0].keyterms.as_ref().map(|k| k[0].key.as_str()),
            Some("CBT")
        );
    }
}
