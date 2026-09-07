//! Diffing of fast-tier window text against accurate re-decoded text.

use sap_core::rover::{AlignmentOp, levenshtein_align};
use sap_live_core::events::CorrectionSpan;

/// A whitespace-delimited word and its half-open character range in the
/// source text.
struct Token {
    /// Character offset where the word starts (inclusive).
    start: usize,
    /// Character offset where the word ends (exclusive).
    end: usize,
    /// The exact substring as it appears in the source text.
    text: String,
}

/// The edit kind encoded by a [`CorrectionSpan`]'s text fields.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Replace: both `old_text` and `new_text` non-empty.
    Replace,
    /// Insert: `old_text` empty.
    Insert,
    /// Delete: `new_text` empty.
    Delete,
}

/// Tokenizes `text` into words on Unicode whitespace, recording each word's
/// character range in the original string.
fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut start = 0_usize;
    let mut word = String::new();
    let mut in_word = false;

    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if in_word {
                tokens.push(Token {
                    start,
                    end: idx,
                    text: std::mem::take(&mut word),
                });
                in_word = false;
            }
            continue;
        }
        if !in_word {
            start = idx;
            in_word = true;
        }
        word.push(ch);
    }
    if in_word {
        tokens.push(Token {
            start,
            end: text.chars().count(),
            text: word,
        });
    }
    tokens
}

/// Lowercases and trims a word for alignment.
fn normalize(word: &str) -> String {
    word.trim().to_lowercase()
}

/// The edit kind of a span, derived from which side carries text.
const fn kind(span: &CorrectionSpan) -> Kind {
    match (span.old_text.is_empty(), span.new_text.is_empty()) {
        (false, false) | (true, true) => Kind::Replace,
        (true, false) => Kind::Insert,
        (false, true) => Kind::Delete,
    }
}

/// Appends `word` to `target`, separated by a single space when `target` is
/// non-empty.
fn append_word(target: &mut String, word: &str) {
    if !target.is_empty() {
        target.push(' ');
    }
    target.push_str(word);
}

/// The character offset where the next inserted word lands: at the start of
/// the next unconsumed fast word, or the end of `fast_text` when trailing.
fn next_insert_at(tokens: &[Token], last_fast_idx: usize, fast_len: usize) -> usize {
    tokens.get(last_fast_idx + 1).map_or(fast_len, |t| t.start)
}

/// Pushes `span` onto `spans`, coalescing it with the previous span when both
/// share the same edit kind.
fn push_span(spans: &mut Vec<CorrectionSpan>, span: CorrectionSpan) {
    let Some(last) = spans.last_mut() else {
        spans.push(span);
        return;
    };
    let span_kind = kind(&span);
    if kind(last) != span_kind {
        spans.push(span);
        return;
    }
    match span_kind {
        Kind::Replace => {
            last.end_char = span.end_char;
            append_word(&mut last.old_text, &span.old_text);
            append_word(&mut last.new_text, &span.new_text);
        }
        Kind::Insert => append_word(&mut last.new_text, &span.new_text),
        Kind::Delete => {
            last.end_char = span.end_char;
            append_word(&mut last.old_text, &span.old_text);
        }
    }
}

/// Diffs fast-tier window text against the accurate re-decoded text,
/// producing character-offset correction spans for the fast text.
///
/// Offsets are half-open character ranges into `fast_text`. The edit kind is
/// implicit: replace (both texts non-empty), insert (`old_text` empty), or
/// delete (`new_text` empty). Consecutive spans of the same kind are
/// coalesced with single-space joins.
#[must_use]
pub fn diff_fast_vs_accurate(fast_text: &str, accurate_text: &str) -> Vec<CorrectionSpan> {
    let fast_tokens = tokenize(fast_text);
    let acc_tokens = tokenize(accurate_text);
    let fast_norm: Vec<String> = fast_tokens.iter().map(|t| normalize(&t.text)).collect();
    let acc_norm: Vec<String> = acc_tokens.iter().map(|t| normalize(&t.text)).collect();
    let ops = levenshtein_align(&fast_norm, &acc_norm);

    let fast_len = fast_text.chars().count();
    let mut insert_at = fast_tokens.first().map_or(fast_len, |t| t.start);
    let mut spans = Vec::new();

    for op in ops {
        match op {
            AlignmentOp::Match(fi, _) => {
                insert_at = next_insert_at(&fast_tokens, fi, fast_len);
            }
            AlignmentOp::Sub(fi, ai) => {
                let fast = &fast_tokens[fi];
                push_span(
                    &mut spans,
                    CorrectionSpan {
                        start_char: fast.start,
                        end_char: fast.end,
                        old_text: fast.text.clone(),
                        new_text: acc_tokens[ai].text.clone(),
                    },
                );
                insert_at = next_insert_at(&fast_tokens, fi, fast_len);
            }
            AlignmentOp::Insert(ai) => {
                push_span(
                    &mut spans,
                    CorrectionSpan {
                        start_char: insert_at,
                        end_char: insert_at,
                        old_text: String::new(),
                        new_text: acc_tokens[ai].text.clone(),
                    },
                );
            }
            AlignmentOp::Delete(fi) => {
                let fast = &fast_tokens[fi];
                push_span(
                    &mut spans,
                    CorrectionSpan {
                        start_char: fast.start,
                        end_char: fast.end,
                        old_text: fast.text.clone(),
                        new_text: String::new(),
                    },
                );
                insert_at = next_insert_at(&fast_tokens, fi, fast_len);
            }
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: usize, end: usize, old: &str, new: &str) -> CorrectionSpan {
        CorrectionSpan {
            start_char: start,
            end_char: end,
            old_text: old.to_string(),
            new_text: new.to_string(),
        }
    }

    #[test]
    fn test_identical_texts_no_corrections() {
        assert_eq!(
            diff_fast_vs_accurate("hello world", "hello world"),
            Vec::<CorrectionSpan>::new()
        );
    }

    #[test]
    fn test_single_substitution() {
        assert_eq!(
            diff_fast_vs_accurate("helo world", "hello world"),
            vec![span(0, 4, "helo", "hello")]
        );
    }

    #[test]
    fn test_single_insertion() {
        assert_eq!(
            diff_fast_vs_accurate("hello world", "hello big world"),
            vec![span(6, 6, "", "big")]
        );
    }

    #[test]
    fn test_single_deletion() {
        assert_eq!(
            diff_fast_vs_accurate("hello big world", "hello world"),
            vec![span(6, 9, "big", "")]
        );
    }

    #[test]
    fn test_multi_word_substitution() {
        assert_eq!(
            diff_fast_vs_accurate("the quick fox", "the fast brown fox"),
            vec![span(4, 4, "", "fast"), span(4, 9, "quick", "brown")]
        );
    }

    #[test]
    fn test_coalesce_consecutive_replace() {
        assert_eq!(
            diff_fast_vs_accurate("helo wrld", "hello world"),
            vec![span(0, 9, "helo wrld", "hello world")]
        );
    }

    #[test]
    fn test_coalesce_consecutive_insert() {
        assert_eq!(
            diff_fast_vs_accurate("hello world", "hello big beautiful world"),
            vec![span(6, 6, "", "big beautiful")]
        );
    }

    #[test]
    fn test_empty_fast() {
        assert_eq!(
            diff_fast_vs_accurate("", "hello"),
            vec![span(0, 0, "", "hello")]
        );
    }

    #[test]
    fn test_empty_accurate() {
        assert_eq!(
            diff_fast_vs_accurate("hello world", ""),
            vec![span(0, 11, "hello world", "")]
        );
    }

    #[test]
    fn test_unchanged_words_no_spans() {
        assert_eq!(
            diff_fast_vs_accurate("the cat sat", "the dog sat"),
            vec![span(4, 7, "cat", "dog")]
        );
    }
}
