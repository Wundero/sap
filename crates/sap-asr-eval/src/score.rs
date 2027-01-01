//! Word- or character-error scoring with language attribution.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::manifest::Reference;
use crate::normalize::{normalize, normalize_mixed_for_languages, same_language};

/// Reference-word and error counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Number of normalized reference tokens (words or characters).
    pub ref_words: u64,
    /// Substitutions, deletions, and insertions.
    pub errors: u64,
}

impl Counts {
    /// Adds another count.
    pub fn add(&mut self, other: Self) {
        self.ref_words += other.ref_words;
        self.errors += other.errors;
    }

    /// Error rate over reference tokens, or `None` when there are no reference tokens.
    #[must_use]
    pub fn wer(&self) -> Option<f64> {
        (self.ref_words > 0).then_some(self.errors as f64 / self.ref_words as f64)
    }
}

/// Scores for one item, split by the language of the reference words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemScore {
    /// Counts by language tag.
    pub by_language: BTreeMap<String, Counts>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ScoreError {
    /// No reference token remains after normalization.
    #[error("reference has no scoreable tokens")]
    EmptyReference,
}

#[derive(Debug, Clone)]
struct Token {
    text: String,
    language: String,
}

/// Scores one hypothesis against language-labelled reference turns.
pub fn score_item(reference: &Reference, hypothesis: &str) -> Result<ItemScore, ScoreError> {
    let mut languages: Vec<String> = Vec::new();
    for segment in &reference.segments {
        if !languages
            .iter()
            .any(|language| same_language(language, &segment.language))
        {
            languages.push(segment.language.clone());
        }
    }
    let mixed = languages.len() > 1;
    let mut reference_tokens = Vec::new();
    for segment in &reference.segments {
        let language = languages
            .iter()
            .find(|language| same_language(language, &segment.language))
            .cloned()
            .unwrap_or_else(|| segment.language.clone());
        let tokens = if mixed {
            normalize_mixed_for_languages(&segment.text, &languages)
        } else {
            normalize(&segment.text, &segment.language)
        };
        reference_tokens.extend(tokens.into_iter().map(|text| Token {
            text,
            language: language.clone(),
        }));
    }
    if reference_tokens.is_empty() {
        return Err(ScoreError::EmptyReference);
    }

    if languages.len() == 1 {
        let hypothesis_tokens = normalize(hypothesis, &languages[0]);
        let counts = Counts {
            ref_words: u64::try_from(reference_tokens.len()).unwrap_or(u64::MAX),
            errors: u64::try_from(levenshtein(
                &reference_tokens
                    .iter()
                    .map(|token| &token.text)
                    .collect::<Vec<_>>(),
                &hypothesis_tokens,
            ))
            .unwrap_or(u64::MAX),
        };
        return Ok(ItemScore {
            by_language: BTreeMap::from([(languages[0].clone(), counts)]),
        });
    }

    Ok(ItemScore {
        by_language: mixed_counts(
            &reference_tokens,
            &normalize_mixed_for_languages(hypothesis, &languages),
        ),
    })
}

fn levenshtein(reference: &[&String], hypothesis: &[String]) -> usize {
    let mut previous: Vec<usize> = (0..=hypothesis.len()).collect();
    let mut current = vec![0; hypothesis.len() + 1];
    for (row, reference_word) in reference.iter().enumerate() {
        current[0] = row + 1;
        for (column, hypothesis_word) in hypothesis.iter().enumerate() {
            let substitution =
                previous[column] + usize::from(reference_word.as_str() != hypothesis_word);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[hypothesis.len()]
}

fn mixed_counts(reference: &[Token], hypothesis: &[String]) -> BTreeMap<String, Counts> {
    // shortcut: mixed items use a full edit matrix; keep them short until a linear-space aligner is needed.
    let rows = reference.len() + 1;
    let columns = hypothesis.len() + 1;
    let mut distance = vec![0_u32; rows * columns];
    for (row, cell) in distance.iter_mut().step_by(columns).enumerate() {
        *cell = u32::try_from(row).unwrap_or(u32::MAX);
    }
    for (column, cell) in distance.iter_mut().take(columns).enumerate() {
        *cell = u32::try_from(column).unwrap_or(u32::MAX);
    }
    for row in 1..rows {
        for column in 1..columns {
            let substitution = distance[(row - 1) * columns + column - 1]
                + u32::from(reference[row - 1].text != hypothesis[column - 1]);
            let deletion = distance[(row - 1) * columns + column] + 1;
            let insertion = distance[row * columns + column - 1] + 1;
            distance[row * columns + column] = substitution.min(deletion).min(insertion);
        }
    }

    let mut counts: BTreeMap<String, Counts> = reference
        .iter()
        .map(|token| (token.language.clone(), Counts::default()))
        .collect();
    let mut row = reference.len();
    let mut column = hypothesis.len();
    while row > 0 || column > 0 {
        if row > 0 && column > 0 {
            let cost = u32::from(reference[row - 1].text != hypothesis[column - 1]);
            if distance[row * columns + column] == distance[(row - 1) * columns + column - 1] + cost
            {
                let counts = counts
                    .get_mut(&reference[row - 1].language)
                    .expect("language was collected from the reference");
                counts.ref_words += 1;
                counts.errors += u64::from(cost);
                row -= 1;
                column -= 1;
                continue;
            }
        }
        if row > 0 && distance[row * columns + column] == distance[(row - 1) * columns + column] + 1
        {
            let counts = counts
                .get_mut(&reference[row - 1].language)
                .expect("language was collected from the reference");
            counts.ref_words += 1;
            counts.errors += 1;
            row -= 1;
            continue;
        }
        // An insertion is charged to the next reference language, or the previous one
        // after the final reference word.
        let language_index = if row < reference.len() { row } else { row - 1 };
        counts
            .get_mut(&reference[language_index].language)
            .expect("language was collected from the reference")
            .errors += 1;
        column -= 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ReferenceKind, Segment};

    fn reference(segments: &[(&str, &str)]) -> Reference {
        Reference {
            kind: ReferenceKind::HumanVerified,
            segments: segments
                .iter()
                .map(|(language, text)| Segment {
                    language: (*language).into(),
                    text: (*text).into(),
                    speaker: None,
                    start_ms: None,
                    end_ms: None,
                    words: None,
                })
                .collect(),
            file: None,
        }
    }

    fn score(segments: &[(&str, &str)], hypothesis: &str) -> BTreeMap<String, Counts> {
        score_item(&reference(segments), hypothesis)
            .unwrap()
            .by_language
    }

    #[test]
    fn substitution_and_deletion_have_reference_denominator() {
        assert_eq!(
            score(&[("en", "the quick brown fox")], "the quick fox"),
            BTreeMap::from([(
                "en".into(),
                Counts {
                    ref_words: 4,
                    errors: 1
                }
            )])
        );
    }

    #[test]
    fn insertions_count_as_errors() {
        let counts = score(&[("en", "a b")], "a x y b");
        assert_eq!(
            counts["en"],
            Counts {
                ref_words: 2,
                errors: 2
            }
        );
    }

    #[test]
    fn empty_hypothesis_deletes_every_reference_word() {
        let counts = score(&[("fr", "bonjour le monde")], "");
        assert_eq!(
            counts["fr"],
            Counts {
                ref_words: 3,
                errors: 3
            }
        );
    }

    #[test]
    fn unscoreable_reference_is_rejected() {
        let reference = reference(&[("en", "!!!")]);
        assert_eq!(
            score_item(&reference, "hello"),
            Err(ScoreError::EmptyReference)
        );
    }

    #[test]
    fn mixed_audio_is_scored_by_reference_language() {
        let counts = score(
            &[("en", "good morning"), ("es", "buenos días")],
            "good morning buenos",
        );
        assert_eq!(
            counts["en"],
            Counts {
                ref_words: 2,
                errors: 0
            }
        );
        assert_eq!(
            counts["es"],
            Counts {
                ref_words: 2,
                errors: 1
            }
        );
    }

    #[test]
    fn languages_without_spaces_score_by_character() {
        let counts = score(&[("zh", "你好世界")], "你好");
        assert_eq!(
            counts["zh"],
            Counts {
                ref_words: 4,
                errors: 2
            }
        );
        let spaced = score(&[("zh", "你好，世界！")], "你好 世界");
        assert_eq!(
            spaced["zh"],
            Counts {
                ref_words: 4,
                errors: 0
            }
        );
        let counts = score(&[("th", "สวัสดี")], "สวัสดี");
        assert_eq!(counts["th"].errors, 0);
        assert!(counts["th"].ref_words > 1);
        let counts = score(&[("ja", "こんにちは")], "こんにちわ");
        assert_eq!(counts["ja"].ref_words, 5);
        assert_eq!(counts["ja"].errors, 1);
    }

    #[test]
    fn languages_with_spaces_still_score_by_word() {
        let counts = score(&[("hi", "नमस्ते दुनिया")], "नमस्ते दुनिया");
        assert_eq!(
            counts["hi"],
            Counts {
                ref_words: 2,
                errors: 0
            }
        );
        let counts = score(&[("ko", "안녕하세요 세계")], "안녕하세요");
        assert_eq!(
            counts["ko"],
            Counts {
                ref_words: 2,
                errors: 1
            }
        );
    }

    #[test]
    fn insertion_at_a_boundary_is_charged_to_the_next_language() {
        let counts = score(&[("en", "hello"), ("fr", "bonjour")], "hello extra bonjour");
        assert_eq!(
            counts["en"],
            Counts {
                ref_words: 1,
                errors: 0
            }
        );
        assert_eq!(
            counts["fr"],
            Counts {
                ref_words: 1,
                errors: 1
            }
        );
    }

    #[test]
    fn mixed_items_score_character_languages_consistently() {
        let counts = score(
            &[("en", "good morning"), ("zh", "你好世界")],
            "good morning 你好世界",
        );
        assert_eq!(
            counts["en"],
            Counts {
                ref_words: 2,
                errors: 0
            }
        );
        assert_eq!(
            counts["zh"],
            Counts {
                ref_words: 4,
                errors: 0
            }
        );

        let counts = score(&[("ja", "こんにちは"), ("en", "hello")], "こんにちはhello");
        assert_eq!(
            counts["ja"],
            Counts {
                ref_words: 5,
                errors: 0
            }
        );
        assert_eq!(
            counts["en"],
            Counts {
                ref_words: 1,
                errors: 0
            }
        );

        let counts = score(&[("th", "สวัสดี"), ("en", "hi")], "สวัสดี hi");
        assert_eq!(counts["th"].errors, 0);
        assert_eq!(counts["en"].errors, 0);
        assert!(counts["th"].ref_words > 1);
    }

    #[test]
    fn mixed_items_apply_language_rules_and_dedupe_region_variants() {
        let counts = score(&[("en", "café"), ("fr", "bonjour")], "café bonjour");
        assert_eq!(
            counts["en"],
            Counts {
                ref_words: 1,
                errors: 0
            }
        );
        assert_eq!(
            counts["fr"],
            Counts {
                ref_words: 1,
                errors: 0
            }
        );

        let counts = score(&[("en-US", "café"), ("en-GB", "hello")], "café hello");
        assert_eq!(counts.len(), 1);
        assert_eq!(
            counts["en-US"],
            Counts {
                ref_words: 2,
                errors: 0
            }
        );
    }
}
