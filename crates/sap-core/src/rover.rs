//! ROVER (Recognizer Output Voting Error Reduction) hypothesis combination.
//!
//! Implements the NIST SCTK ROVER algorithm (Fiscus 1997): multiple
//! transcription hypotheses are aligned into a Word Confusion Network, then a
//! confidence-weighted majority vote picks the single best word per column.

use std::collections::HashMap;

/// A single column of a Word Confusion Network.
///
/// Each entry in [`words`](Self::words) and [`confidences`](Self::confidences)
/// corresponds to one hypothesis (row); `None` means that hypothesis
/// contributed no word to this column. Both vectors are always the same
/// length, equal to the number of hypotheses.
///
/// # Examples
///
/// ```
/// use sap_core::rover::AlignedColumn;
///
/// let column = AlignedColumn {
///     words: vec![Some("hello".to_string()), None, Some("hello".to_string())],
///     confidences: vec![Some(0.9), None, Some(0.8)],
/// };
/// assert_eq!(column.real_word_count(), 2);
/// assert!(!column.is_all_null());
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedColumn {
    pub words: Vec<Option<String>>,
    pub confidences: Vec<Option<f64>>,
}

impl AlignedColumn {
    /// Returns the number of hypotheses that contributed a word to this column.
    ///
    /// # Examples
    ///
    /// ```
    /// use sap_core::rover::AlignedColumn;
    ///
    /// let column = AlignedColumn {
    ///     words: vec![Some("a".to_string()), None],
    ///     confidences: vec![Some(0.9), None],
    /// };
    /// assert_eq!(column.real_word_count(), 1);
    /// ```
    #[must_use]
    pub fn real_word_count(&self) -> usize {
        self.words.iter().filter(|w| w.is_some()).count()
    }

    /// Returns `true` when no hypothesis contributed a word to this column.
    ///
    /// # Examples
    ///
    /// ```
    /// use sap_core::rover::AlignedColumn;
    ///
    /// let column = AlignedColumn {
    ///     words: vec![None, None],
    ///     confidences: vec![None, None],
    /// };
    /// assert!(column.is_all_null());
    /// ```
    #[must_use]
    pub fn is_all_null(&self) -> bool {
        self.words.iter().all(Option::is_none)
    }
}

/// One voted word and its vote margin.
///
/// # Examples
///
/// ```
/// use sap_core::rover::RoverWord;
///
/// let word = RoverWord {
///     word: "hello".to_string(),
///     vote_margin: 0.7,
/// };
/// assert_eq!(word.word, "hello");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct RoverWord {
    pub word: String,
    pub vote_margin: f64,
}

/// The output of [`rover_vote`]: the voted transcript text plus per-word details.
///
/// # Examples
///
/// ```
/// use sap_core::rover::RoverResult;
///
/// let result = RoverResult {
///     text: "hello world".to_string(),
///     words: vec![],
/// };
/// assert_eq!(result.text, "hello world");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct RoverResult {
    pub text: String,
    pub words: Vec<RoverWord>,
}

/// A single edit operation mapping a hypothesis onto the reference (primary)
/// hypothesis during Levenshtein alignment.
///
/// Indices are 0-based positions into the reference (first tuple element) and
/// hypothesis (second tuple element) word slices. `Insert`/`Delete` carry a
/// single index because they touch only one sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignmentOp {
    /// The reference and hypothesis words at the two indices match.
    Match(usize, usize),
    /// The reference word at the first index is substituted by the hypothesis
    /// word at the second index.
    Sub(usize, usize),
    /// A hypothesis word at the index is inserted (no reference word).
    Insert(usize),
    /// A reference word at the index is deleted (no hypothesis word).
    Delete(usize),
}

fn normalize_word(word: &str) -> String {
    word.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn confidence_at(confidences: &[&[f64]], row: usize, col: usize) -> Option<f64> {
    confidences.get(row).and_then(|r| r.get(col)).copied()
}

/// Computes a Levenshtein edit-distance alignment between `ref_words` and
/// `hyp_words` (all edit costs `1.0`; match/substitution distinguished by
/// case-insensitive word identity). Returns ops in forward order.
#[must_use]
pub fn levenshtein_align(ref_words: &[String], hyp_words: &[String]) -> Vec<AlignmentOp> {
    let ref_norm: Vec<String> = ref_words.iter().map(|w| normalize_word(w)).collect();
    let hyp_norm: Vec<String> = hyp_words.iter().map(|w| normalize_word(w)).collect();
    let m = ref_words.len();
    let n = hyp_words.len();

    let mut dist = vec![vec![0_usize; n + 1]; m + 1];
    for (i, row) in dist.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in dist[0].iter_mut().enumerate() {
        *cell = j;
    }

    for i in 1..=m {
        for j in 1..=n {
            let substitution_cost = usize::from(ref_norm[i - 1] != hyp_norm[j - 1]);
            dist[i][j] = (dist[i - 1][j] + 1)
                .min(dist[i][j - 1] + 1)
                .min(dist[i - 1][j - 1] + substitution_cost);
        }
    }

    let mut ops = Vec::new();
    let (mut i, mut j) = (m, n);
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && ref_norm[i - 1] == hyp_norm[j - 1] {
            ops.push(AlignmentOp::Match(i - 1, j - 1));
            i -= 1;
            j -= 1;
        } else if i > 0 && j > 0 && dist[i][j] == dist[i - 1][j - 1] + 1 {
            ops.push(AlignmentOp::Sub(i - 1, j - 1));
            i -= 1;
            j -= 1;
        } else if i > 0 && dist[i][j] == dist[i - 1][j] + 1 {
            ops.push(AlignmentOp::Delete(i - 1));
            i -= 1;
        } else {
            ops.push(AlignmentOp::Insert(j - 1));
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

struct VoteAccumulator {
    total: f64,
    min_row: usize,
    word: String,
}

/// Aligns multiple hypotheses into a Word Confusion Network.
///
/// # Examples
///
/// ```
/// use sap_core::rover::rover_align;
///
/// let hyps: [&[String]; 1] = [&["hello".to_string(), "world".to_string()]];
/// let confs: [&[f64]; 1] = [&[0.9, 0.8]];
/// let columns = rover_align(&hyps, &confs);
/// assert_eq!(columns.len(), 2);
/// ```
#[must_use]
pub fn rover_align(hypotheses: &[&[String]], confidences: &[&[f64]]) -> Vec<AlignedColumn> {
    let Some(primary) = hypotheses.first() else {
        return Vec::new();
    };
    let m = primary.len();

    let mut columns: Vec<AlignedColumn> = primary
        .iter()
        .enumerate()
        .map(|(k, token)| AlignedColumn {
            words: vec![Some(token.clone())],
            confidences: vec![confidence_at(confidences, 0, k)],
        })
        .collect();
    // Maps each primary word index to its current column index. Inserted columns
    // shift primary columns right, so this is updated as insertions occur.
    let mut primary_pos: Vec<usize> = (0..m).collect();

    for (i, hyp) in hypotheses.iter().enumerate().skip(1) {
        // Every column gains one row for this hypothesis, defaulting to None.
        // Match/Sub overwrite their placeholder below; Delete leaves the None.
        for slot in &mut columns {
            slot.words.push(None);
            slot.confidences.push(None);
        }

        let mut next_j = 0_usize;
        for op in levenshtein_align(primary, hyp) {
            match op {
                AlignmentOp::Match(j, k) | AlignmentOp::Sub(j, k) => {
                    let col = primary_pos[j];
                    if let Some(slot) = columns.get_mut(col) {
                        if let Some(word_cell) = slot.words.last_mut() {
                            *word_cell = hyp.get(k).cloned();
                        }
                        if let Some(conf_cell) = slot.confidences.last_mut() {
                            *conf_cell = confidence_at(confidences, i, k);
                        }
                    }
                    next_j = j + 1;
                }
                AlignmentOp::Delete(j) => {
                    next_j = j + 1;
                }
                AlignmentOp::Insert(k) => {
                    let mut words = vec![None; i];
                    words.push(hyp.get(k).cloned());
                    let mut confs = vec![None; i];
                    confs.push(confidence_at(confidences, i, k));
                    let pos = if next_j < m {
                        primary_pos[next_j]
                    } else {
                        columns.len()
                    };
                    columns.insert(
                        pos,
                        AlignedColumn {
                            words,
                            confidences: confs,
                        },
                    );
                    for p in primary_pos.iter_mut().skip(next_j) {
                        *p += 1;
                    }
                }
            }
        }
    }

    columns
}

/// Confidence-weighted majority vote over a Word Confusion Network.
///
/// # Examples
///
/// ```
/// use sap_core::rover::rover_vote;
///
/// let result = rover_vote(&[]);
/// assert_eq!(result.text, "");
/// ```
#[must_use]
pub fn rover_vote(columns: &[AlignedColumn]) -> RoverResult {
    let mut words = Vec::new();

    for slot in columns {
        let mut groups: HashMap<String, VoteAccumulator> = HashMap::new();
        let mut total_weight = 0.0_f64;

        for (row, (token_opt, confidence_opt)) in
            slot.words.iter().zip(&slot.confidences).enumerate()
        {
            if let (Some(token), Some(confidence)) = (token_opt, confidence_opt) {
                total_weight += confidence;
                let key = normalize_word(token);
                let entry = groups.entry(key).or_insert_with(|| VoteAccumulator {
                    total: 0.0,
                    min_row: row,
                    word: token.clone(),
                });
                entry.total += confidence;
                if row < entry.min_row {
                    entry.min_row = row;
                    entry.word.clone_from(token);
                }
            }
        }

        if let Some(winner) = groups.into_values().max_by(|a, b| {
            a.total
                .total_cmp(&b.total)
                .then_with(|| b.min_row.cmp(&a.min_row))
        }) {
            let vote_margin = winner.total / total_weight;
            words.push(RoverWord {
                word: winner.word,
                vote_margin,
            });
        }
    }

    let text = words
        .iter()
        .map(|voted| voted.word.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    RoverResult { text, words }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shorthand for building `Some(String)`.
    fn some(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    /// Approximate float equality for vote-margin assertions.
    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    // ---- ALIGN TESTS ----

    #[test]
    fn align_identical_three_way() {
        let hyps: [&[String]; 3] = [
            &["hello".to_string(), "world".to_string()],
            &["hello".to_string(), "world".to_string()],
            &["hello".to_string(), "world".to_string()],
        ];
        let confs: [&[f64]; 3] = [&[0.9, 0.8], &[0.9, 0.8], &[0.9, 0.8]];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns.len(), 2);
        assert_eq!(
            columns[0].words,
            vec![some("hello"), some("hello"), some("hello")]
        );
        assert_eq!(
            columns[1].words,
            vec![some("world"), some("world"), some("world")]
        );
    }

    #[test]
    fn align_substitution() {
        let hyps: [&[String]; 3] = [
            &["hello".to_string(), "world".to_string()],
            &["helo".to_string(), "world".to_string()],
            &["hello".to_string(), "world".to_string()],
        ];
        let confs: [&[f64]; 3] = [&[0.9, 0.8], &[0.7, 0.6], &[0.8, 0.7]];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(
            columns[0].words,
            vec![some("hello"), some("helo"), some("hello")]
        );
    }

    #[test]
    fn align_deletion() {
        let hyps: [&[String]; 3] = [
            &["the".to_string(), "cat".to_string(), "sat".to_string()],
            &["cat".to_string(), "sat".to_string()],
            &["the".to_string(), "cat".to_string(), "sat".to_string()],
        ];
        let confs: [&[f64]; 3] = [&[0.9, 0.9, 0.9], &[0.8, 0.8], &[0.9, 0.9, 0.9]];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns[0].words, vec![some("the"), None, some("the")]);
    }

    #[test]
    fn align_insertion() {
        let hyps: [&[String]; 3] = [
            &["cat".to_string(), "sat".to_string()],
            &["the".to_string(), "cat".to_string(), "sat".to_string()],
            &["cat".to_string(), "sat".to_string()],
        ];
        let confs: [&[f64]; 3] = [&[0.9, 0.9], &[0.8, 0.8, 0.8], &[0.9, 0.9]];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns[0].words, vec![None, some("the"), None]);
    }

    #[test]
    fn align_mixed_three_way() {
        let hyps: [&[String]; 3] = [
            &[
                "the".to_string(),
                "quick".to_string(),
                "brown".to_string(),
                "fox".to_string(),
            ],
            &["quick".to_string(), "brown".to_string(), "fox".to_string()],
            &[
                "the".to_string(),
                "quick".to_string(),
                "red".to_string(),
                "fox".to_string(),
            ],
        ];
        let confs: [&[f64]; 3] = [
            &[0.9, 0.9, 0.9, 0.9],
            &[0.8, 0.8, 0.8],
            &[0.7, 0.7, 0.7, 0.7],
        ];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns[0].words, vec![some("the"), None, some("the")]);
        assert_eq!(
            columns[2].words,
            vec![some("brown"), some("brown"), some("red")]
        );
    }

    #[test]
    fn align_empty_input() {
        let hyps: &[&[String]] = &[];
        let confs: &[&[f64]] = &[];
        let columns = rover_align(hyps, confs);
        assert!(columns.is_empty());
    }

    #[test]
    fn align_single_hypothesis() {
        let hyps: [&[String]; 1] = [&["hello".to_string()]];
        let confs: [&[f64]; 1] = [&[0.9]];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].words, vec![some("hello")]);
    }

    #[test]
    fn align_case_insensitive() {
        let hyps: [&[String]; 3] = [
            &["Hello".to_string()],
            &["hello".to_string()],
            &["HELLO".to_string()],
        ];
        let confs: [&[f64]; 3] = [&[0.9], &[0.8], &[0.7]];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns.len(), 1);
        assert_eq!(
            columns[0].words,
            vec![some("Hello"), some("hello"), some("HELLO")]
        );
    }

    #[test]
    fn align_different_lengths() {
        let hyps: [&[String]; 3] = [
            &[
                "a".to_string(),
                "b".to_string(),
                "c".to_string(),
                "d".to_string(),
            ],
            &["a".to_string(), "c".to_string(), "d".to_string()],
            &[
                "a".to_string(),
                "b".to_string(),
                "x".to_string(),
                "d".to_string(),
            ],
        ];
        let confs: [&[f64]; 3] = [
            &[0.9, 0.9, 0.9, 0.9],
            &[0.8, 0.8, 0.8],
            &[0.7, 0.7, 0.7, 0.7],
        ];
        let columns = rover_align(&hyps, &confs);
        assert_eq!(columns[1].words, vec![some("b"), None, some("b")]);
        assert_eq!(columns[2].words, vec![some("c"), some("c"), some("x")]);
        assert_eq!(columns[3].words, vec![some("d"), some("d"), some("d")]);
    }

    // ---- VOTE TESTS ----

    #[test]
    fn vote_unanimous() {
        let column = AlignedColumn {
            words: vec![some("hello"), some("hello"), some("hello")],
            confidences: vec![Some(0.9), Some(0.8), Some(0.7)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words.len(), 1);
        assert_eq!(result.words[0].word, "hello");
        assert!(approx(result.words[0].vote_margin, 1.0));
        assert_eq!(result.text, "hello");
    }

    #[test]
    fn vote_simple_tie() {
        let column = AlignedColumn {
            words: vec![some("hello"), some("hello"), some("helo")],
            confidences: vec![Some(0.5), Some(0.5), Some(0.5)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words[0].word, "hello");
        assert!(approx(result.words[0].vote_margin, 1.0 / 1.5));
    }

    #[test]
    fn vote_weighted_minority_win() {
        let column = AlignedColumn {
            words: vec![some("hello"), some("helo"), some("helo")],
            confidences: vec![Some(0.95), Some(0.3), Some(0.3)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words[0].word, "hello");
        assert!(approx(result.words[0].vote_margin, 0.95 / 1.55));
    }

    #[test]
    fn vote_all_null_column_skipped() {
        let column = AlignedColumn {
            words: vec![None, None, None],
            confidences: vec![None, None, None],
        };
        let result = rover_vote(&[column]);
        assert!(result.words.is_empty());
        assert_eq!(result.text, "");
    }

    #[test]
    fn vote_mixed_null_real() {
        let column = AlignedColumn {
            words: vec![some("the"), None, some("the")],
            confidences: vec![Some(0.9), None, Some(0.8)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words.len(), 1);
        assert_eq!(result.words[0].word, "the");
        assert!(approx(result.words[0].vote_margin, 1.0));
    }

    #[test]
    fn vote_primary_tiebreaker() {
        let column = AlignedColumn {
            words: vec![some("hello"), some("helo")],
            confidences: vec![Some(0.5), Some(0.5)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words[0].word, "hello");
        assert!(approx(result.words[0].vote_margin, 0.5));
    }

    #[test]
    fn vote_multi_column() {
        let col_the = AlignedColumn {
            words: vec![some("the"), some("the"), some("the")],
            confidences: vec![Some(0.9), Some(0.8), Some(0.7)],
        };
        let col_cat = AlignedColumn {
            words: vec![some("cat"), some("kat"), some("cat")],
            confidences: vec![Some(0.5), Some(0.4), Some(0.5)],
        };
        let col_sat = AlignedColumn {
            words: vec![some("sat"), some("sat"), some("sat")],
            confidences: vec![Some(0.9), Some(0.9), Some(0.9)],
        };
        let result = rover_vote(&[col_the, col_cat, col_sat]);
        assert_eq!(result.words.len(), 3);
        assert_eq!(result.words[0].word, "the");
        assert!(approx(result.words[0].vote_margin, 1.0));
        assert_eq!(result.words[1].word, "cat");
        assert!(approx(result.words[1].vote_margin, 1.0 / 1.4));
        assert_eq!(result.words[2].word, "sat");
        assert!(approx(result.words[2].vote_margin, 1.0));
        assert_eq!(result.text, "the cat sat");
    }

    #[test]
    fn vote_empty_columns() {
        let result = rover_vote(&[]);
        assert_eq!(result.text, "");
        assert!(result.words.is_empty());
    }

    #[test]
    fn vote_single_word_column() {
        let column = AlignedColumn {
            words: vec![some("hello")],
            confidences: vec![Some(0.8)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words.len(), 1);
        assert_eq!(result.words[0].word, "hello");
        assert!(approx(result.words[0].vote_margin, 1.0));
    }

    #[test]
    fn vote_confidence_range() {
        let col_a = AlignedColumn {
            words: vec![some("a"), some("b"), some("c")],
            confidences: vec![Some(0.4), Some(0.35), Some(0.25)],
        };
        let col_b = AlignedColumn {
            words: vec![some("x"), some("x")],
            confidences: vec![Some(0.9), Some(0.9)],
        };
        let col_c = AlignedColumn {
            words: vec![some("y"), some("z")],
            confidences: vec![Some(0.6), Some(0.4)],
        };
        let result = rover_vote(&[col_a, col_b, col_c]);
        assert_eq!(result.words.len(), 3);
        for voted in &result.words {
            assert!(voted.vote_margin > 0.0 && voted.vote_margin <= 1.0);
        }
    }

    #[test]
    fn vote_three_way_close() {
        let column = AlignedColumn {
            words: vec![some("a"), some("b"), some("c")],
            confidences: vec![Some(0.4), Some(0.35), Some(0.25)],
        };
        let result = rover_vote(&[column]);
        assert_eq!(result.words[0].word, "a");
        assert!(approx(result.words[0].vote_margin, 0.4));
    }
}
