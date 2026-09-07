//! Find/replace post-processing pass over finalized segments (§12.3).
//!
//! Runs on final segment text regardless of the reconciliation path. For
//! every [`FindReplaceEntry`]: detect `key` (or any `keys` alternate) as a
//! literal, case-insensitive span via [`sap_core::text::process`]; rewrite
//! the span to `value` when `replace` is `true`, annotate only when `false`;
//! record every match (replaced or not) in the segment's `keyterms` so the
//! later §12.5 annotation pass can merge and emit them.
//!
//! Reported [`KeytermMatch::value`] is always the entry's `value` — for
//! annotate-only entries that means the canonical expansion even though the
//! segment text is left untouched. This is achieved through
//! [`sap_core::text::Rule::report_value`].
//!
//! Segments with no matches are left untouched (their `keyterms` stays
//! `None`); pre-existing `keyterms` on matched segments are preserved and
//! extended, never overwritten.

use sap_core::text::{Rule, SpanMatch};
use sap_core::types::{FindReplaceEntry, KeytermMatch, Segment};

/// Run find/replace over `segments` in place, given request entries.
///
/// `None` or an empty entry list is a no-op. Offsets recorded in each
/// segment's `keyterms` are char indices into the segment's ORIGINAL
/// (pre-rewrite) text.
pub fn apply_find_replace(segments: &mut [Segment], entries: Option<&[FindReplaceEntry]>) {
    let Some(entries) = entries.filter(|list| !list.is_empty()) else {
        return;
    };

    for segment in segments {
        let (new_text, matches) = process_segment(&segment.text, entries);
        segment.text = new_text;
        if matches.is_empty() {
            continue;
        }
        let mut keyterms = segment.keyterms.take().unwrap_or_default();
        keyterms.extend(matches);
        segment.keyterms = Some(keyterms);
    }
}

/// Run find/replace over a single segment's text.
///
/// Returns the rewritten text plus the matches, whose offsets are char
/// indices into the ORIGINAL (pre-rewrite) text. An empty `entries` list is a
/// no-op returning the input text unchanged with no matches. The
/// orchestration (see `postprocess`) owns storage so it can merge keyterm
/// matches and remap offsets into the final published text.
#[must_use]
pub fn process_segment(text: &str, entries: &[FindReplaceEntry]) -> (String, Vec<KeytermMatch>) {
    if entries.is_empty() {
        return (text.to_string(), Vec::new());
    }

    // Own the pattern vectors so the rules can borrow them.
    let pattern_lists: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| match &entry.keys {
            Some(keys) => {
                let mut patterns = keys.clone();
                patterns.insert(0, entry.key.clone());
                patterns
            }
            None => Vec::new(),
        })
        .collect();

    let rules: Vec<Rule<'_>> = entries
        .iter()
        .zip(&pattern_lists)
        .map(|(entry, patterns)| Rule {
            canonical: &entry.key,
            patterns,
            replacement: entry.replace.then_some(entry.value.as_str()),
            report_value: (!entry.replace).then_some(entry.value.as_str()),
        })
        .collect();

    let (new_text, matches) = sap_core::text::process(text, &rules);
    (
        new_text,
        matches.into_iter().map(keyterm_from_span).collect(),
    )
}

/// Convert a generic span match into the request-facing keyterm record.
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

#[cfg(test)]
mod tests {
    use super::*;
    use sap_core::types::SpeakerCluster;

    fn seg(text: &str) -> Segment {
        Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".to_string(),
            text: text.to_string(),
            confidence: 0.9,
            escalated: false,
            escalation_failed: false,
            snr: None,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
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
        // Given a replace entry and a segment containing its term
        let mut segments = vec![seg("the acme report")];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&[entry("acme", "ACME Corp", true)]));
        // Then text is rewritten and the match is recorded
        assert_eq!(segments[0].text, "the ACME Corp report");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!(keyterms.len(), 1);
        assert_eq!(keyterms[0].key, "acme");
        assert_eq!(keyterms[0].value, "ACME Corp");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (4, 8));
        assert_eq!(keyterms[0].confidence, 1.0);
        assert!(keyterms[0].replaced);
    }

    #[test]
    fn replace_false_annotates_with_entry_value_but_keeps_text() {
        // Given an annotate-only entry
        let mut segments = vec![seg("the acme report")];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&[entry("acme", "ACME Corp", false)]));
        // Then text is untouched but the match carries the entry's value
        assert_eq!(segments[0].text, "the acme report");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!(keyterms[0].value, "ACME Corp");
        assert_eq!(keyterms[0].key, "acme");
        assert!(!keyterms[0].replaced);
    }

    #[test]
    fn both_entry_kinds_record_in_one_segment() {
        // Given one replace entry and one annotate-only entry
        let mut segments = vec![seg("acme and globex inc")];
        let entries = [
            entry("acme", "ACME Corp", true),
            entry("globex inc", "Globex Incorporated", false),
        ];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&entries));
        // Then only the replace entry rewrites; both are recorded
        assert_eq!(segments[0].text, "ACME Corp and globex inc");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!(keyterms.len(), 2);
        assert!(keyterms[0].replaced);
        assert!(!keyterms[1].replaced);
        assert_eq!(keyterms[1].value, "Globex Incorporated");
    }

    #[test]
    fn keys_variants_trigger_match_and_rewrite() {
        // Given an entry with alternate spellings
        let entry = FindReplaceEntry {
            key: "acme".into(),
            value: "ACME Corp".into(),
            replace: true,
            keys: Some(vec!["acme corp".into(), "acme co".into()]),
        };
        let mut segments = vec![seg("we run Acme Co now")];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&[entry]));
        // Then the variant span is rewritten via the canonical identity
        assert_eq!(segments[0].text, "we run ACME Corp now");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!(keyterms[0].key, "acme");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (7, 14));
    }

    #[test]
    fn multiple_rewrites_offsets_refer_to_original_text() {
        // Given two replace entries hitting the same segment
        let mut segments = vec![seg("alpha beta gamma")];
        let entries = [entry("alpha", "A", true), entry("gamma", "G", true)];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&entries));
        // Then both spans are rewritten and offsets index the ORIGINAL text
        assert_eq!(segments[0].text, "A beta G");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (0, 5));
        assert_eq!((keyterms[1].start_index, keyterms[1].end_index), (11, 16));
    }

    #[test]
    fn preserves_existing_keyterms() {
        // Given a segment that already carries keyterms from an earlier pass
        let mut segment = seg("acme rules");
        segment.keyterms = Some(vec![KeytermMatch {
            key: "older".into(),
            value: "older".into(),
            start_index: 0,
            end_index: 1,
            confidence: 1.0,
            replaced: false,
        }]);
        let mut segments = vec![segment];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&[entry("acme", "ACME Corp", true)]));
        // Then the new match extends, never overwrites, the existing list
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!(keyterms.len(), 2);
        assert_eq!(keyterms[0].key, "older");
        assert_eq!(keyterms[1].key, "acme");
    }

    #[test]
    fn none_or_empty_entries_are_noop() {
        let mut segments = vec![seg("keep me as is")];
        // When called with None
        apply_find_replace(&mut segments, None);
        // Then nothing changes
        assert_eq!(segments[0].text, "keep me as is");
        assert!(segments[0].keyterms.is_none());
        // When called with an empty list
        apply_find_replace(&mut segments, Some(&[]));
        // Then still nothing changes
        assert_eq!(segments[0].text, "keep me as is");
        assert!(segments[0].keyterms.is_none());
    }

    #[test]
    fn mandarin_offsets_are_char_based() {
        // Given a multibyte segment and an entry matching part of it
        let mut segments = vec![seg("你好世界")];
        let entries = [entry("世界", "earth", true)];
        // When the pass runs
        apply_find_replace(&mut segments, Some(&entries));
        // Then the rewrite and offsets are char-based
        assert_eq!(segments[0].text, "你好earth");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms populated");
        assert_eq!((keyterms[0].start_index, keyterms[0].end_index), (2, 4));
    }
}
