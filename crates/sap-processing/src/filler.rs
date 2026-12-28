//! Filler-word filtration over final transcript text.
//!
//! `filter_filler_words` removes disfluencies ("um", "uh", …) from the final
//! reconciled text. It runs last — after keyterm detection and find/replace
//! rewrites — so detection always matches the original wording.
//!
//! Matching is case-insensitive via Unicode lowercase folding (`char::to_lowercase`);
//! list entries are stored lowercase. A filler is removed only as a standalone
//! word — a maximal run of alphabetic characters delimited by whitespace, start/end
//! of text, or punctuation — never as a substring of a longer word (so
//! "umbrella" and "humble" survive).
//!
//! Removal drops the filler token plus one adjacent whitespace run so no
//! double-spacing results: the trailing run when present, otherwise the
//! leading run. Punctuation is preserved.
//!
//! For any language without an explicit list, [`CROSS_LINGUAL_DEFAULT`] is an
//! empty list — the conservative choice: unlisted languages are left
//! untouched, never over-filtered. Lists also avoid words with common
//! non-filler senses (such as "like") to preserve meaningful uses.

/// Conservative cross-lingual default: no filtering for unlisted languages.
pub const CROSS_LINGUAL_DEFAULT: &[&str] = &[];

/// A contiguous character range removed from the input text.
///
/// Offsets are `char` (Unicode scalar) indices, `end` exclusive, relative to
/// the text passed into [`remove_fillers`]. Deletions are returned sorted
/// ascending and non-overlapping, ready for offset remapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillerDeletion {
    /// First removed char index (inclusive).
    pub start: usize,
    /// One-past-the-last removed char index (exclusive).
    pub end: usize,
}

/// Per-language filler-word lists (lowercase; matched case-insensitively).
///
/// Shipped lists are conservative — unambiguous interjections only, never
/// words with a common non-filler sense.
#[must_use]
pub fn filler_words(language: &str) -> &'static [&'static str] {
    match language {
        "en" | "eng" => &["um", "uh", "erm", "hmm", "uhh", "umm"],
        "zh" | "cmn" => &["呃", "嗯"],
        "hi" => &["um", "अम्"],
        "ko" => &["음", "어"],
        "es" | "spa" => &["eh", "mmm"],
        "fr" | "fra" => &["euh"],
        _ => CROSS_LINGUAL_DEFAULT,
    }
}

/// Removes standalone filler tokens from `text` for `language`.
///
/// Returns the filtered text plus the ordered, non-overlapping deletions (in
/// the input text's coordinates) that produced it. A language with no list
/// (see [`filler_words`]) is a no-op: `(text, [])`.
#[must_use]
pub fn remove_fillers(text: &str, language: &str) -> (String, Vec<FillerDeletion>) {
    let words = filler_words(language);
    if words.is_empty() {
        return (text.to_string(), Vec::new());
    }

    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out: Vec<char> = Vec::with_capacity(n);
    let mut out_indices: Vec<usize> = Vec::with_capacity(n);
    let mut deletions: Vec<FillerDeletion> = Vec::new();
    // Original index up to which chars are already consumed by a deletion.
    // Stops leading-whitespace removal from re-claiming already-deleted chars.
    let mut deleted_until = 0usize;
    let mut i = 0usize;

    while i < n {
        let c = chars[i];
        if !c.is_alphabetic() {
            out.push(c);
            out_indices.push(i);
            i += 1;
            continue;
        }

        let start = i;
        let mut end = i;
        while end < n && chars[end].is_alphabetic() {
            end += 1;
        }
        let token: String = chars[start..end].iter().collect();
        let is_filler = words.iter().any(|word| fold(word) == fold(&token));
        if !is_filler {
            out.extend_from_slice(&chars[start..end]);
            out_indices.extend(start..end);
            i = end;
            continue;
        }

        // Drop the token. Prefer removing the trailing whitespace run; if
        // there is none, remove the leading whitespace run instead.
        let mut trailing = end;
        while trailing < n && chars[trailing].is_whitespace() {
            trailing += 1;
        }
        if trailing > end {
            deletions.push(FillerDeletion {
                start,
                end: trailing,
            });
            deleted_until = trailing;
            i = trailing;
        } else {
            let mut del_start = start;
            while del_start > deleted_until && chars[del_start - 1].is_whitespace() {
                del_start -= 1;
                out.pop();
                out_indices.pop();
            }
            deletions.push(FillerDeletion {
                start: del_start,
                end,
            });
            deleted_until = end;
            i = end;
        }
    }

    // Consecutive trailing fillers can strand the whitespace before the run.
    while out.last().is_some_and(|c| c.is_whitespace()) {
        let Some(orig_index) = out_indices.pop() else {
            break;
        };
        let Some(deletion) = deletions
            .iter_mut()
            .find(|deletion| deletion.start == orig_index + 1)
        else {
            out_indices.push(orig_index);
            break;
        };
        out.pop();
        deletion.start -= 1;
    }

    (out.iter().collect(), deletions)
}

/// Folds `s` to lowercase Unicode scalar by scalar, matching the text engine.
fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filler_words_known_languages() {
        assert!(!filler_words("en").is_empty());
        assert!(!filler_words("zh").is_empty());
        assert!(filler_words("cmn") == filler_words("zh"));
    }

    #[test]
    fn filler_words_unknown_language_is_empty_default() {
        assert!(filler_words("xx").is_empty());
        assert_eq!(filler_words("xx"), CROSS_LINGUAL_DEFAULT);
    }

    #[test]
    fn removes_standalone_fillers_start_middle_end() {
        // Given fillers at start, middle, and end
        // When removed
        let (text, _) = remove_fillers("um hello uh world um", "en");
        // Then only the standalone fillers vanish, single-spaced
        assert_eq!(text, "hello world");
    }

    #[test]
    fn preserves_filler_substrings_inside_longer_words() {
        // "umbrella" and "humble" contain "um" but must survive
        let (text, deletions) = remove_fillers("umbrella is humble", "en");
        assert_eq!(text, "umbrella is humble");
        assert!(deletions.is_empty());
    }

    #[test]
    fn preserves_meaningful_like() {
        let (text, deletions) = remove_fillers("I like it like that", "en");
        assert_eq!(text, "I like it like that");
        assert!(deletions.is_empty());
    }

    #[test]
    fn preserves_meaningful_er_mm_pues_hein() {
        // "ER" (emergency room), "mm" (millimetres), "pues", and "hein"
        // have common non-filler senses and must survive verbatim.
        for (input, language) in [
            ("go to the ER now", "en"),
            ("5 mm dose", "en"),
            ("pues si", "es"),
            ("hein?", "fr"),
        ] {
            let (text, deletions) = remove_fillers(input, language);
            assert_eq!(text, input);
            assert!(deletions.is_empty());
        }
    }

    #[test]
    fn trailing_filler_run_does_not_leave_trailing_space() {
        let (text, deletions) = remove_fillers("hello um uh", "en");
        assert_eq!(text, "hello");
        let chars: Vec<char> = "hello um uh".chars().collect();
        let kept: String = chars
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                !deletions
                    .iter()
                    .any(|deletion| *index >= deletion.start && *index < deletion.end)
            })
            .map(|(_, c)| *c)
            .collect();
        assert_eq!(kept, text);
    }

    #[test]
    fn preserves_case_insensitive_removal() {
        let (text, _) = remove_fillers("Uh Hmm ok", "en");
        assert_eq!(text, "ok");
    }

    #[test]
    fn keeps_punctuation_boundary() {
        // "um," — the comma is punctuation and stays
        let (text, _) = remove_fillers("hello um, world", "en");
        assert_eq!(text, "hello, world");
    }

    #[test]
    fn per_language_list_respected() {
        // Mandarin filler "呃" removed only for zh, not for en
        let (zh_text, zh_deletions) = remove_fillers("呃 你好 呃", "zh");
        assert_eq!(zh_text, "你好");
        assert!(!zh_deletions.is_empty());

        let (en_text, en_deletions) = remove_fillers("呃 你好 呃", "en");
        assert_eq!(en_text, "呃 你好 呃");
        assert!(en_deletions.is_empty());
    }

    #[test]
    fn unknown_language_is_noop() {
        let (text, deletions) = remove_fillers("um hello um", "xx");
        assert_eq!(text, "um hello um");
        assert!(deletions.is_empty());
    }

    #[test]
    fn multiple_filler_deletions_report_correct_offsets() {
        // "um uh ok" → "ok"; deletions: "um " [0,3), "uh " [3,6)
        let (text, deletions) = remove_fillers("um uh ok", "en");
        assert_eq!(text, "ok");
        assert_eq!(deletions.len(), 2);
        assert_eq!((deletions[0].start, deletions[0].end), (0, 3));
        assert_eq!((deletions[1].start, deletions[1].end), (3, 6));
    }

    #[test]
    fn mandarin_filler_offsets_are_char_based() {
        // "呃" is one char and its following space is one char: [0,2).
        let (text, deletions) = remove_fillers("呃 你好", "zh");
        assert_eq!(text, "你好");
        assert_eq!(deletions.len(), 1);
        assert_eq!((deletions[0].start, deletions[0].end), (0, 2));
    }

    #[test]
    fn unsegmented_cjk_run_is_not_split() {
        // No delimiter between "呃" and "你好": the whole run is one word and
        // the filler is a substring — conservative, never stripped.
        let (text, deletions) = remove_fillers("呃你好", "zh");
        assert_eq!(text, "呃你好");
        assert!(deletions.is_empty());
    }
}
