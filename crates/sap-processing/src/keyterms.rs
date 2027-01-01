//! Keyterm detection, annotation, and model biasing expansion.

use sap_domain::{FindReplaceEntry, KeytermEntry, KeytermMatch, Transcript};
use serde::{Deserialize, Serialize};

use crate::text::{Rule, SpanMatch, fold, process};

/// Maximum vocabulary terms Parakeet applies from one clip.
pub const PARAKEET_MAX_TERMS: usize = 128;
/// Maximum UTF-8 bytes in one Parakeet vocabulary term or sounds-like spelling.
pub const PARAKEET_MAX_TERM_BYTES: usize = 128;
/// Maximum Parakeet sounds-like alternate spellings from one clip.
pub const PARAKEET_MAX_SOUNDS_LIKE: usize = 256;

/// Model-family limits and routing for keyterm biasing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeytermLimits {
    /// Maximum vocabulary terms accepted, when the family has a fixed limit.
    pub max_terms: Option<usize>,
    /// Maximum UTF-8 bytes in one vocabulary term, when limited.
    pub max_term_bytes: Option<usize>,
    /// Maximum sounds-like spellings accepted, when supported.
    pub max_sounds_like: Option<usize>,
    /// Whether the family accepts sounds-like spellings that replace without audio scoring.
    pub sounds_like: bool,
    /// Whether draft hints may be passed as ordinary audio-checked vocabulary.
    pub hints_as_vocabulary: bool,
}

impl Default for KeytermLimits {
    fn default() -> Self {
        Self {
            max_terms: None,
            max_term_bytes: None,
            max_sounds_like: None,
            sounds_like: false,
            hints_as_vocabulary: true,
        }
    }
}

/// Maps a model architecture to its keyterm vocabulary limits.
#[must_use]
pub fn keyterm_limits(architecture: Option<&str>) -> KeytermLimits {
    match architecture
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "parakeet" | "parakeet_tdt" | "parakeet-tdt" | "parakeet_rnnt" | "parakeet-rnnt" => {
            KeytermLimits {
                max_terms: Some(PARAKEET_MAX_TERMS),
                max_term_bytes: Some(PARAKEET_MAX_TERM_BYTES),
                max_sounds_like: Some(PARAKEET_MAX_SOUNDS_LIKE),
                sounds_like: true,
                hints_as_vocabulary: false,
            }
        }
        _ => KeytermLimits::default(),
    }
}

/// One sounds-like alternate spelling mapped to an existing keyterm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeytermSoundsLike {
    /// Vocabulary term whose canonical output replaces the spelling.
    pub term: String,
    /// Alternate spelling from a replace-enabled find/replace rule.
    pub spelling: String,
}

/// Derives sounds-like spellings only from `replace: true` find/replace rules.
///
/// The spelling must map to a term already present in the keyterm vocabulary;
/// `replace: false` (warn/annotation-only) rules and keyterm group alternates
/// stay audio-checked vocabulary instead of unconditional replacements.
#[must_use]
pub fn keyterm_sounds_like(
    keyterms: Option<&[KeytermEntry]>,
    find_replace: Option<&[FindReplaceEntry]>,
) -> Vec<KeytermSoundsLike> {
    let vocabulary = expand_keyterms(keyterms).unwrap_or_default();
    let mut sounds_like: Vec<KeytermSoundsLike> = Vec::new();
    for rule in find_replace.unwrap_or(&[]) {
        if !rule.replace {
            continue;
        }
        let value = rule.value.trim();
        let key = rule.key.trim();
        let Some(target) = vocabulary
            .iter()
            .find(|term| fold(term) == fold(value))
            .or_else(|| vocabulary.iter().find(|term| fold(term) == fold(key)))
        else {
            continue;
        };
        let target_folded = fold(target);
        for variant in rule.variants() {
            let spelling = variant.trim();
            if spelling.is_empty()
                || spelling.chars().count() < 2
                || fold(spelling) == target_folded
            {
                continue;
            }
            let entry = KeytermSoundsLike {
                term: target.clone(),
                spelling: spelling.to_owned(),
            };
            if !sounds_like
                .iter()
                .any(|existing| existing.term == entry.term && existing.spelling == entry.spelling)
            {
                sounds_like.push(entry);
            }
        }
    }
    sounds_like
}

/// Detects annotate-only keyterm matches on one utterance's text.
///
/// Each entry's canonical spelling and every variant become match patterns. A
/// match reports the canonical spelling as both `key` and `value`, confidence
/// `1.0`, `replaced = false`, and character offsets into `text`.
#[must_use]
pub fn detect_keyterm_matches(text: &str, keyterms: Option<&[KeytermEntry]>) -> Vec<KeytermMatch> {
    let Some(keyterms) = keyterms.filter(|list| !list.is_empty()) else {
        return Vec::new();
    };
    let canonicals: Vec<String> = keyterms.iter().map(KeytermEntry::canonical).collect();
    let patterns: Vec<Vec<String>> = keyterms
        .iter()
        .zip(&canonicals)
        .map(|(entry, canonical)| {
            let mut patterns = Vec::new();
            if !canonical.is_empty() {
                patterns.push(canonical.clone());
            }
            for variant in entry.variants() {
                if !variant.is_empty() && !patterns.contains(&variant) {
                    patterns.push(variant);
                }
            }
            patterns
        })
        .collect();
    let rules: Vec<Rule<'_>> = canonicals
        .iter()
        .zip(&patterns)
        .map(|(canonical, patterns)| Rule {
            canonical,
            patterns,
            replacement: None,
            report_value: None,
        })
        .collect();
    let (_, matches) = process(text, &rules);
    matches.into_iter().map(keyterm_from_span).collect()
}

/// Annotates every utterance in `transcript` with keyterm matches.
///
/// Existing matches are replaced, making the pass safe to rerun on a transcript.
pub fn annotate_keyterms(transcript: &mut Transcript, keyterms: Option<&[KeytermEntry]>) {
    for utterance in &mut transcript.utterances {
        utterance.keyterms = detect_keyterm_matches(&utterance.text, keyterms);
    }
}

/// Expands keyterm entries into the flat biasing list sent to the primary model.
///
/// Every spelling biases recognition. Canonical spellings are emitted first,
/// duplicates are dropped while preserving first-seen order, and an empty
/// expansion yields `None`.
#[must_use]
pub fn expand_keyterms(entries: Option<&[KeytermEntry]>) -> Option<Vec<String>> {
    let entries = entries?;
    let mut flat = Vec::new();
    for entry in entries {
        let canonical = entry.canonical();
        if !canonical.is_empty() && !flat.contains(&canonical) {
            flat.push(canonical);
        }
    }
    for entry in entries {
        for variant in entry.variants() {
            if !variant.is_empty() && !flat.contains(&variant) {
                flat.push(variant);
            }
        }
    }
    (!flat.is_empty()).then_some(flat)
}

fn keyterm_from_span(span: SpanMatch) -> KeytermMatch {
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
    use sap_domain::{KeytermEntry, TranscriptStatus, Utterance};

    use super::*;

    #[test]
    fn detects_plain_and_group_variants_with_positions() {
        let keyterms = vec![
            KeytermEntry::Plain("acme".into()),
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "see BT".into()],
            },
        ];
        let matches = detect_keyterm_matches("the acme report uses CBT", Some(&keyterms));
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].key, "acme");
        assert_eq!(matches[0].value, "acme");
        assert_eq!((matches[0].start_index, matches[0].end_index), (4, 8));
        assert_eq!(matches[0].confidence, 1.0);
        assert!(!matches[0].replaced);
        assert_eq!(matches[1].key, "see BT");
        assert_eq!(matches[1].value, "see BT");
        assert_eq!((matches[1].start_index, matches[1].end_index), (21, 24));

        let variant_matches = detect_keyterm_matches("we use see BT", Some(&keyterms));
        assert_eq!(variant_matches.len(), 1);
        assert_eq!(variant_matches[0].key, "see BT");
        assert_eq!(
            (variant_matches[0].start_index, variant_matches[0].end_index),
            (7, 13)
        );
    }

    #[test]
    fn duplicate_and_overlapping_spellings_emit_non_overlapping_matches() {
        let keyterms = vec![
            KeytermEntry::Plain("CBT".into()),
            KeytermEntry::Plain("cbt".into()),
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "CBT therapy".into(), "see BT".into()],
            },
        ];
        let matches = detect_keyterm_matches("CBT therapy and see BT", Some(&keyterms));
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].key, "CBT therapy");
        assert_eq!((matches[0].start_index, matches[0].end_index), (0, 11));
        assert_eq!(matches[1].key, "CBT therapy");
        assert_eq!((matches[1].start_index, matches[1].end_index), (16, 22));
    }

    #[test]
    fn unicode_case_folding_preserves_character_offsets() {
        let keyterms = vec![KeytermEntry::Plain("İstanbul".into())];
        let matches = detect_keyterm_matches("visit İSTANBUL now", Some(&keyterms));
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].key, "İstanbul");
        assert_eq!((matches[0].start_index, matches[0].end_index), (6, 14));
    }

    #[test]
    fn none_or_empty_keyterms_produce_no_matches() {
        assert!(detect_keyterm_matches("acme", None).is_empty());
        assert!(detect_keyterm_matches("acme", Some(&[])).is_empty());
    }

    #[test]
    fn expands_canonical_first_then_variants_without_duplicates() {
        let entries = vec![
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "see BT".into()],
            },
            KeytermEntry::Plain("acme".into()),
        ];
        assert_eq!(
            expand_keyterms(Some(&entries)),
            Some(vec![
                "see BT".to_string(),
                "acme".to_string(),
                "CBT".to_string()
            ])
        );
        assert_eq!(expand_keyterms(None), None);
        assert_eq!(
            expand_keyterms(Some(&[KeytermEntry::Plain(String::new())])),
            None
        );
    }

    #[test]
    fn keyterm_limits_cover_parakeet_and_unrestricted_defaults() {
        let parakeet = keyterm_limits(Some("parakeet"));
        assert_eq!(parakeet.max_terms, Some(PARAKEET_MAX_TERMS));
        assert_eq!(parakeet.max_term_bytes, Some(PARAKEET_MAX_TERM_BYTES));
        assert_eq!(parakeet.max_sounds_like, Some(PARAKEET_MAX_SOUNDS_LIKE));
        assert!(parakeet.sounds_like);
        assert!(!parakeet.hints_as_vocabulary);

        for architecture in [Some("qwen3_asr"), Some("whisper"), None] {
            let limits = keyterm_limits(architecture);
            assert_eq!(limits, KeytermLimits::default());
            assert!(limits.hints_as_vocabulary);
            assert!(!limits.sounds_like);
        }
    }

    #[test]
    fn sounds_like_only_comes_from_replace_true_rules_targeting_keyterms() {
        let keyterms = vec![
            KeytermEntry::Plain("Abattoir".into()),
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "see BT".into()],
            },
        ];
        let rules = vec![
            sap_domain::FindReplaceEntry {
                key: " abattoir ".into(),
                value: " ABATTOIR ".into(),
                replace: true,
                keys: Some(vec![
                    " A Bat War ".into(),
                    "abattoir".into(),
                    "ABATTOIR".into(),
                ]),
            },
            sap_domain::FindReplaceEntry {
                key: "CBT".into(),
                value: "CBT".into(),
                replace: false,
                keys: Some(vec!["see bee tee".into()]),
            },
            sap_domain::FindReplaceEntry {
                key: "unknown".into(),
                value: "not-a-keyterm".into(),
                replace: true,
                keys: Some(vec!["other".into()]),
            },
            sap_domain::FindReplaceEntry {
                key: " cbt ".into(),
                value: " cbt ".into(),
                replace: true,
                keys: Some(vec![" See Bee Tee ".into()]),
            },
        ];
        assert_eq!(
            keyterm_sounds_like(Some(&keyterms), Some(&rules)),
            vec![
                KeytermSoundsLike {
                    term: "Abattoir".into(),
                    spelling: "A Bat War".into(),
                },
                KeytermSoundsLike {
                    term: "CBT".into(),
                    spelling: "See Bee Tee".into(),
                },
            ]
        );
        // Group alternates stay ordinary audio-checked vocabulary, not unconditional swaps.
        assert!(keyterm_sounds_like(Some(&keyterms), None).is_empty());
        assert!(
            !keyterm_sounds_like(Some(&keyterms), Some(&rules))
                .iter()
                .any(|entry| entry.spelling == "see BT")
        );
    }

    #[test]
    fn annotates_transcript_utterances() {
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "use CBT".into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        };
        annotate_keyterms(&mut transcript, Some(&[KeytermEntry::Plain("CBT".into())]));
        assert_eq!(transcript.utterances[0].keyterms.len(), 1);
        assert_eq!(transcript.utterances[0].keyterms[0].start_index, 4);
        assert_eq!(transcript.utterances[0].keyterms[0].end_index, 7);
    }
}
