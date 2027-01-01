//! Word-level diffing between fast live transcripts and accurate re-decodes.

use sap_domain::{CorrectionKind, CorrectionSpan, Transcript, Utterance};
use uuid::Uuid;

#[derive(Debug, Clone)]
struct FastWord {
    utterance_id: Uuid,
    word_index: usize,
    word_id: Option<Uuid>,
    text: String,
    start_ms: u64,
    end_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlignmentOp {
    Match(usize, usize),
    Sub(usize, usize),
    Insert(usize),
    Delete(usize),
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn utterance_words(utterance: &Utterance) -> Vec<(String, Option<Uuid>, u64, u64)> {
    if !utterance.words.is_empty() {
        return utterance
            .words
            .iter()
            .map(|word| {
                (
                    word.text.trim().to_owned(),
                    (!word.id.is_nil()).then_some(word.id),
                    word.start_ms,
                    word.end_ms,
                )
            })
            .filter(|(text, _, _, _)| !text.is_empty())
            .collect();
    }
    let tokens: Vec<&str> = utterance.text.split_whitespace().collect();
    let duration = utterance.end_ms.saturating_sub(utterance.start_ms);
    let step = if tokens.is_empty() {
        0
    } else {
        duration / tokens.len() as u64
    };
    tokens
        .into_iter()
        .enumerate()
        .map(|(index, token)| {
            (
                token.to_owned(),
                None,
                utterance.start_ms + index as u64 * step,
                utterance.start_ms + (index as u64 + 1) * step,
            )
        })
        .collect()
}

fn flatten_fast(transcript: &Transcript) -> Vec<FastWord> {
    let mut words = Vec::new();
    for utterance in &transcript.utterances {
        for (word_index, (text, word_id, start_ms, end_ms)) in
            utterance_words(utterance).into_iter().enumerate()
        {
            words.push(FastWord {
                utterance_id: utterance.id,
                word_index,
                word_id,
                text,
                start_ms,
                end_ms,
            });
        }
    }
    words
}

fn flatten_accurate(transcript: &Transcript) -> Vec<String> {
    let mut words = Vec::new();
    for utterance in &transcript.utterances {
        for (text, _, _, _) in utterance_words(utterance) {
            words.push(text);
        }
    }
    words
}

fn align(fast: &[String], accurate: &[String]) -> Vec<AlignmentOp> {
    let n = fast.len();
    let m = accurate.len();
    let mut dp = vec![vec![0_usize; m + 1]; n + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, value) in dp[0].iter_mut().enumerate() {
        *value = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(fast[i - 1] != accurate[j - 1]);
            dp[i][j] = (dp[i - 1][j - 1] + cost)
                .min(dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1);
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        if i > 0
            && j > 0
            && dp[i][j] == dp[i - 1][j - 1] + usize::from(fast[i - 1] != accurate[j - 1])
        {
            ops.push(if fast[i - 1] == accurate[j - 1] {
                AlignmentOp::Match(i - 1, j - 1)
            } else {
                AlignmentOp::Sub(i - 1, j - 1)
            });
            i -= 1;
            j -= 1;
        } else if i > 0 && dp[i][j] == dp[i - 1][j] + 1 {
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

fn join_words(target: &mut String, word: &str) {
    if word.is_empty() {
        return;
    }
    if !target.is_empty() {
        target.push(' ');
    }
    target.push_str(word);
}

fn push_span(spans: &mut Vec<CorrectionSpan>, span: CorrectionSpan) {
    if let Some(last) = spans.last_mut()
        && last.utterance_id == span.utterance_id
        && last.kind == span.kind
        && last.to_word_index == span.from_word_index
    {
        last.to_word_index = span.to_word_index;
        last.to_word_id = span.to_word_id;
        last.to_ms = span.to_ms;
        match span.kind {
            CorrectionKind::Replace => {
                join_words(&mut last.old_text, &span.old_text);
                join_words(&mut last.text, &span.text);
            }
            CorrectionKind::Insert => join_words(&mut last.text, &span.text),
            CorrectionKind::Delete => join_words(&mut last.old_text, &span.old_text),
        }
        return;
    }
    spans.push(span);
}

/// Diffs a fast live transcript against an accurate re-transcription.
///
/// Returned spans reference stable utterance and word IDs from the fast transcript and
/// cover only the words that changed. Consecutive edits within the same utterance and of
/// the same kind are coalesced.
#[must_use]
pub fn diff_fast_vs_accurate(fast: &Transcript, accurate: &Transcript) -> Vec<CorrectionSpan> {
    let fast_words = flatten_fast(fast);
    if fast_words.is_empty() {
        return Vec::new();
    }
    let accurate_words = flatten_accurate(accurate);
    let fast_normalized: Vec<String> = fast_words
        .iter()
        .map(|word| normalize(&word.text))
        .collect();
    let accurate_normalized: Vec<String> =
        accurate_words.iter().map(|word| normalize(word)).collect();
    let ops = align(&fast_normalized, &accurate_normalized);
    let mut spans = Vec::new();
    let mut last_fast: Option<usize> = None;

    for (position, op) in ops.iter().enumerate() {
        match *op {
            AlignmentOp::Match(fast_index, _) => {
                last_fast = Some(fast_index);
            }
            AlignmentOp::Sub(fast_index, accurate_index) => {
                let word = &fast_words[fast_index];
                spans.push(CorrectionSpan {
                    utterance_id: word.utterance_id,
                    from_word_id: word.word_id,
                    to_word_id: word.word_id,
                    from_word_index: word.word_index,
                    to_word_index: word.word_index + 1,
                    from_ms: word.start_ms,
                    to_ms: word.end_ms,
                    old_text: word.text.clone(),
                    text: accurate_words[accurate_index].clone(),
                    kind: CorrectionKind::Replace,
                });
                last_fast = Some(fast_index);
            }
            AlignmentOp::Delete(fast_index) => {
                let word = &fast_words[fast_index];
                spans.push(CorrectionSpan {
                    utterance_id: word.utterance_id,
                    from_word_id: word.word_id,
                    to_word_id: word.word_id,
                    from_word_index: word.word_index,
                    to_word_index: word.word_index + 1,
                    from_ms: word.start_ms,
                    to_ms: word.end_ms,
                    old_text: word.text.clone(),
                    text: String::new(),
                    kind: CorrectionKind::Delete,
                });
                last_fast = Some(fast_index);
            }
            AlignmentOp::Insert(accurate_index) => {
                let (utterance_id, insert_index, from_ms, to_ms, anchor) =
                    if let Some(index) = last_fast {
                        let word = &fast_words[index];
                        (
                            word.utterance_id,
                            word.word_index + 1,
                            word.start_ms,
                            word.end_ms,
                            Some(word),
                        )
                    } else {
                        let next = ops[position + 1..].iter().find_map(|next| match *next {
                            AlignmentOp::Match(index, _)
                            | AlignmentOp::Sub(index, _)
                            | AlignmentOp::Delete(index) => Some(index),
                            AlignmentOp::Insert(_) => None,
                        });
                        let Some(index) = next else {
                            continue;
                        };
                        let word = &fast_words[index];
                        (
                            word.utterance_id,
                            word.word_index,
                            word.start_ms,
                            word.end_ms,
                            None,
                        )
                    };
                spans.push(CorrectionSpan {
                    utterance_id,
                    from_word_id: None,
                    to_word_id: None,
                    from_word_index: insert_index,
                    to_word_index: insert_index,
                    from_ms: anchor.map_or(from_ms, |word| word.start_ms),
                    to_ms: anchor.map_or(to_ms, |word| word.end_ms),
                    old_text: String::new(),
                    text: accurate_words[accurate_index].clone(),
                    kind: CorrectionKind::Insert,
                });
            }
        }
    }
    let mut coalesced: Vec<CorrectionSpan> = Vec::new();
    for span in spans {
        push_span(&mut coalesced, span);
    }
    coalesced
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_domain::{TranscriptStatus, Word};

    fn transcript(utterances: &[(&str, &[&str])]) -> Transcript {
        Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Provisional,
            language: Some("en".into()),
            utterances: utterances
                .iter()
                .enumerate()
                .map(|(utterance_index, (text, words))| Utterance {
                    id: Uuid::new_v4(),
                    start_ms: utterance_index as u64 * 1000,
                    end_ms: utterance_index as u64 * 1000 + 900,
                    text: (*text).to_owned(),
                    speaker: None,
                    words: words
                        .iter()
                        .enumerate()
                        .map(|(word_index, word)| Word {
                            id: Uuid::new_v4(),
                            start_ms: utterance_index as u64 * 1000 + word_index as u64 * 100,
                            end_ms: utterance_index as u64 * 1000 + word_index as u64 * 100 + 100,
                            text: (*word).to_owned(),
                            confidence: None,
                            estimated: false,
                        })
                        .collect(),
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
                })
                .collect(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        }
    }

    fn accurate(words: &[&str]) -> Transcript {
        let utterance = Utterance {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1000,
            text: words.join(" "),
            speaker: None,
            words: words
                .iter()
                .map(|word| Word {
                    id: Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 100,
                    text: (*word).to_owned(),
                    confidence: None,
                    estimated: false,
                })
                .collect(),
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
        };
        Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![utterance],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        }
    }

    #[test]
    fn identical_transcripts_need_no_corrections() {
        let fast = transcript(&[("hello world", &["hello", "world"])]);
        assert!(diff_fast_vs_accurate(&fast, &accurate(&["hello", "world"])).is_empty());
    }

    #[test]
    fn replace_references_stable_ids_and_indices() {
        let fast = transcript(&[("helo world", &["helo", "world"])]);
        let spans = diff_fast_vs_accurate(&fast, &accurate(&["hello", "world"]));
        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.kind, CorrectionKind::Replace);
        assert_eq!(span.utterance_id, fast.utterances[0].id);
        assert_eq!(span.from_word_id, Some(fast.utterances[0].words[0].id));
        assert_eq!(span.to_word_id, Some(fast.utterances[0].words[0].id));
        assert_eq!(span.from_word_index, 0);
        assert_eq!(span.to_word_index, 1);
        assert_eq!(span.text, "hello");
        assert_eq!(span.old_text, "helo");
    }

    #[test]
    fn insert_and_delete_are_anchored_to_utterance() {
        let fast = transcript(&[("hello big world", &["hello", "big", "world"])]);
        let spans = diff_fast_vs_accurate(&fast, &accurate(&["hello", "beautiful", "world"]));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, CorrectionKind::Replace);
        assert_eq!(spans[0].text, "beautiful");
        // Test pure insertion and deletion separately.
        let spans = diff_fast_vs_accurate(
            &transcript(&[("hello world", &["hello", "world"])]),
            &accurate(&["hello", "big", "world"]),
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, CorrectionKind::Insert);
        assert_eq!(spans[0].from_word_index, 1);
        assert_eq!(spans[0].to_word_index, 1);
        assert_eq!(spans[0].text, "big");

        let spans = diff_fast_vs_accurate(
            &transcript(&[("hello big world", &["hello", "big", "world"])]),
            &accurate(&["hello", "world"]),
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, CorrectionKind::Delete);
        assert_eq!(spans[0].from_word_index, 1);
        assert_eq!(spans[0].to_word_index, 2);
        assert_eq!(spans[0].old_text, "big");
        assert_eq!(spans[0].text, "");
    }

    #[test]
    fn consecutive_replacements_coalesce_within_utterance() {
        let fast = transcript(&[("helo wrld", &["helo", "wrld"])]);
        let spans = diff_fast_vs_accurate(&fast, &accurate(&["hello", "world"]));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].from_word_index, 0);
        assert_eq!(spans[0].to_word_index, 2);
        assert_eq!(spans[0].text, "hello world");
        assert_eq!(spans[0].old_text, "helo wrld");
        assert_eq!(spans[0].from_word_id, Some(fast.utterances[0].words[0].id));
        assert_eq!(spans[0].to_word_id, Some(fast.utterances[0].words[1].id));
    }

    #[test]
    fn spans_do_not_cross_utterance_boundaries() {
        let fast = transcript(&[("helo", &["helo"]), ("world", &["world"])]);
        let spans = diff_fast_vs_accurate(&fast, &accurate(&["hello", "world"]));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].utterance_id, fast.utterances[0].id);
    }

    #[test]
    fn utterances_without_words_use_text_tokens() {
        let fast = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Provisional,
            language: None,
            utterances: vec![Utterance {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 500,
                text: "helo world".into(),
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
        let spans = diff_fast_vs_accurate(&fast, &accurate(&["hello", "world"]));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, CorrectionKind::Replace);
        assert_eq!(spans[0].utterance_id, fast.utterances[0].id);
    }
}
