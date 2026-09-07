//! Integration tests for the span-detection engine (public API only).

use sap_core::text::{Rule, process};

fn rule<'a>(canonical: &'a str, patterns: &'a [String], replacement: Option<&'a str>) -> Rule<'a> {
    Rule {
        canonical,
        patterns,
        replacement,
        report_value: None,
    }
}

fn patterns(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn replace_rewrites_span_when_rule_has_replacement() {
    // Given a replace rule and a text containing a case-variant of it
    let rules = [rule("acme", &[], Some("ACME Corp"))];
    // When processed
    let (text, matches) = process("the Acme report", &rules);
    // Then the span is rewritten and one match is reported
    assert_eq!(text, "the ACME Corp report");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, "acme");
    assert_eq!(matches[0].value, "ACME Corp");
    assert_eq!(matches[0].start_index, 4);
    assert_eq!(matches[0].end_index, 8);
    assert_eq!(matches[0].confidence, 1.0);
    assert!(matches[0].replaced);
}

#[test]
fn annotate_only_leaves_text_unchanged_when_no_replacement() {
    // Given a rule without a replacement
    let rules = [rule("acme", &[], None)];
    // When processed
    let (text, matches) = process("the Acme report", &rules);
    // Then text is untouched and the match is still recorded
    assert_eq!(text, "the Acme report");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, "acme");
    assert!(!matches[0].replaced);
}

#[test]
fn report_value_overrides_match_value_when_set() {
    // Given an annotate-only rule with an explicit report value
    let rules = [Rule {
        canonical: "acme",
        patterns: &[],
        replacement: None,
        report_value: Some("ACME Corp"),
    }];
    // When processed
    let (text, matches) = process("acme here", &rules);
    // Then text stays but the reported value is the override
    assert_eq!(text, "acme here");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].value, "ACME Corp");
    assert!(!matches[0].replaced);
}

#[test]
fn group_variants_each_trigger_match() {
    // Given a rule with alternate spellings
    let group = patterns(&["acme corp", "acme co"]);
    let rules = [rule("acme", &group, None)];
    // When the text contains the second variant
    let (_, matches) = process("we run Acme Co now", &rules);
    // Then that variant is matched with the canonical key
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, "acme");
    assert_eq!(matches[0].start_index, 7);
    assert_eq!(matches[0].end_index, 14);
}

#[test]
fn longest_match_wins_at_same_position() {
    // Given a short rule and a long rule both matching at position 0
    let short = patterns(&["foo"]);
    let long = patterns(&["foobar"]);
    let rules = [
        rule("short", &short, Some("S")),
        rule("long", &long, Some("L")),
    ];
    // When processed against text where both patterns apply at char 0
    let (text, matches) = process("foobar", &rules);
    // Then the longest match wins
    assert_eq!(text, "L");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, "long");
}

#[test]
fn tie_at_same_position_prefers_first_rule() {
    // Given two rules whose patterns match identically at position 0
    let shared = patterns(&["abc"]);
    let rules = [
        rule("first", &shared, Some("X")),
        rule("second", &shared, Some("Y")),
    ];
    // When both rules can match the same span
    let (text, matches) = process("abc", &rules);
    // Then the first rule wins the tie
    assert_eq!(text, "X");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, "first");
}

#[test]
fn two_non_overlapping_replacements_keep_original_offsets() {
    // Given two replace rules matching at different positions
    let rules = [rule("foo", &[], Some("F")), rule("bar", &[], Some("B"))];
    // When processed against a string containing both
    let (text, matches) = process("foo and bar", &rules);
    // Then both spans are rewritten and offsets refer to the ORIGINAL text
    assert_eq!(text, "F and B");
    assert_eq!(matches.len(), 2);
    assert_eq!((matches[0].start_index, matches[0].end_index), (0, 3));
    assert_eq!((matches[1].start_index, matches[1].end_index), (8, 11));
}

#[test]
fn overlapping_later_match_is_skipped() {
    // Given two rules where the second would overlap the first's span
    let foob = patterns(&["foob"]);
    let obar = patterns(&["obar"]);
    let rules = [
        rule("first", &foob, Some("X")),
        rule("second", &obar, Some("Y")),
    ];
    // When processed against "foobar" (second rule starts inside the span)
    let (text, matches) = process("foobar", &rules);
    // Then only the first (non-overlapping) match is reported
    assert_eq!(text, "Xar");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, "first");
}

#[test]
fn case_insensitive_unicode_fold_matches() {
    // Given a lowercase pattern
    let rules = [rule("dr. smith", &[], Some("Dr. Smith"))];
    // When the text has mixed case
    let (_, matches) = process("DR. SMITH", &rules);
    // Then the match is found
    assert_eq!(matches.len(), 1);
    assert_eq!((matches[0].start_index, matches[0].end_index), (0, 9));
}

#[test]
fn mandarin_multiple_rewrites_have_char_offsets() {
    // Given a rule matching a Mandarin word (multibyte, no ASCII fallback)
    let mandarin = patterns(&["你好"]);
    let rules = [rule("hi", &mandarin, Some("您"))];
    // When processed against a string containing it twice
    let (text, matches) = process("你好世界，你好", &rules);
    // Then both spans are rewritten and offsets are char-based
    assert_eq!(text, "您世界，您");
    assert_eq!(matches.len(), 2);
    assert_eq!((matches[0].start_index, matches[0].end_index), (0, 2));
    assert_eq!((matches[1].start_index, matches[1].end_index), (5, 7));
}

#[test]
fn empty_patterns_falls_back_to_canonical() {
    // Given a rule with no alternate spellings
    let rules = [rule("acme", &[], Some("X"))];
    // When the canonical itself appears
    let (text, matches) = process("acme!", &rules);
    // Then it is matched via the canonical fallback
    assert_eq!(text, "X!");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, "acme");
}

#[test]
fn empty_canonical_rule_is_ignored() {
    // Given a rule with an empty canonical but a usable pattern
    let acme = patterns(&["acme"]);
    let rules = [rule("", &acme, Some("X"))];
    // When processed
    let (text, matches) = process("acme", &rules);
    // Then the rule is ignored entirely
    assert_eq!(text, "acme");
    assert!(matches.is_empty());
}

#[test]
fn empty_pattern_string_is_skipped() {
    // Given a rule whose patterns include an empty string
    let mixed = patterns(&["", "acme"]);
    let rules = [rule("acme", &mixed, Some("X"))];
    // When processed
    let (text, matches) = process("acme", &rules);
    // Then only the non-empty pattern matches (no zero-length match)
    assert_eq!(text, "X");
    assert_eq!(matches.len(), 1);
}

#[test]
fn empty_text_yields_no_matches() {
    let rules = [rule("acme", &[], Some("X"))];
    let (text, matches) = process("", &rules);
    assert_eq!(text, "");
    assert!(matches.is_empty());
}

#[test]
fn no_match_returns_text_unchanged() {
    // Given rules that appear nowhere in the text
    let rules = [rule("acme", &[], Some("X"))];
    // When processed
    let (text, matches) = process("nothing here", &rules);
    // Then output equals input and no matches are reported
    assert_eq!(text, "nothing here");
    assert!(matches.is_empty());
}
