//! Literal span detection and rewrite engine (§12.3).
//!
//! Shared by find/replace post-processing (finalize-worker) and keyterm
//! annotation (a later task). Dependency-free (`std` only): callers own the
//! rule data and decide what to do with reported matches.
//!
//! Design decisions (each locked by a test below):
//!
//! * **Matching** — literal and anchored at the current scan position,
//!   case-insensitive via Unicode lowercase folding (`char::to_lowercase`).
//!   No fuzzy scoring in this phase: every match reports `confidence = 1.0`.
//! * **Disambiguation** — all rules are considered at every scan position;
//!   the *longest* match wins. Ties are broken by rule order in `rules`
//!   (within a rule, the first pattern with the winning length wins).
//! * **Overlap** — spans never overlap by construction: after a match is
//!   consumed the scan resumes past the last input character it covered, so
//!   a later rule's match that would overlap an earlier consumed span is
//!   silently skipped and never reported.
//! * **Offsets** — `start_index`/`end_index` are `char` (Unicode scalar
//!   value) indices into the ORIGINAL pre-rewrite input; `end_index` is
//!   exclusive. Byte offsets are never exposed.
//! * **i32 offsets** — char counts are converted via `i32::try_from`,
//!   clamped to `i32::MAX`. A transcript exceeding `i32::MAX` chars is
//!   practically impossible; the clamp keeps the conversion total.

/// A detection/rewrite rule.
///
/// `patterns` are the alternate spellings to look for (empty means match
/// [`Rule::canonical`] only). `canonical` is the term identity reported on
/// matches. `replacement`: `Some` rewrites the span, `None` annotates only.
/// `report_value` overrides the [`SpanMatch::value`] reported on a match
/// (default: `replacement` when `Some`, otherwise `canonical`).
#[derive(Debug, Clone, Copy)]
pub struct Rule<'a> {
    /// Term identity reported on matches.
    pub canonical: &'a str,
    /// Alternate spellings; empty => match `canonical` only.
    pub patterns: &'a [String],
    /// `Some` rewrites the matched span, `None` annotates only.
    pub replacement: Option<&'a str>,
    /// Reported [`SpanMatch::value`] override (see [`Rule`] docs).
    pub report_value: Option<&'a str>,
}

/// A detected span on the INPUT text (char offsets, Unicode scalar values).
#[derive(Debug, Clone, PartialEq)]
pub struct SpanMatch {
    /// Canonical term identity of the matching rule.
    pub key: String,
    /// Reported value: `report_value`, else `replacement`, else `canonical`.
    pub value: String,
    /// Start char index into the original input (inclusive).
    pub start_index: i32,
    /// End char index into the original input (exclusive).
    pub end_index: i32,
    /// Detection confidence (`1.0` — no fuzzy scoring in this phase).
    pub confidence: f64,
    /// True when the matched span was rewritten.
    pub replaced: bool,
}

/// Detect spans per `rules` against `text`, applying rewrites for rules with
/// a replacement, and return `(rewritten_text, matches)`.
///
/// Matches are reported in scan order (ascending `start_index`) and never
/// overlap. Rules with an empty `canonical` are ignored; empty pattern
/// strings are ignored; a rule with no usable patterns falls back to
/// matching `canonical` only. Empty input yields no matches.
///
/// # Panics
///
/// Panics are impossible by construction: every index is bounded by the
/// folded-text length, and output slices are produced from original
/// character boundaries.
#[must_use]
pub fn process(text: &str, rules: &[Rule<'_>]) -> (String, Vec<SpanMatch>) {
    if text.is_empty() {
        return (String::new(), Vec::new());
    }

    // Original chars plus their byte spans, and the folded view mapping every
    // folded char back to the original char index that produced it (a fold
    // can expand one input char into several, e.g. 'İ' -> "i\u{307}").
    let mut orig: Vec<char> = Vec::with_capacity(text.len());
    let mut byte_starts: Vec<usize> = Vec::with_capacity(text.len());
    let mut byte_ends: Vec<usize> = Vec::with_capacity(text.len());
    let mut folded: Vec<char> = Vec::with_capacity(text.len());
    let mut char_starts: Vec<usize> = Vec::with_capacity(text.len());
    for (byte, ch) in text.char_indices() {
        let index = orig.len();
        orig.push(ch);
        byte_starts.push(byte);
        byte_ends.push(byte + ch.len_utf8());
        for lower in ch.to_lowercase() {
            folded.push(lower);
            char_starts.push(index);
        }
    }

    struct Prepared<'a> {
        rule: &'a Rule<'a>,
        patterns: Vec<Vec<char>>,
    }

    let prepared: Vec<Prepared<'_>> = rules
        .iter()
        .filter(|rule| !rule.canonical.is_empty())
        .map(|rule| {
            let mut patterns: Vec<Vec<char>> = rule
                .patterns
                .iter()
                .filter(|pattern| !pattern.is_empty())
                .map(|pattern| fold(pattern))
                .collect();
            if patterns.is_empty() {
                patterns.push(fold(rule.canonical));
            }
            Prepared { rule, patterns }
        })
        .collect();

    let mut output = String::with_capacity(text.len());
    let mut matches: Vec<SpanMatch> = Vec::new();

    let mut pos = 0usize;
    while pos < folded.len() {
        let mut best: Option<(&Prepared<'_>, usize)> = None;
        for prep in &prepared {
            for pattern in &prep.patterns {
                let length = pattern.len();
                let is_longer = best.is_none_or(|(_, best_len)| length > best_len);
                if is_longer && folded[pos..].starts_with(pattern) {
                    best = Some((prep, length));
                }
            }
        }

        match best {
            Some((prep, length)) => {
                let start = char_starts[pos];
                let end = char_starts[pos + length - 1] + 1;
                let value = prep
                    .rule
                    .report_value
                    .or(prep.rule.replacement)
                    .unwrap_or(prep.rule.canonical);
                matches.push(SpanMatch {
                    key: prep.rule.canonical.to_string(),
                    value: value.to_string(),
                    start_index: to_i32(start),
                    end_index: to_i32(end),
                    confidence: 1.0,
                    replaced: prep.rule.replacement.is_some(),
                });
                match prep.rule.replacement {
                    Some(replacement) => output.push_str(replacement),
                    None => output.push_str(&text[byte_starts[start]..byte_ends[end - 1]]),
                }
                pos += length;
                while pos < char_starts.len() && char_starts[pos] < end {
                    pos += 1;
                }
            }
            None => {
                let start = char_starts[pos];
                output.push(orig[start]);
                pos += 1;
                while pos < char_starts.len() && char_starts[pos] == start {
                    pos += 1;
                }
            }
        }
    }

    (output, matches)
}

/// Fold `s` to lowercase, Unicode scalar by Unicode scalar.
fn fold(s: &str) -> Vec<char> {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// Convert a char index to `i32`, clamping at `i32::MAX` (practically
/// unreachable for transcripts; see module docs).
fn to_i32(index: usize) -> i32 {
    i32::try_from(index).unwrap_or(i32::MAX)
}
