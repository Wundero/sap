//! Keyterm detection and final per-segment `keyterms[]` annotation (§12.5).
//!
//! Two responsibilities:
//!
//! 1. [`detect_keyterm_matches`] — annotate-only detection of the request's
//!    `keyterms` on segment text, reusing [`sap_core::text::process`].
//! 2. [`assemble_matches`] — merge keyterm matches with find/replace matches
//!    and **remap every offset into the FINAL published text**, applying the
//!    find/replace rewrite edits and then the filler deletions.
//!
//! # Offset remapping model
//!
//! [`Edit`] describes a contiguous source span `[start, end)` replaced by
//! `replacement_len` chars (a deletion is `replacement_len == 0`). Edits are
//! ordered ascending by `start` and non-overlapping. [`remap_offset`] maps a
//! single source offset through them with these edge rules:
//!
//! * an offset at-or-after an edit's `end` shifts by the edit's char delta;
//! * an offset **strictly inside** an edit collapses to the edit's mapped end
//!   (`start + delta + replacement_len`);
//! * an offset at-or-before an edit's `start` is unaffected by it.
//!
//! A replaced match's final span is its mapped start plus the replacement's
//! char count (its `value`); a non-replaced match maps both endpoints. A
//! filler deletion strictly inside a match therefore shrinks that match's
//! `end` naturally (its start is before the deletion, its end shifts back).

use sap_core::text::Rule;
use sap_core::types::{KeytermEntry, KeytermMatch};

use crate::filler::FillerDeletion;
use crate::find_replace::keyterm_from_span;

/// A single text edit: source chars `[start, end)` become `replacement_len`
/// target chars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edit {
    /// First source char index (inclusive).
    pub start: usize,
    /// One-past-the-last source char index (exclusive).
    pub end: usize,
    /// Number of target chars the span was replaced with (`0` = deletion).
    pub replacement_len: usize,
}

/// Detect annotate-only keyterm matches on `segment_text`.
///
/// Per [`KeytermEntry`]: the canonical spelling plus all variants become the
/// match patterns (a plain string yields one pattern; a group yields its
/// canonical followed by every key). Matches are never rewritten, always
/// report `key = canonical`, `value = canonical`, `confidence = 1.0`,
/// `replaced = false`, with offsets into the input text.
#[must_use]
pub fn detect_keyterm_matches(
    segment_text: &str,
    keyterms: Option<&[KeytermEntry]>,
) -> Vec<KeytermMatch> {
    let Some(keyterms) = keyterms.filter(|list| !list.is_empty()) else {
        return Vec::new();
    };

    // Own the pattern vectors so the rules can borrow them; canonical first.
    let patterns_by_entry: Vec<Vec<String>> = keyterms
        .iter()
        .map(|entry| {
            let canonical = entry.canonical();
            let mut patterns = vec![canonical];
            for variant in entry.variants() {
                if variant != patterns[0] {
                    patterns.push(variant);
                }
            }
            patterns
        })
        .collect();

    let rules: Vec<Rule<'_>> = keyterms
        .iter()
        .zip(&patterns_by_entry)
        .map(|(_, patterns)| Rule {
            canonical: &patterns[0],
            patterns,
            replacement: None,
            report_value: None,
        })
        .collect();

    let (_, matches) = sap_core::text::process(segment_text, &rules);
    matches.into_iter().map(keyterm_from_span).collect()
}

/// Merge keyterm and find/replace matches and remap all offsets into the
/// final published text.
///
/// `keyterm_matches` and `find_replace_matches` are both in the PRE-rewrite
/// (original segment) coordinates. `deletions` are the filler deletions in
/// the POST-rewrite coordinates. The result combines keyterm matches first,
/// then find/replace matches (identical spans across the two lists are not
/// deduplicated — they carry distinct provenance), every offset in FINAL-text
/// coordinates.
#[must_use]
pub fn assemble_matches(
    keyterm_matches: Vec<KeytermMatch>,
    find_replace_matches: Vec<KeytermMatch>,
    deletions: &[FillerDeletion],
) -> Vec<KeytermMatch> {
    // Rewrite edits derived from the replaced find/replace matches (already
    // in scan order, hence sorted ascending by start).
    let rewrite_edits: Vec<Edit> = find_replace_matches
        .iter()
        .filter(|m| m.replaced)
        .map(|m| Edit {
            start: to_usize(m.start_index),
            end: to_usize(m.end_index),
            replacement_len: m.value.chars().count(),
        })
        .collect();

    let deletion_edits: Vec<Edit> = deletions
        .iter()
        .map(|d| Edit {
            start: d.start,
            end: d.end,
            replacement_len: 0,
        })
        .collect();

    let mut out = Vec::with_capacity(keyterm_matches.len() + find_replace_matches.len());
    for m in keyterm_matches {
        out.push(remap_match(m, &rewrite_edits, &deletion_edits));
    }
    for m in find_replace_matches {
        out.push(remap_match(m, &rewrite_edits, &deletion_edits));
    }
    out
}

/// Remap a source char offset through a sorted, non-overlapping edit list.
///
/// See the module docs for the exact edge rules.
#[must_use]
pub fn remap_offset(offset: usize, edits: &[Edit]) -> usize {
    let mut delta: isize = 0;
    for edit in edits {
        if edit.end <= offset {
            delta += edit.replacement_len as isize - (edit.end - edit.start) as isize;
        } else if edit.start < offset {
            // Offset strictly inside the edit: collapse to the replacement end.
            return (edit.start as isize + delta + edit.replacement_len as isize) as usize;
        } else {
            break;
        }
    }
    (offset as isize + delta) as usize
}

/// Map one match: rewrite edits first (original → post-rewrite), then filler
/// deletions (post-rewrite → final).
fn remap_match(
    mut m: KeytermMatch,
    rewrite_edits: &[Edit],
    deletion_edits: &[Edit],
) -> KeytermMatch {
    let start = to_usize(m.start_index);
    let end = to_usize(m.end_index);
    let (post_start, post_end) = if m.replaced {
        let s = remap_offset(start, rewrite_edits);
        (s, s + m.value.chars().count())
    } else {
        (
            remap_offset(start, rewrite_edits),
            remap_offset(end, rewrite_edits),
        )
    };
    m.start_index = to_i32(remap_offset(post_start, deletion_edits));
    m.end_index = to_i32(remap_offset(post_end, deletion_edits));
    m
}

/// Convert a `KeytermMatch` char index (`i32`) to `usize`.
fn to_usize(offset: i32) -> usize {
    usize::try_from(offset).unwrap_or(0)
}

/// Convert a `usize` char index back to `i32`, clamping like `sap_core::text`.
fn to_i32(offset: usize) -> i32 {
    i32::try_from(offset).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(term: &str) -> KeytermEntry {
        KeytermEntry::Plain(term.into())
    }

    #[test]
    fn detect_plain_string_match() {
        let matches = detect_keyterm_matches("the acme report", Some(&[plain("acme")]));
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].key, "acme");
        assert_eq!(matches[0].value, "acme");
        assert_eq!((matches[0].start_index, matches[0].end_index), (4, 8));
        assert_eq!(matches[0].confidence, 1.0);
        assert!(!matches[0].replaced);
    }

    #[test]
    fn detect_group_canonical_and_variant() {
        let group = KeytermEntry::Group {
            keys: vec!["CBT".into(), "see BT".into()],
        };
        // Canonical is the longest variant ("see BT"); a variant match reports it.
        let matches = detect_keyterm_matches("we use CBT", Some(std::slice::from_ref(&group)));
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].key, "see BT");
        assert_eq!(matches[0].value, "see BT");
        assert_eq!((matches[0].start_index, matches[0].end_index), (7, 10));

        let matches = detect_keyterm_matches("see BT here", Some(&[group]));
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].key, "see BT");
        assert_eq!((matches[0].start_index, matches[0].end_index), (0, 6));
    }

    #[test]
    fn detect_none_or_empty_is_empty() {
        assert!(detect_keyterm_matches("text", None).is_empty());
        assert!(detect_keyterm_matches("text", Some(&[])).is_empty());
        assert!(detect_keyterm_matches("text", Some(&[plain("nope")])).is_empty());
    }

    #[test]
    fn remap_offset_shifts_after_and_keeps_before() {
        let edits = [Edit {
            start: 4,
            end: 8,
            replacement_len: 9,
        }];
        assert_eq!(remap_offset(0, &edits), 0);
        assert_eq!(remap_offset(4, &edits), 4);
        assert_eq!(remap_offset(8, &edits), 13); // 8 + (9 - 4)
        assert_eq!(remap_offset(10, &edits), 15);
    }

    #[test]
    fn remap_offset_inside_edit_collapses_to_replacement_end() {
        let edits = [Edit {
            start: 4,
            end: 8,
            replacement_len: 9,
        }];
        assert_eq!(remap_offset(6, &edits), 13); // collapse: start + delta + len = 4 + 0 + 9
    }

    #[test]
    fn remap_offset_deletion_inside_shrinks_later_positions() {
        let edits = [Edit {
            start: 5,
            end: 8,
            replacement_len: 0,
        }];
        assert_eq!(remap_offset(4, &edits), 4);
        assert_eq!(remap_offset(10, &edits), 7); // 10 - 3
    }

    #[test]
    fn assemble_replaced_match_final_offsets_point_into_final_text() {
        // find/replace "acme" -> "ACME Corp" (9 chars), keyterm none, no filler
        let find_replace = vec![KeytermMatch {
            key: "acme".into(),
            value: "ACME Corp".into(),
            start_index: 6,
            end_index: 10,
            confidence: 1.0,
            replaced: true,
        }];
        let out = assemble_matches(vec![], find_replace, &[]);
        assert_eq!(out.len(), 1);
        // final text "hello ACME Corp here": match starts at 6, length 9
        assert_eq!((out[0].start_index, out[0].end_index), (6, 15));
    }

    #[test]
    fn assemble_match_after_rewrite_shifts_by_delta() {
        // rewrite [0,5) "alpha" -> "A" (1 char), then annotate-only match after it
        let find_replace = vec![
            KeytermMatch {
                key: "alpha".into(),
                value: "A".into(),
                start_index: 0,
                end_index: 5,
                confidence: 1.0,
                replaced: true,
            },
            KeytermMatch {
                key: "gamma".into(),
                value: "gamma".into(),
                start_index: 11,
                end_index: 16,
                confidence: 1.0,
                replaced: false,
            },
        ];
        let out = assemble_matches(vec![], find_replace, &[]);
        assert_eq!(out[1].key, "gamma");
        // "alpha beta gamma" -> "A beta gamma": gamma was at [11,16), now [7,12)
        assert_eq!((out[1].start_index, out[1].end_index), (7, 12));
    }

    #[test]
    fn assemble_deletion_inside_match_shrinks_end() {
        // Match "hello um world" -> filler "um " removed at [6,9); the whole
        // span [0,16) shrinks to [0,13)
        let keyterm = vec![KeytermMatch {
            key: "hello um world".into(),
            value: "hello um world".into(),
            start_index: 0,
            end_index: 16,
            confidence: 1.0,
            replaced: false,
        }];
        let deletions = [FillerDeletion { start: 6, end: 9 }];
        let out = assemble_matches(keyterm, vec![], &deletions);
        assert_eq!((out[0].start_index, out[0].end_index), (0, 13));
    }

    #[test]
    fn assemble_full_pipeline_keyterm_phrase_containing_filler() {
        // keyterm "um acme" matched on original text; find/replace rewrites
        // "acme" -> "ACME Corp"; filler removes "um ". Final text is
        // "ACME Corp report".
        let keyterm = vec![KeytermMatch {
            key: "um acme".into(),
            value: "um acme".into(),
            start_index: 0,
            end_index: 7,
            confidence: 1.0,
            replaced: false,
        }];
        // "um acme report" -> "um ACME Corp report" (rewrite [3,7) "acme" -> 9 chars)
        let find_replace = vec![KeytermMatch {
            key: "acme".into(),
            value: "ACME Corp".into(),
            start_index: 3,
            end_index: 7,
            confidence: 1.0,
            replaced: true,
        }];
        // filler removes "um " [0,3)
        let deletions = [FillerDeletion { start: 0, end: 3 }];
        let out = assemble_matches(keyterm, find_replace, &deletions);
        // find/replace match maps to final text "ACME Corp report" [0,9)
        assert_eq!((out[1].start_index, out[1].end_index), (0, 9));
        // keyterm "um acme" maps: original [0,7) -> after rewrite [0,12) -> after filler [0,9)
        assert_eq!((out[0].start_index, out[0].end_index), (0, 9));
    }

    #[test]
    fn assemble_empty_when_no_matches() {
        assert!(assemble_matches(vec![], vec![], &[]).is_empty());
    }
}
