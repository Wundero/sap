//! Shared text-edit application and offset remapping helpers.
//!
//! Edits use Unicode scalar (`char`) indices into the original text with
//! `end` exclusive. They must be sorted ascending and non-overlapping. Applying
//! edits updates both an utterance's text and its word list so text, words,
//! timestamps, and speakers stay consistent.

use sap_domain::{ContestedSpan, Utterance, Word};

/// A single replacement of source chars `[start, end)` with `replacement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    /// First source char index to replace (inclusive).
    pub start: usize,
    /// One-past-the-last source char index to replace (exclusive).
    pub end: usize,
    /// Replacement text inserted for the span.
    pub replacement: String,
}

impl TextEdit {
    /// Creates a replacement for source chars `[start, end)`.
    #[must_use]
    pub fn new(start: usize, end: usize, replacement: impl Into<String>) -> Self {
        Self {
            start,
            end,
            replacement: replacement.into(),
        }
    }

    /// Number of chars the replacement contributes to the resulting text.
    #[must_use]
    pub fn replacement_len(&self) -> usize {
        self.replacement.chars().count()
    }
}

/// Applies sorted, non-overlapping char edits to `text`.
#[must_use]
pub fn apply_text_edits(text: &str, edits: &[TextEdit]) -> String {
    let chars: Vec<char> = text.chars().collect();
    apply_text_edits_to_chars(&chars, edits)
        .into_iter()
        .collect()
}

/// Maps a source char offset through sorted, non-overlapping edits.
///
/// An offset at or after an edit's end shifts by the accumulated delta; an
/// offset strictly inside an edit collapses to the edit's replacement end; an
/// offset at or before an edit's start is unaffected by that edit.
#[must_use]
pub fn remap_offset(offset: usize, edits: &[TextEdit]) -> usize {
    let mut delta: isize = 0;
    for edit in edits {
        let replacement_len = isize::try_from(edit.replacement_len()).unwrap_or(isize::MAX);
        let original_len =
            isize::try_from(edit.end.saturating_sub(edit.start)).unwrap_or(isize::MAX);
        if edit.end <= offset {
            delta += replacement_len - original_len;
        } else if edit.start < offset {
            let base = isize::try_from(edit.start).unwrap_or(isize::MAX);
            let mapped = base + delta + replacement_len;
            return usize::try_from(mapped).unwrap_or(0);
        } else {
            break;
        }
    }
    let mapped = isize::try_from(offset)
        .unwrap_or(isize::MAX)
        .saturating_add(delta);
    usize::try_from(mapped).unwrap_or(0)
}

/// Applies edits to an utterance's text and word list in place.
///
/// Words overlapping an edit are rewritten or merged; a merged word inherits
/// the first overlapped word's start and the last overlapped word's end so
/// timings cover the replaced audio span. Unaffected words keep their exact
/// timestamps, confidence, text, and order. The utterance speaker is untouched.
pub fn apply_utterance_edits(utterance: &mut Utterance, edits: &[TextEdit]) {
    if edits.is_empty() {
        return;
    }
    let original: Vec<char> = utterance.text.chars().collect();
    let old_word_ids: Vec<uuid::Uuid> = utterance.words.iter().map(|word| word.id).collect();
    let old_spans = utterance.contested_spans.clone();
    let mut current = original.clone();
    let mut shift: isize = 0;
    let mut aligned = align_words(&original, &utterance.words);
    let Some(mut words) = aligned.take() else {
        // Word boundaries cannot be mapped through edits when words diverge from
        // the utterance text; clear them instead of publishing stale word text.
        utterance.text = apply_text_edits_to_chars(&original, edits)
            .into_iter()
            .collect();
        utterance.words.clear();
        utterance.contested_spans.clear();
        return;
    };

    for edit in edits {
        let cur_s = shifted(edit.start, shift).min(current.len());
        let cur_e = shifted(edit.end, shift).max(cur_s).min(current.len());
        let replacement: Vec<char> = edit.replacement.chars().collect();
        let delta = isize::try_from(replacement.len()).unwrap_or(isize::MAX)
            - isize::try_from(cur_e - cur_s).unwrap_or(isize::MAX);

        let touched: Vec<usize> = words
            .iter()
            .enumerate()
            .filter(|(_, word)| {
                word.core_end > word.core_start && word.core_start < cur_e && word.core_end > cur_s
            })
            .map(|(index, _)| index)
            .collect();

        if let (Some(&first), Some(&last)) = (touched.first(), touched.last()) {
            let first_full_start = words[first]
                .core_start
                .saturating_sub(words[first].prefix_len);
            let last_full_end = words[last].core_end + words[last].suffix_len;
            let prefix: Vec<char> = if cur_s > first_full_start {
                current[first_full_start..cur_s].to_vec()
            } else {
                Vec::new()
            };
            let suffix: Vec<char> = if cur_e < last_full_end {
                current[cur_e..last_full_end].to_vec()
            } else {
                Vec::new()
            };
            let mut merged_chars =
                Vec::with_capacity(prefix.len() + replacement.len() + suffix.len());
            merged_chars.extend(prefix);
            merged_chars.extend(&replacement);
            merged_chars.extend(suffix);
            let merged_start_ms = words[first].start_ms;
            let merged_end_ms = words[last].end_ms;
            let merged_confidence = words[first].confidence;
            let new_full_start = if cur_s > first_full_start {
                first_full_start
            } else {
                cur_s
            };

            let mut next_words: Vec<WorkWord> = Vec::with_capacity(words.len());
            next_words.extend(words[..first].iter().cloned());
            if !merged_chars.is_empty() && !merged_chars.iter().all(|c| c.is_whitespace()) {
                let leading = merged_chars
                    .iter()
                    .take_while(|c| c.is_whitespace())
                    .count();
                let trailing = merged_chars
                    .iter()
                    .rev()
                    .take_while(|c| c.is_whitespace())
                    .count();
                next_words.push(WorkWord {
                    id: words[first].id,
                    start_ms: merged_start_ms,
                    end_ms: merged_end_ms,
                    confidence: merged_confidence,
                    estimated: words[first].estimated,
                    prefix_len: leading,
                    suffix_len: trailing,
                    core_start: new_full_start + leading,
                    core_end: new_full_start + merged_chars.len() - trailing,
                });
            } else if !merged_chars.is_empty()
                && let Some(previous) = next_words.last_mut()
                && previous.core_end + previous.suffix_len == new_full_start
            {
                previous.suffix_len += merged_chars.len();
            }
            for word in &words[last + 1..] {
                let mut word = word.clone();
                let full_start = word.core_start.saturating_sub(word.prefix_len);
                if full_start >= cur_e {
                    word.core_start = shifted_usize(word.core_start, delta);
                    word.core_end = shifted_usize(word.core_end, delta);
                } else {
                    let overlap_start = cur_s.max(full_start);
                    let overlap_end = cur_e.min(word.core_start);
                    let overlap = overlap_end.saturating_sub(overlap_start);
                    word.prefix_len = word.prefix_len.saturating_sub(overlap);
                    word.core_start = shifted_usize(word.core_start, delta);
                    word.core_end = shifted_usize(word.core_end, delta);
                }
                next_words.push(word);
            }
            words = next_words;
        } else {
            for word in &mut words {
                let full_start = word.core_start.saturating_sub(word.prefix_len);
                let full_end = word.core_end + word.suffix_len;
                if full_end <= cur_s {
                    continue;
                }
                if full_start >= cur_e {
                    word.core_start = shifted_usize(word.core_start, delta);
                    word.core_end = shifted_usize(word.core_end, delta);
                    continue;
                }
                if word.core_start >= cur_e && cur_e <= word.core_end {
                    let overlap = cur_e
                        .min(word.core_start)
                        .saturating_sub(cur_s.max(full_start));
                    let mut new_prefix = word.prefix_len.saturating_sub(overlap);
                    if !replacement.is_empty() && cur_s >= full_start && cur_e <= word.core_start {
                        new_prefix += replacement.len();
                    }
                    word.prefix_len = new_prefix;
                    word.core_start = shifted_usize(word.core_start, delta);
                    word.core_end = shifted_usize(word.core_end, delta);
                } else if word.core_end <= cur_s {
                    let overlap = cur_e.min(full_end).saturating_sub(cur_s.max(word.core_end));
                    let mut new_suffix = word.suffix_len.saturating_sub(overlap);
                    if !replacement.is_empty() && cur_s >= word.core_end && cur_e <= full_end {
                        new_suffix += replacement.len();
                    }
                    word.suffix_len = new_suffix;
                }
            }
        }

        current.splice(cur_s..cur_e, replacement);
        shift += delta;
    }

    let mut rebuilt: Vec<Word> = Vec::with_capacity(words.len());
    for word in words {
        let mut full_start = word.core_start.saturating_sub(word.prefix_len);
        let full_end = (word.core_end + word.suffix_len).min(current.len());
        if full_start > full_end {
            continue;
        }
        if rebuilt.is_empty()
            && full_start <= current.len()
            && current[..full_start].iter().all(|c| c.is_whitespace())
        {
            full_start = 0;
        }
        let text: String = current[full_start..full_end].iter().collect();
        if text.trim().is_empty() {
            continue;
        }
        rebuilt.push(Word {
            id: word.id,
            start_ms: word.start_ms,
            end_ms: word.end_ms,
            text,
            confidence: word.confidence,
            estimated: word.estimated,
        });
    }
    utterance.words = rebuilt;
    utterance.text = current.into_iter().collect();
    utterance.contested_spans = remap_word_spans(&old_spans, &old_word_ids, &utterance.words);
}

fn remap_word_spans(
    spans: &[ContestedSpan],
    old_word_ids: &[uuid::Uuid],
    new_words: &[Word],
) -> Vec<ContestedSpan> {
    if spans.is_empty() {
        return Vec::new();
    }
    if old_word_ids.is_empty() || new_words.is_empty() {
        return Vec::new();
    }
    spans
        .iter()
        .filter_map(|span| {
            if span.start_word >= old_word_ids.len() || span.end_word >= old_word_ids.len() {
                return None;
            }
            let mapped: Vec<usize> = (span.start_word..=span.end_word)
                .filter_map(|old_index| {
                    let id = old_word_ids.get(old_index)?;
                    new_words.iter().position(|word| word.id == *id)
                })
                .collect();
            let start_word = *mapped.iter().min()?;
            let end_word = *mapped.iter().max()?;
            let slice = new_words.get(start_word..=end_word)?;
            let first = slice.first()?;
            let last = slice.last()?;
            Some(ContestedSpan {
                start_word,
                end_word,
                start_ms: first.start_ms,
                end_ms: last.end_ms,
                text: span_text(slice),
                margin: span.margin,
            })
        })
        .collect()
}

fn span_text(words: &[Word]) -> String {
    let mut text = String::new();
    for word in words {
        let trimmed = word.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !text.is_empty() && !crate::rover::joins_without_space(&text, trimmed, false) {
            text.push(' ');
        }
        text.push_str(trimmed);
    }
    text
}

#[derive(Clone)]
struct WorkWord {
    id: uuid::Uuid,
    start_ms: u64,
    end_ms: u64,
    confidence: Option<f32>,
    estimated: bool,
    prefix_len: usize,
    suffix_len: usize,
    core_start: usize,
    core_end: usize,
}

fn align_words(text: &[char], words: &[Word]) -> Option<Vec<WorkWord>> {
    let mut result = Vec::with_capacity(words.len());
    let mut cursor = 0_usize;
    for word in words {
        let chars: Vec<char> = word.text.chars().collect();
        let leading = chars.iter().take_while(|c| c.is_whitespace()).count();
        let trailing = chars.iter().rev().take_while(|c| c.is_whitespace()).count();
        let core_end_in_word = chars.len().saturating_sub(trailing);
        let (full_start, full_end) = if let Some(start) = find_chars(text, &chars, cursor) {
            (start, start + chars.len())
        } else if core_end_in_word > leading {
            let core = &chars[leading..core_end_in_word];
            let core_start = find_chars_ignore_case(text, core, cursor)?;
            let full_start = core_start.saturating_sub(leading);
            (
                full_start,
                (core_start + core.len() + trailing).min(text.len()),
            )
        } else {
            return None;
        };
        let core_start = full_start + leading;
        let core_end = full_end.saturating_sub(trailing);
        if core_end <= core_start {
            return None;
        }
        cursor = full_end;
        result.push(WorkWord {
            id: word.id,
            start_ms: word.start_ms,
            end_ms: word.end_ms,
            confidence: word.confidence,
            estimated: word.estimated,
            prefix_len: leading,
            suffix_len: trailing,
            core_start,
            core_end,
        });
    }
    Some(result)
}

fn find_chars(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    (from..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()] == *needle)
}

fn find_chars_ignore_case(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    let needle_folded: Vec<char> = needle.iter().flat_map(|c| c.to_lowercase()).collect();
    let mut folded = Vec::new();
    let mut map = Vec::new();
    for (index, character) in haystack.iter().enumerate() {
        for lower in character.to_lowercase() {
            folded.push(lower);
            map.push(index);
        }
    }
    let first = map.iter().position(|&index| index >= from)?;
    if first + needle_folded.len() > folded.len() {
        return None;
    }
    (first..=folded.len() - needle_folded.len())
        .find(|&index| {
            map[index] >= from && folded[index..index + needle_folded.len()] == needle_folded[..]
        })
        .map(|index| map[index])
}

fn apply_text_edits_to_chars(chars: &[char], edits: &[TextEdit]) -> Vec<char> {
    let mut output = Vec::with_capacity(chars.len());
    let mut position = 0_usize;
    for edit in edits {
        let start = edit.start.min(chars.len()).max(position);
        let end = edit.end.min(chars.len()).max(start);
        output.extend_from_slice(&chars[position..start]);
        output.extend(edit.replacement.chars());
        position = end;
    }
    output.extend_from_slice(&chars[position.min(chars.len())..]);
    output
}

fn shifted(offset: usize, shift: isize) -> usize {
    let value = isize::try_from(offset)
        .unwrap_or(isize::MAX)
        .saturating_add(shift);
    usize::try_from(value).unwrap_or(0)
}

fn shifted_usize(offset: usize, delta: isize) -> usize {
    shifted(offset, delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn utterance(text: &str, words: &[(&str, u64, u64)]) -> Utterance {
        Utterance {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1000,
            text: text.into(),
            speaker: None,
            words: words
                .iter()
                .map(|(text, start, end)| Word {
                    id: Uuid::new_v4(),
                    start_ms: *start,
                    end_ms: *end,
                    text: (*text).into(),
                    confidence: Some(0.8),
                    estimated: false,
                })
                .collect(),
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

    #[test]
    fn remap_offset_shifts_collapses_and_preserves() {
        let edits = [TextEdit::new(4, 8, "ACME Corp")];
        assert_eq!(remap_offset(0, &edits), 0);
        assert_eq!(remap_offset(4, &edits), 4);
        assert_eq!(remap_offset(6, &edits), 13);
        assert_eq!(remap_offset(10, &edits), 15);
    }

    #[test]
    fn single_word_rewrite_updates_text_and_keeps_timestamps() {
        let mut utterance = utterance(
            "the acme report",
            &[("the", 0, 100), (" acme", 100, 400), (" report", 400, 900)],
        );
        apply_utterance_edits(&mut utterance, &[TextEdit::new(4, 8, "ACME Corp")]);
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
        assert_eq!(
            (utterance.words[2].start_ms, utterance.words[2].end_ms),
            (400, 900)
        );
    }

    #[test]
    fn multi_word_rewrite_merges_words_and_spans_timestamps() {
        let mut utterance = utterance(
            "acme and globex inc",
            &[
                ("acme", 0, 200),
                ("and", 200, 400),
                ("globex", 400, 600),
                ("inc", 600, 800),
            ],
        );
        apply_utterance_edits(
            &mut utterance,
            &[TextEdit::new(9, 19, "Globex Incorporated")],
        );
        assert_eq!(utterance.text, "acme and Globex Incorporated");
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["acme", "and", "Globex Incorporated"]
        );
        assert_eq!(
            (utterance.words[2].start_ms, utterance.words[2].end_ms),
            (400, 800)
        );
    }

    #[test]
    fn deletion_removes_whole_word_without_retiming_next_word() {
        let mut utterance = utterance("um hello", &[("um", 0, 200), (" hello", 200, 700)]);
        apply_utterance_edits(&mut utterance, &[TextEdit::new(0, 3, "")]);
        assert_eq!(utterance.text, "hello");
        assert_eq!(utterance.words.len(), 1);
        assert_eq!(utterance.words[0].text, "hello");
        assert_eq!(
            (utterance.words[0].start_ms, utterance.words[0].end_ms),
            (200, 700)
        );
    }

    #[test]
    fn deletion_at_utterance_start_keeps_leading_whitespace_in_words() {
        let mut utterance = utterance(" um hello", &[(" um", 0, 200), (" hello", 200, 700)]);
        apply_utterance_edits(&mut utterance, &[TextEdit::new(1, 4, "")]);
        assert_eq!(utterance.text, " hello");
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<String>(),
            utterance.text
        );
    }

    #[test]
    fn unaligned_words_are_cleared_when_text_is_rewritten() {
        let mut utterance = utterance(
            "the acme report",
            &[("the", 0, 100), ("acme!", 100, 400), ("report", 400, 900)],
        );
        apply_utterance_edits(&mut utterance, &[TextEdit::new(4, 8, "ACME Corp")]);
        assert_eq!(utterance.text, "the ACME Corp report");
        assert!(utterance.words.is_empty());
        assert_eq!((utterance.start_ms, utterance.end_ms), (0, 1000));
    }
    #[test]
    fn word_edits_remap_contested_spans_with_new_indices_times_and_text() {
        let mut utterance = utterance(
            "um hello brave",
            &[("um", 0, 100), (" hello", 100, 400), (" brave", 400, 800)],
        );
        utterance.contested_spans = vec![ContestedSpan {
            start_word: 1,
            end_word: 2,
            start_ms: 100,
            end_ms: 800,
            text: "hello brave".into(),
            margin: 0.4,
        }];
        apply_utterance_edits(&mut utterance, &[TextEdit::new(0, 3, "")]);
        assert_eq!(utterance.text, "hello brave");
        assert_eq!(utterance.contested_spans.len(), 1);
        let span = &utterance.contested_spans[0];
        assert_eq!((span.start_word, span.end_word), (0, 1));
        assert_eq!((span.start_ms, span.end_ms), (100, 800));
        assert_eq!(span.text, "hello brave");
        assert_eq!(span.margin, 0.4);
    }

    #[test]
    fn cleared_words_clear_stale_contested_spans() {
        let mut utterance = utterance("hello acme", &[("hello", 0, 400), (" acme!", 400, 800)]);
        utterance.contested_spans = vec![ContestedSpan {
            start_word: 0,
            end_word: 1,
            start_ms: 0,
            end_ms: 800,
            text: "hello acme!".into(),
            margin: 0.4,
        }];
        apply_utterance_edits(&mut utterance, &[TextEdit::new(6, 10, "ACME")]);
        assert!(utterance.words.is_empty());
        assert!(utterance.contested_spans.is_empty());
    }
}
