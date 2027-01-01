//! Literal span detection and rewrite engine shared by keyterm and find/replace passes.
//!
//! Matching is literal and case-insensitive via Unicode lowercase folding. At each
//! scan position the longest pattern wins; ties prefer earlier rules. Matches never
//! overlap. Offsets are Unicode scalar (`char`) indices into the original input,
//! with `end_index` exclusive.

/// A detection and optional rewrite rule.
///
/// `patterns` are alternate spellings; an empty list matches [`Rule::canonical`]
/// only. `replacement` rewrites matched spans, while `report_value` overrides the
/// reported value without rewriting.
#[derive(Debug, Clone, Copy)]
pub struct Rule<'a> {
    /// Term identity reported on matches.
    pub canonical: &'a str,
    /// Alternate spellings; empty means match `canonical` only.
    pub patterns: &'a [String],
    /// Rewrites matched spans when set.
    pub replacement: Option<&'a str>,
    /// Overrides the reported value when set.
    pub report_value: Option<&'a str>,
}

/// A detected span in the original input text.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanMatch {
    /// Canonical term identity of the matching rule.
    pub key: String,
    /// Reported value: `report_value`, else `replacement`, else `canonical`.
    pub value: String,
    /// Start character index into the original input (inclusive).
    pub start_index: i32,
    /// End character index into the original input (exclusive).
    pub end_index: i32,
    /// Detection confidence (`1.0` for exact literal matching).
    pub confidence: f64,
    /// Whether the matched span was rewritten.
    pub replaced: bool,
}

/// Detects spans against `text`, applying rewrites for rules with replacements.
///
/// Returns the resulting text and matches in scan order. Rules with an empty
/// canonical string and empty patterns are ignored.
#[must_use]
pub fn process(text: &str, rules: &[Rule<'_>]) -> (String, Vec<SpanMatch>) {
    if text.is_empty() {
        return (String::new(), Vec::new());
    }

    let mut original = Vec::with_capacity(text.len());
    let mut byte_starts = Vec::with_capacity(text.len());
    let mut byte_ends = Vec::with_capacity(text.len());
    let mut folded = Vec::with_capacity(text.len());
    let mut folded_to_original = Vec::with_capacity(text.len());
    for (byte, character) in text.char_indices() {
        let index = original.len();
        original.push(character);
        byte_starts.push(byte);
        byte_ends.push(byte + character.len_utf8());
        for lower in character.to_lowercase() {
            folded.push(lower);
            folded_to_original.push(index);
        }
    }

    struct Prepared<'a> {
        rule: &'a Rule<'a>,
        patterns: Vec<Vec<char>>,
    }

    let prepared: Vec<Prepared<'_>> = rules
        .iter()
        .filter(|rule| !rule.canonical.is_empty() || !rule.patterns.is_empty())
        .map(|rule| {
            let mut patterns: Vec<Vec<char>> = rule
                .patterns
                .iter()
                .filter(|pattern| !pattern.is_empty())
                .map(|pattern| fold(pattern))
                .collect();
            if patterns.is_empty() && !rule.canonical.is_empty() {
                patterns.push(fold(rule.canonical));
            }
            Prepared { rule, patterns }
        })
        .filter(|prepared| !prepared.patterns.is_empty())
        .collect();

    let mut output = String::with_capacity(text.len());
    let mut matches = Vec::new();
    let mut position = 0_usize;
    while position < folded.len() {
        let mut best: Option<(&Prepared<'_>, usize)> = None;
        for candidate in &prepared {
            for pattern in &candidate.patterns {
                let length = pattern.len();
                let longer = best.is_none_or(|(_, best_length)| length > best_length);
                if longer && folded[position..].starts_with(pattern) {
                    best = Some((candidate, length));
                }
            }
        }

        match best {
            Some((candidate, length)) => {
                let start = folded_to_original[position];
                let end = folded_to_original[position + length - 1] + 1;
                let value = candidate
                    .rule
                    .report_value
                    .or(candidate.rule.replacement)
                    .unwrap_or(candidate.rule.canonical);
                matches.push(SpanMatch {
                    key: candidate.rule.canonical.to_string(),
                    value: value.to_string(),
                    start_index: to_i32(start),
                    end_index: to_i32(end),
                    confidence: 1.0,
                    replaced: candidate.rule.replacement.is_some(),
                });
                match candidate.rule.replacement {
                    Some(replacement) => output.push_str(replacement),
                    None => output.push_str(&text[byte_starts[start]..byte_ends[end - 1]]),
                }
                position += length;
                while position < folded_to_original.len() && folded_to_original[position] < end {
                    position += 1;
                }
            }
            None => {
                let start = folded_to_original[position];
                output.push(original[start]);
                position += 1;
                while position < folded_to_original.len() && folded_to_original[position] == start {
                    position += 1;
                }
            }
        }
    }

    (output, matches)
}

pub(crate) fn fold(value: &str) -> Vec<char> {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<char>>()
}

fn to_i32(index: usize) -> i32 {
    i32::try_from(index).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn rule<'a>(
        canonical: &'a str,
        patterns: &'a [String],
        replacement: Option<&'a str>,
    ) -> Rule<'a> {
        Rule {
            canonical,
            patterns,
            replacement,
            report_value: None,
        }
    }

    #[test]
    fn annotate_only_reports_char_offsets() {
        let rules = [rule("Dr. Smith", &[], None)];
        let (text, matches) = process("Hi DR. SMITH", &rules);
        assert_eq!(text, "Hi DR. SMITH");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].key, "Dr. Smith");
        assert_eq!((matches[0].start_index, matches[0].end_index), (3, 12));
        assert_eq!(matches[0].confidence, 1.0);
        assert!(!matches[0].replaced);
    }

    #[test]
    fn replace_and_longest_match_preserve_original_offsets() {
        let short = patterns(&["foo"]);
        let long = patterns(&["foobar"]);
        let rules = [
            rule("short", &short, Some("S")),
            rule("long", &long, Some("L")),
        ];
        let (text, matches) = process("foobar and foo", &rules);
        assert_eq!(text, "L and S");
        assert_eq!(
            matches
                .iter()
                .map(|entry| (entry.key.as_str(), entry.start_index, entry.end_index))
                .collect::<Vec<_>>(),
            vec![("long", 0, 6), ("short", 11, 14)]
        );
    }

    #[test]
    fn mandarin_offsets_are_character_based() {
        let mandarin = patterns(&["你好"]);
        let rules = [rule("hi", &mandarin, Some("您"))];
        let (text, matches) = process("你好世界，你好", &rules);
        assert_eq!(text, "您世界，您");
        assert_eq!(
            matches
                .iter()
                .map(|entry| (entry.start_index, entry.end_index))
                .collect::<Vec<_>>(),
            vec![(0, 2), (5, 7)]
        );
    }

    #[test]
    fn group_variants_and_report_value() {
        let variants = patterns(&["CBT", "see BT"]);
        let rules = [Rule {
            canonical: "CBT",
            patterns: &variants,
            replacement: None,
            report_value: Some("Cognitive Behavioral Therapy"),
        }];
        let (_, matches) = process("we use see BT weekly", &rules);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].key, "CBT");
        assert_eq!(matches[0].value, "Cognitive Behavioral Therapy");
        assert_eq!((matches[0].start_index, matches[0].end_index), (7, 13));
    }
}
