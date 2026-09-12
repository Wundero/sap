//! Fuzzy wake-phrase matching over fast-tier ASR spans.
//!
//! Matching is deliberately tolerant (edit-distance, not exact-string) so
//! admin-supplied phrases work with no training and no fixed vocabulary. This
//! is the compute-for-customizability tradeoff from the PRD §4.1: every
//! partial/final ASR span is matched against the phrase list with a tunable
//! tolerance, rather than a dedicated keyword-spotting model.
//!
//! # Algorithm
//!
//! 1. Both the phrase and the candidate text are normalized (lowercase,
//!    non-alphanumeric → spaces, whitespace collapsed).
//! 2. An empty normalized phrase never matches; empty text never matches.
//! 3. Fast path: if the normalized text *contains* the normalized phrase, it
//!    matches.
//! 4. Otherwise, compute the minimum Levenshtein distance between the
//!    normalized phrase and every substring window of the normalized text
//!    whose character length is within `[phrase_len - allowed, phrase_len +
//!    allowed]`, where `allowed = ceil(tolerance * phrase_len)` and `tolerance`
//!    is clamped to `0.0..=1.0`. The text matches if `min_distance <= allowed`.
//!
//! `tolerance == 0.0` degenerates to exact containment (step 3 only).
//! `allowed >= phrase_len` is rejected (at least one character must match), so
//! a tolerance of `1.0` still requires containment rather than matching
//! arbitrarily short unrelated text.

/// Fuzzy wake-phrase matcher over a fixed phrase list.
pub struct WakeMatcher {
    /// Original (configured) phrases, returned verbatim on a match.
    phrases: Vec<String>,
    /// Normalized forms, parallel to [`Self::phrases`].
    normalized: Vec<String>,
    /// Match tolerance, clamped to `0.0..=1.0`.
    tolerance: f64,
}

impl WakeMatcher {
    /// Build a matcher from the given phrases and tolerance.
    ///
    /// The tolerance is clamped to `0.0..=1.0`.
    #[must_use]
    pub fn new(phrases: &[String], tolerance: f64) -> Self {
        let normalized = phrases.iter().map(|phrase| normalize(phrase)).collect();
        Self {
            phrases: phrases.to_vec(),
            normalized,
            tolerance: tolerance.clamp(0.0, 1.0),
        }
    }

    /// Whether the phrase list is empty (so matching always returns `None`).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.phrases.is_empty()
    }

    /// Return the ORIGINAL configured phrase that matched `text`, if any.
    #[must_use]
    pub fn matches(&self, text: &str) -> Option<&str> {
        let norm_text = normalize(text);
        if norm_text.is_empty() {
            return None;
        }
        let text_chars: Vec<char> = norm_text.chars().collect();
        for (original, phrase) in self.phrases.iter().zip(&self.normalized) {
            if phrase.is_empty() {
                continue;
            }
            // Fast path: exact containment.
            if norm_text.contains(phrase.as_str()) {
                return Some(original.as_str());
            }
            let phrase_len = phrase.chars().count();
            let allowed = (self.tolerance * phrase_len as f64).ceil() as usize;
            // Reject window search when tolerance would allow matching
            // unrelated short text: at least one char must match.
            if allowed >= phrase_len {
                continue;
            }
            let phrase_chars: Vec<char> = phrase.chars().collect();
            let min_distance = min_window_distance(&text_chars, &phrase_chars, phrase_len, allowed);
            if min_distance <= allowed {
                return Some(original.as_str());
            }
        }
        None
    }
}

/// Normalize text for matching: lowercase, replace non-alphanumeric runs with a
/// single space, and collapse/trim surrounding whitespace.
#[must_use]
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = true;
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            last_was_space = false;
        } else if !last_was_space {
            out.push(' ');
            last_was_space = true;
        }
    }
    out.trim().to_string()
}

/// Levenshtein edit distance between two strings (character-granular).
#[must_use]
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    levenshtein_chars(&a, &b)
}

/// Character-level Levenshtein distance (classic two-row DP).
fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(curr[j] + 1);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Minimum Levenshtein distance between `phrase` and any substring window of
/// `text` whose length is within `[phrase_len - allowed, phrase_len + allowed]`.
fn min_window_distance(text: &[char], phrase: &[char], phrase_len: usize, allowed: usize) -> usize {
    let min_len = phrase_len.saturating_sub(allowed).max(1);
    let max_len = phrase_len + allowed;
    let mut best = usize::MAX;
    let mut len = min_len;
    while len <= max_len && len <= text.len() {
        for start in 0..=(text.len() - len) {
            let distance = levenshtein_chars(&text[start..start + len], phrase);
            best = best.min(distance);
        }
        len += 1;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_lowercases_and_strips_punctuation() {
        assert_eq!(normalize("Hey, SAP!!"), "hey sap");
        assert_eq!(normalize("  Hello   World  "), "hello world");
        assert_eq!(normalize("A-B_C"), "a b c");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn levenshtein_computes_edit_distance() {
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("abc", "abc"), 0);
        assert_eq!(levenshtein("flaw", "lawn"), 2);
    }

    #[test]
    fn exact_match_returns_original_phrase() {
        let matcher = WakeMatcher::new(&["hey sap".to_string()], 0.3);
        assert_eq!(matcher.matches("hey sap"), Some("hey sap"));
    }

    #[test]
    fn near_match_within_tolerance_matches() {
        let matcher = WakeMatcher::new(&["hey sap".to_string()], 0.3);
        // One extra character within tolerance 0.3 (allowed = 3).
        assert_eq!(matcher.matches("heyy sap"), Some("hey sap"));
        assert_eq!(matcher.matches("hey saap"), Some("hey sap"));
    }

    #[test]
    fn below_tolerance_does_not_match() {
        let matcher = WakeMatcher::new(&["hey sap".to_string()], 0.3);
        assert_eq!(matcher.matches("goodbye now"), None);
    }

    #[test]
    fn tolerance_zero_requires_exact_containment() {
        let matcher = WakeMatcher::new(&["hey sap".to_string()], 0.0);
        assert_eq!(matcher.matches("hey sap please"), Some("hey sap"));
        assert_eq!(matcher.matches("heyy sap"), None);
    }

    #[test]
    fn empty_phrase_list_never_matches() {
        let matcher = WakeMatcher::new(&[], 0.3);
        assert!(matcher.is_empty());
        assert_eq!(matcher.matches("hey sap"), None);
    }

    #[test]
    fn empty_text_never_matches() {
        let matcher = WakeMatcher::new(&["hey sap".to_string()], 0.3);
        assert_eq!(matcher.matches(""), None);
        assert_eq!(matcher.matches("   "), None);
    }

    #[test]
    fn matched_value_is_original_not_normalized() {
        let matcher = WakeMatcher::new(&["Hey, SAP!".to_string()], 0.3);
        assert_eq!(matcher.matches("hey sap"), Some("Hey, SAP!"));
    }

    #[test]
    fn punctuation_insensitive() {
        let matcher = WakeMatcher::new(&["hey sap".to_string()], 0.3);
        assert_eq!(matcher.matches("hey, sap!"), Some("hey sap"));
    }
}
