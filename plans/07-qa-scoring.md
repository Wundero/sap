# Phase 07: QA Agreement Scoring / Flagging

**Goal**: Every escalated segment gets an agreement score. Contested spans (low-margin words in 3-way ROVER) surfaced. Segments below `qa_flag_threshold` get `flagged_for_review: true` with all hypotheses retained. Non-escalated segments are never scored or flagged.

**Dependencies**: Phase 05 (escalation gate + width=1 reconcile). Phase 06 (width=2 ROVER) preferred but not strictly required — QA scoring works with width=1 too.

**Estimated time**: 3-4 hours

## Architecture Flow (this phase extends escalate-reconcile-worker)

```
escalate-reconcile-worker (Phase 05-06):
    → consume q:escalate-reconcile
    → per segment: check escalation gate (Phase 05)
        ├── NOT escalated → passthrough (qa_score=null, flagged=false, hypotheses=null)
        └── ESCALATED →
            ├── width=1 → primary-secondary WER reconcile (Phase 05)
            └── width=2 → 3-way ROVER reconcile (Phase 06)
            ↓
    → [NEW Phase 07] compute_agreement_score()
        ├── 2-way → WER between primary and secondary
        └── 3-way → mean vote margin from ROVER + contested spans
            ↓
    → should_flag(score, qa_flag_threshold)
        ├── NOT flagged → flagged_for_review=false, keep hypotheses
        └── FLAGGED → flagged_for_review=true, retain ALL hypotheses
            ↓
    → store qa_results in job hash
    → enqueue q:speaker-label

finalize-worker (Phase 07 extension):
    → read qa_results from job hash
    → include agreement_score, flagged_for_review, contested_spans in final TranscriptResult.segments[]
    → [INVARIANT] non-escalated segments: all qa fields null/false
```

## Task Dependency Graph

```
T1 (qa.rs agreement score) ──> T2 (flagging logic)
                                    │
T3 (contested_spans in Segment) ────┤
                                    │
                                    ├──> T4 (store QA in job hash + finalize)
                                    │
                                    └──> T5 (E2E qa_scoring test)

T1 and T3 are parallelizable.
T2 depends on T1 (needs QaScore type).
T4 depends on T2 (needs flagging output) and T3 (needs contested_spans on Segment).
T5 depends on T1-T4 all working end-to-end.
```

---

## Detailed Tasks

### Task 1: Agreement score computation — 2-way and 3-way

- **WHERE**: `crates/sap-core/src/qa.rs` (NEW module)
- **HOW** (TDD — write tests first):
  1. Define score types:

```rust
/// Agreement score for an escalated segment. Variant depends on reconciliation width.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum QaScore {
    /// 2-way (width=1): WER between primary and secondary transcripts.
    /// Lower WER = more agreement. Range [0.0, 1.0+].
    TwoWay {
        /// Word Error Rate = (S + D + I) / N
        wer: f64,
    },
    /// 3-way (width=2): mean vote margin from ROVER alignment.
    /// Higher margin = more agreement. Range [0.0, 1.0].
    ThreeWay {
        /// Mean per-word vote margin across the segment
        mean_vote_margin: f64,
        /// Contiguous spans where per-word vote margin fell below internal threshold (< 0.6)
        contested_spans: Vec<ContestedSpan>,
    },
}

/// Span of words with low inter-model agreement in a 3-way ROVER segment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContestedSpan {
    /// Index of the first word in this contested span (relative to segment word list)
    pub start_word_idx: usize,
    /// Index of the last word in this contested span (inclusive)
    pub end_word_idx: usize,
    /// Mean vote margin across this span (always < 0.6)
    pub margin: f64,
}
```

  2. Define input types:

```rust
/// A single model's transcript for a segment — used as input to agreement scoring.
#[derive(Debug, Clone)]
pub struct TranscriptHypothesis {
    /// Model name (e.g., "whisper-large-v3", "canary-1b")
    pub model: String,
    /// Tokenized words as a Vec of word strings
    pub text: Vec<String>,
    /// Mean confidence score from the model (used for escalation gate, not QA)
    pub confidence: f64,
}

impl TranscriptHypothesis {
    /// Convenience constructor from string. Splits on whitespace.
    pub fn new(model: impl Into<String>, text: impl Into<String>, confidence: f64) -> Self {
        Self {
            model: model.into(),
            text: text.into().split_whitespace().map(String::from).collect(),
            confidence,
        }
    }
}

/// Which reconciliation path produced these hypotheses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconciliationType {
    /// Width=1: primary + secondary compared via WER
    TwoWay,
    /// Width=2: primary + secondary + tertiary aligned via ROVER
    ThreeWay,
}
```

  3. Implement `compute_agreement_score`:

```rust
/// Compute agreement score for an escalated segment.
///
/// # Arguments
/// * `hypotheses` — 2 hypotheses for TwoWay, 3 for ThreeWay. Enforced by type + debug_assert.
/// * `reconciliation_type` — which reconciliation path ran.
///
/// # Panics
/// Debug mode: panics if hypothesis count doesn't match reconciliation type.
/// Never called for non-escalated segments — enforced by call site, not here.
pub fn compute_agreement_score(
    hypotheses: &[TranscriptHypothesis],
    reconciliation_type: ReconciliationType,
) -> QaScore
```

  4. WER computation (2-way):
     - Align word sequences with standard Levenshtein distance at word level.
     - `WER = (substitutions + deletions + insertions) / reference_length` where reference_length = primary hypothesis word count.
     - When primary is empty: WER = 1.0 (treat as all deletions/insertions relative to other).
     - When both empty: WER = 0.0 (trivially agree).

  5. Vote margin computation (3-way):
     - Reuses per-word vote margins already computed by ROVER in Phase 06.
     - `mean_vote_margin = sum(margins) / count(margins)` across all words in segment.
     - Contested span detection: scan word-level margins. When margin < 0.6, begin a span. When margin >= 0.6, end it. Merge adjacent spans closer than 2 words apart. Spans of length < 2 words are discarded (noise).
     - Output: `Vec<ContestedSpan>` with start/end indices and mean margin per span.

  6. Module declaration: add `pub mod qa;` to `crates/sap-core/src/lib.rs`.

  7. Dependencies needed in `Cargo.toml`: none beyond std — WER/Levenshtein is ~20 lines of straightforward Rust.

  8. Tests (write FIRST):

```
#[cfg(test)]
mod tests {
    use super::*;

    // ─── 2-way WER tests ───

    #[test]
    fn two_way_identical_texts_wer_zero() {
        let h1 = TranscriptHypothesis::new("primary", "the cat sat", 0.9);
        let h2 = TranscriptHypothesis::new("secondary", "the cat sat", 0.85);
        let score = compute_agreement_score(&[h1, h2], ReconciliationType::TwoWay);
        match score {
            QaScore::TwoWay { wer } => assert!((wer - 0.0).abs() < 0.001),
            _ => panic!("expected TwoWay"),
        }
    }

    #[test]
    fn two_way_one_substitution_wer_point_five() {
        // "the cat" vs "a cat" — 1 substitution in 2 words → WER = 0.5
        let h1 = TranscriptHypothesis::new("primary", "the cat", 0.9);
        let h2 = TranscriptHypothesis::new("secondary", "a cat", 0.8);
        let score = compute_agreement_score(&[h1, h2], ReconciliationType::TwoWay);
        match score {
            QaScore::TwoWay { wer } => assert!((wer - 0.5).abs() < 0.001),
            _ => panic!("expected TwoWay"),
        }
    }

    #[test]
    fn two_way_empty_primary_wer_one() {
        let h1 = TranscriptHypothesis::new("primary", "", 0.0);
        let h2 = TranscriptHypothesis::new("secondary", "hello world", 0.9);
        let score = compute_agreement_score(&[h1, h2], ReconciliationType::TwoWay);
        match score {
            QaScore::TwoWay { wer } => assert!((wer - 1.0).abs() < 0.001),
            _ => panic!("expected TwoWay"),
        }
    }

    #[test]
    fn two_way_both_empty_wer_zero() {
        let h1 = TranscriptHypothesis::new("primary", "", 0.0);
        let h2 = TranscriptHypothesis::new("secondary", "", 0.0);
        let score = compute_agreement_score(&[h1, h2], ReconciliationType::TwoWay);
        match score {
            QaScore::TwoWay { wer } => assert!((wer - 0.0).abs() < 0.001),
            _ => panic!("expected TwoWay"),
        }
    }

    #[test]
    fn two_way_completely_different_wer_high() {
        // 3 word primary, 3 word secondary, all different → WER = 3/3 = 1.0
        let h1 = TranscriptHypothesis::new("primary", "the cat sat", 0.9);
        let h2 = TranscriptHypothesis::new("secondary", "a dog ran", 0.8);
        let score = compute_agreement_score(&[h1, h2], ReconciliationType::TwoWay);
        match score {
            QaScore::TwoWay { wer } => {
                // Levenshtein: 3 substitutions → 3/3 = 1.0
                assert!((wer - 1.0).abs() < 0.001);
            }
            _ => panic!("expected TwoWay"),
        }
    }

    // ─── 3-way margin tests ───

    /// Helper: creates 3 hypotheses with given word-level vote margins.
    /// In ROVER, each aligned word position gets a vote margin from the word alignment.
    /// For QA scoring, we receive the per-word margins and aggregate them.
    fn three_way_from_margins(margins: Vec<f64>) -> QaScore {
        // Hypotheses are placeholders — the margins come from ROVER alignment metadata.
        // In practice, compute_agreement_score for ThreeWay reads margins
        // from the alignment result, not from raw hypothesis text.
        // Test uses a helper internal fn exposed for testing.
        crate::qa::compute_three_way_from_margins(&margins)
    }

    #[test]
    fn three_way_unanimous_mean_one() {
        let score = three_way_from_margins(vec![1.0, 1.0, 1.0, 1.0]);
        match score {
            QaScore::ThreeWay { mean_vote_margin, contested_spans } => {
                assert!((mean_vote_margin - 1.0).abs() < 0.001);
                assert!(contested_spans.is_empty());
            }
            _ => panic!("expected ThreeWay"),
        }
    }

    #[test]
    fn three_way_split_detects_contested() {
        // Margins: [0.5, 0.5, 0.9, 0.9, 0.4, 0.3]
        // Mean = (0.5+0.5+0.9+0.9+0.4+0.3) / 6 = 3.5/6 ≈ 0.583
        // Contested: words 0-1 (margin 0.5 each), words 4-5 (margin 0.4, 0.3)
        let score = three_way_from_margins(vec![0.5, 0.5, 0.9, 0.9, 0.4, 0.3]);
        match score {
            QaScore::ThreeWay { mean_vote_margin, contested_spans } => {
                assert!((mean_vote_margin - 0.583).abs() < 0.01);
                assert_eq!(contested_spans.len(), 2);
                // Span 1: words 0-1
                assert_eq!(contested_spans[0].start_word_idx, 0);
                assert_eq!(contested_spans[0].end_word_idx, 1);
                assert!((contested_spans[0].margin - 0.5).abs() < 0.01);
                // Span 2: words 4-5
                assert_eq!(contested_spans[1].start_word_idx, 4);
                assert_eq!(contested_spans[1].end_word_idx, 5);
                assert!((contested_spans[1].margin - 0.35).abs() < 0.01);
            }
            _ => panic!("expected ThreeWay"),
        }
    }

    #[test]
    fn three_way_single_low_margin_discarded() {
        // Single word with margin 0.4 — too short, discarded
        let score = three_way_from_margins(vec![0.9, 0.4, 0.9]);
        match score {
            QaScore::ThreeWay { contested_spans, .. } => {
                assert!(contested_spans.is_empty());
            }
            _ => panic!("expected ThreeWay"),
        }
    }

    #[test]
    fn three_way_all_low() {
        let score = three_way_from_margins(vec![0.3, 0.3, 0.3, 0.3]);
        match score {
            QaScore::ThreeWay { mean_vote_margin, contested_spans } => {
                assert!((mean_vote_margin - 0.3).abs() < 0.001);
                assert_eq!(contested_spans.len(), 1);
                assert_eq!(contested_spans[0].start_word_idx, 0);
                assert_eq!(contested_spans[0].end_word_idx, 3);
            }
            _ => panic!("expected ThreeWay"),
        }
    }
}
```

- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core --lib qa` — all WER edge cases correct; margin aggregation correct; contested span detection handles single-word and adjacent-span cases

---

### Task 2: Flagging logic — qa_flag_threshold enforcement

- **WHERE**: `services/escalate-reconcile-worker/src/qa.rs` (NEW file), extend `services/escalate-reconcile-worker/src/handler.rs`
- **HOW** (TDD):

  1. `qa.rs` — flagging decision function:

```rust
use sap_core::qa::{QaScore, ContestedSpan};

/// Default QA flag threshold. Segments scoring below this are flagged for human review.
pub const DEFAULT_QA_FLAG_THRESHOLD: f64 = 0.7;

/// Decision: should this segment be flagged for human review?
///
/// # Threshold semantics
///
/// | Score type | Threshold meaning | Flag condition |
/// |---|---|---|
/// | TwoWay (WER) | Quality = 1.0 - WER | WER > (1.0 - threshold) |
/// | ThreeWay (margin) | Quality = mean_vote_margin | margin < threshold |
///
/// # Defaults
/// `qa_flag_threshold = 0.7`:
///   - 2-way: flag if WER > 0.3 (30%+ word disagreement)
///   - 3-way: flag if mean margin < 0.7 (less than 70% model agreement)
///
/// Conservative bias: default thresholds err toward flagging rather than hiding issues.
pub fn should_flag(score: &QaScore, threshold: f64) -> bool {
    match score {
        QaScore::TwoWay { wer } => {
            // Lower WER = better. Flag when quality (1-WER) drops below threshold.
            let quality = 1.0 - wer;
            quality < threshold
        }
        QaScore::ThreeWay { mean_vote_margin, .. } => {
            // Higher margin = better. Flag when margin drops below threshold.
            *mean_vote_margin < threshold
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_core::qa::{QaScore, ContestedSpan};

    // ─── 2-way flagging ───

    #[test]
    fn two_way_wer_above_threshold_flagged() {
        // WER = 0.4 → quality = 0.6 < 0.7 → flagged
        let score = QaScore::TwoWay { wer: 0.4 };
        assert!(should_flag(&score, 0.7));
    }

    #[test]
    fn two_way_wer_below_threshold_not_flagged() {
        // WER = 0.1 → quality = 0.9 >= 0.7 → not flagged
        let score = QaScore::TwoWay { wer: 0.1 };
        assert!(!should_flag(&score, 0.7));
    }

    #[test]
    fn two_way_wer_at_threshold_boundary_not_flagged() {
        // WER = 0.3 → quality = 0.7 → exactly at threshold → NOT flagged (>= not <)
        let score = QaScore::TwoWay { wer: 0.3 };
        assert!(!should_flag(&score, 0.7));
    }

    #[test]
    fn two_way_perfect_agreement_not_flagged() {
        let score = QaScore::TwoWay { wer: 0.0 };
        assert!(!should_flag(&score, 0.7));
        assert!(!should_flag(&score, 0.99));
    }

    // ─── 3-way flagging ───

    #[test]
    fn three_way_margin_below_threshold_flagged() {
        let score = QaScore::ThreeWay { mean_vote_margin: 0.5, contested_spans: vec![] };
        assert!(should_flag(&score, 0.7));
    }

    #[test]
    fn three_way_margin_above_threshold_not_flagged() {
        let score = QaScore::ThreeWay { mean_vote_margin: 0.85, contested_spans: vec![] };
        assert!(!should_flag(&score, 0.7));
    }

    #[test]
    fn three_way_margin_at_threshold_not_flagged() {
        let score = QaScore::ThreeWay { mean_vote_margin: 0.7, contested_spans: vec![] };
        assert!(!should_flag(&score, 0.7));
    }

    // ─── custom thresholds ───

    #[test]
    fn custom_threshold_less_aggressive() {
        // Low threshold (0.5) = less aggressive = harder to flag
        let score = QaScore::ThreeWay { mean_vote_margin: 0.6, contested_spans: vec![] };
        assert!(!should_flag(&score, 0.5)); // 0.6 >= 0.5 → not flagged
    }

    #[test]
    fn custom_threshold_more_aggressive() {
        // High threshold (0.9) = more aggressive = easier to flag
        let score = QaScore::ThreeWay { mean_vote_margin: 0.8, contested_spans: vec![] };
        assert!(should_flag(&score, 0.9)); // 0.8 < 0.9 → flagged
    }

    #[test]
    fn two_way_custom_threshold_permissive() {
        // qa_flag_threshold = 0.3 → flag if WER > 0.7. WER = 0.5 → quality 0.5 >= 0.3 → OK
        let score = QaScore::TwoWay { wer: 0.5 };
        assert!(!should_flag(&score, 0.3));
    }

    #[test]
    fn two_way_custom_threshold_strict() {
        // qa_flag_threshold = 0.95 → flag if WER > 0.05. WER = 0.1 → quality 0.9 < 0.95 → flagged
        let score = QaScore::TwoWay { wer: 0.1 };
        assert!(should_flag(&score, 0.95));
    }
}
```

  2. `handler.rs` modification — integrate QA scoring into escalate-reconcile pipeline:

```rust
// Inside the per-segment processing loop in escalate-reconcile-worker handler:

use sap_core::qa::{compute_agreement_score, QaScore, ReconciliationType};
use crate::qa::{should_flag, DEFAULT_QA_FLAG_THRESHOLD};

// After reconciliation is complete for this segment:
if segment.escalated {
    // Determine reconciliation type from job config width
    let rec_type = match job_config.escalation_width {
        1 => ReconciliationType::TwoWay,
        2 => ReconciliationType::ThreeWay,
        _ => unreachable!("invalid escalation width"),
    };

    // Build hypothesis list from primary (+ secondary/tertiary) results
    let hypotheses = build_hypotheses_for_segment(&segment, rec_type);

    // Compute agreement score
    let agreement_score = compute_agreement_score(&hypotheses, rec_type);

    // Determine flagging
    let threshold = job_config.qa_flag_threshold
        .unwrap_or(DEFAULT_QA_FLAG_THRESHOLD);
    let flagged = should_flag(&agreement_score, threshold);

    // Populate segment QA fields
    segment.agreement_score = Some(agreement_score.clone());
    segment.flagged_for_review = flagged;
    segment.hypotheses = Some(hypotheses); // always retain for escalated segments

    // Contested spans from 3-way
    if let QaScore::ThreeWay { ref contested_spans, .. } = agreement_score {
        segment.contested_spans = Some(contested_spans.clone());
    }

} else {
    // INVARIANT: Non-escalated segments never scored or flagged
    segment.agreement_score = None;
    segment.flagged_for_review = false;
    segment.hypotheses = None;
    segment.contested_spans = None;
}
```

  3. `qa_flag_threshold` overridable per-request:
     - Add `qa_flag_threshold: Option<f64>` to the `TranscriptionRequest` struct in `sap-core`.
     - Add `qa_flag_threshold: Option<f64>` to the job config stored in Redis hash.
     - Worker reads from job config, falls back to env-var `QA_FLAG_THRESHOLD`, then to `DEFAULT_QA_FLAG_THRESHOLD`.

  4. Tests:

```
#[cfg(test)]
mod handler_tests {
    // Integration test: full handler flow with QA scoring

    #[tokio::test]
    async fn escalated_two_way_gets_wer_score() { /* ... */ }

    #[tokio::test]
    async fn escalated_two_way_high_wer_gets_flagged() { /* ... */ }

    #[tokio::test]
    async fn escalated_three_way_gets_margin_score() { /* ... */ }

    #[tokio::test]
    async fn escalated_three_way_low_margin_gets_flagged() { /* ... */ }

    #[tokio::test]
    async fn non_escalated_never_gets_qa_fields() {
        // Assert: agreement_score is None, flagged_for_review is false, hypotheses is None
    }

    #[tokio::test]
    async fn custom_qa_threshold_from_request_overrides_default() { /* ... */ }

    #[tokio::test]
    async fn flagged_segment_retains_all_hypotheses() { /* ... */ }

    #[tokio::test]
    async fn not_flagged_segment_still_retains_hypotheses() { /* ... */ }
}
```

- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p escalate-reconcile-worker` — flagging correct for all 2-way/3-way cases; non-escalated invariant enforced; custom threshold works

---

### Task 3: Contested spans — surface in API response

- **WHERE**: Extend `crates/sap-core/src/types.rs` (Segment struct), `services/escalate-reconcile-worker/src/qa.rs`
- **HOW**:

  1. Extend `Segment` struct in `sap-core`:

```rust
/// Contested span as surfaced to API consumers — includes the actual text for reviewer convenience.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContestedSpan {
    /// Start word index (0-based, relative to segment.words)
    #[serde(rename = "start_word")]
    pub start_word: usize,
    /// End word index (inclusive)
    #[serde(rename = "end_word")]
    pub end_word: usize,
    /// The actual text of the contested words, space-joined for display
    pub text: String,
    /// Mean vote margin across this span (0.0 - 1.0, always < 0.6)
    pub margin: f64,
}

// In Segment struct:
pub struct Segment {
    // ... existing fields ...
    /// QA agreement score. Present only for escalated segments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agreement_score: Option<QaScore>,
    /// Whether this segment is flagged for human review.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] // skip if false
    pub flagged_for_review: bool,
    /// All model hypotheses for this segment. Present only for escalated segments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hypotheses: Option<Vec<TranscriptHypothesisOutput>>,
    /// Contested spans detected by 3-way ROVER QA. Present only for 3-way escalated segments.
    #[serde(skip_serializing_if = "Option::is_none", rename = "contested_spans")]
    pub contested_spans: Option<Vec<ContestedSpan>>,
}
```

  2. `TranscriptHypothesisOutput` (API-friendly version):

```rust
/// Model hypothesis as surfaced in API response — includes model name and transcript text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptHypothesisOutput {
    /// Model identifier (e.g., "whisper-large-v3")
    pub model: String,
    /// Full transcript text for this segment from this model
    pub text: String,
    /// Mean confidence score from the model
    pub confidence: f64,
}
```

  3. Conversion helper in `services/escalate-reconcile-worker/src/qa.rs`:

```rust
use sap_core::qa::ContestedSpan as CoreContestedSpan;
use sap_core::types::ContestedSpan;

/// Convert core ContestedSpan (indices only) to API ContestedSpan (includes text).
/// Requires the segment word list to extract text.
pub fn contested_span_to_api(
    span: &CoreContestedSpan,
    words: &[String],
) -> ContestedSpan {
    let text_words: Vec<&str> = words[span.start_word_idx..=span.end_word_idx]
        .iter()
        .map(|s| s.as_str())
        .collect();
    ContestedSpan {
        start_word: span.start_word_idx,
        end_word: span.end_word_idx,
        text: text_words.join(" "),
        margin: span.margin,
    }
}
```

  4. Tests:

```
#[test]
fn contested_span_to_api_extracts_correct_text() {
    let core_span = CoreContestedSpan { start_word_idx: 1, end_word_idx: 2, margin: 0.35 };
    let words = vec!["hello".into(), "world".into(), "today".into()];
    let api_span = contested_span_to_api(&core_span, &words);
    assert_eq!(api_span.text, "world today");
    assert_eq!(api_span.margin, 0.35);
}

#[test]
fn segment_serde_roundtrip_with_contested_spans() {
    let segment = Segment {
        contested_spans: Some(vec![ContestedSpan {
            start_word: 0,
            end_word: 2,
            text: "the cat sat".into(),
            margin: 0.45,
        }]),
        ..Default::default()
    };
    let json = serde_json::to_string(&segment).unwrap();
    let parsed: Segment = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.contested_spans.unwrap()[0].text, "the cat sat");
}

#[test]
fn segment_serde_omits_null_contested_spans() {
    let segment = Segment::default();
    let json = serde_json::to_string(&segment).unwrap();
    assert!(!json.contains("contested_spans"));
}
```

- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core` — serde round-trip with contested_spans; `cargo test -p escalate-reconcile-worker` — contested spans populated for 3-way, null for 2-way and non-escalated

---

### Task 4: Store QA metadata in job result

- **WHERE**: `services/escalate-reconcile-worker/src/handler.rs`, `services/finalize-worker/src/handler.rs`
- **HOW**:

  1. In escalate-reconcile handler, after QA scoring per segment:

```rust
// Store QA results in job hash for finalize-worker to read
// Key pattern: job:{job_id} → field "segment:{n}:qa"
// Value: JSON blob with { agreement_score, flagged, contested_spans }

let qa_metadata = json!({
    "agreement_score": segment.agreement_score,
    "flagged_for_review": segment.flagged_for_review,
    "contested_spans": segment.contested_spans,
});

redis_client.hset(
    &format!("job:{}", job_id),
    &format!("segment:{}:qa", segment.index),
    serde_json::to_string(&qa_metadata)?,
).await?;
```

  2. In finalize-worker handler, when assembling final result:

```rust
// For each segment in the final result, read QA metadata if present
for segment in &mut final_result.segments {
    let qa_field = format!("segment:{}:qa", segment.index);
    if let Some(qa_json) = redis_client.hget(&job_key, &qa_field).await? {
        let qa: SegmentQaMetadata = serde_json::from_str(&qa_json)?;
        segment.agreement_score = qa.agreement_score;
        segment.flagged_for_review = qa.flagged;
        segment.contested_spans = qa.contested_spans;
    }
    // If no QA field: this segment was not escalated. Leave fields as None/false.
}
```

  3. Tests:

```
#[tokio::test]
async fn finalize_includes_qa_fields_when_present() {
    // Arrange: job hash with segment:0:qa populated, segment:1:qa not populated
    // Act: run finalize handler
    // Assert: segment[0] has agreement_score, flagged_for_review, contested_spans
    // Assert: segment[1] has None/false for all QA fields
}

#[tokio::test]
async fn finalize_omits_qa_when_none_present() {
    // Arrange: job hash with no QA metadata (all segments non-escalated)
    // Act: run finalize handler
    // Assert: all segments have agreement_score=None, flagged_for_review=false
}
```

- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p finalize-worker` — QA fields correctly assembled in final response; non-escalated segments omit QA metadata

---

### Task 5: E2E QA scoring validation test

- **WHERE**: `tests/e2e/qa_scoring.rs`
- **HOW**:

  1. Test fixture: shared test infrastructure that spawns a full pipeline (fake models returning known outputs, real Redis, real volume paths). Builds on E2E test infrastructure from Phase 03.

  2. Test cases:

```
#[tokio::test]
async fn width_1_aggressive_qa_some_flagged() {
    // GIVEN: width=1, escalation_threshold=0.5 (easy to escalate),
    //        qa_flag_threshold=0.99 (aggressive: almost everything flagged)
    // WHEN: submit job with audio that triggers known WER
    // THEN: escalated segments have agreement_score (WER value)
    // AND:   at least one segment is flagged_for_review
    // AND:   flagged segments retain all hypotheses
}

#[tokio::test]
async fn width_2_contested_spans_present() {
    // GIVEN: width=2, escalation_threshold=0.5,
    //        qa_flag_threshold=0.99 (aggressive)
    // WHEN: submit job — 3-way ROVER runs on escalated segments
    // THEN: segments have agreement_score (mean_vote_margin)
    // AND:   contested_spans populated for segments with low-margin words
    // AND:   contested_spans[].text contains actual word text
}

#[tokio::test]
async fn width_2_high_threshold_few_flagged() {
    // GIVEN: width=2, escalation_threshold=0.5,
    //        qa_flag_threshold=0.95 (very strict)
    // WHEN: submit job with good model agreement
    // THEN: few or no segments flagged_for_review
    // AND:   agreement_score still populated on all escalated segments
}

#[tokio::test]
async fn width_0_no_qa_fields_at_all() {
    // GIVEN: width=0 (no escalation)
    // WHEN: submit job
    // THEN: ALL segments have agreement_score=null
    // AND:   ALL segments have flagged_for_review=false
    // AND:   ALL segments have hypotheses=null
    // AND:   ALL segments have contested_spans=null
}

#[tokio::test]
async fn flagged_segments_retain_all_hypotheses() {
    // GIVEN: width=2, escalation_threshold=0.3, qa_flag_threshold=0.99
    // WHEN: submit job
    // THEN: every segment with flagged_for_review=true has hypotheses populated
    // AND:   hypotheses.len() == 3 (primary + secondary + tertiary)
    // AND:   each hypothesis has model, text, confidence fields
}

#[tokio::test]
async fn non_flagged_escalated_still_has_hypotheses() {
    // GIVEN: width=2, escalation_threshold=0.3, qa_flag_threshold=0.01 (lenient)
    // WHEN: submit job — some segments escalate but are not flagged
    // THEN: escalated segments have hypotheses populated
    // AND:   non-escalated segments have hypotheses=null
}

#[tokio::test]
async fn non_escalated_never_has_hypotheses() {
    // GIVEN: width=2, escalation_threshold=0.99 (very hard to escalate)
    // WHEN: submit job — most segments don't escalate
    // THEN: non-escalated segments have hypotheses=null
    // AND:   escalated segments (if any) have hypotheses populated
}

#[tokio::test]
async fn final_response_json_matches_expected_schema() {
    // GIVEN: completed job with escalated + flagged segments
    // WHEN: GET /v1/transcriptions/{job_id}
    // THEN: response JSON has correct shape:
    //   segments[].agreement_score: { TwoWay: { wer: 0.X } } or { ThreeWay: { ... } }
    //   segments[].flagged_for_review: true/false
    //   segments[].contested_spans: [{ start_word, end_word, text, margin }]
    //   segments[].hypotheses: [{ model, text, confidence }]
}
```

- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test qa_scoring` — all 8 assertions pass

---

## Acceptance Criteria

- [ ] 2-way agreement score: WER computed correctly between primary and secondary
- [ ] 3-way agreement score: mean vote margin computed from ROVER output
- [ ] Contested spans detected for low-margin words in 3-way reconciliation
- [ ] `qa_flag_threshold` correctly gates flagging (both 2-way and 3-way)
- [ ] Flagged segments have `flagged_for_review: true` and retain all hypotheses
- [ ] Non-escalated segments have `agreement_score: null`, `flagged_for_review: false`, `hypotheses: null`
- [ ] `qa_flag_threshold` overridable per-request and from config
- [ ] Contested spans surfaced in API response (3-way only)
- [ ] QA metadata stored correctly in job hash and final response
- [ ] No regression: width=0 pipeline still works exactly as before

## Files Created / Modified

| File | Action | Purpose |
|---|---|---|
| `crates/sap-core/src/qa.rs` | CREATE | Agreement score types, WER computation, margin aggregation, contested span detection |
| `crates/sap-core/src/lib.rs` | MODIFY | Add `pub mod qa;` |
| `crates/sap-core/src/types.rs` | MODIFY | Add QA fields to `Segment`; add `ContestedSpan`, `TranscriptHypothesisOutput` |
| `crates/sap-core/Cargo.toml` | MODIFY | No new deps for WER (pure Rust ~20 lines) |
| `services/escalate-reconcile-worker/src/qa.rs` | CREATE | `should_flag()`, `contested_span_to_api()`, `DEFAULT_QA_FLAG_THRESHOLD` |
| `services/escalate-reconcile-worker/src/handler.rs` | MODIFY | Integrate QA scoring after reconciliation; store QA metadata in job hash |
| `services/escalate-reconcile-worker/Cargo.toml` | MODIFY | Depends on `sap-core` (already), no new deps |
| `services/finalize-worker/src/handler.rs` | MODIFY | Read QA metadata from job hash; populate QA fields in final response |
| `services/finalize-worker/Cargo.toml` | MODIFY | No new deps |
| `tests/e2e/qa_scoring.rs` | CREATE | Full E2E validation of QA scoring, flagging, contested spans, invariants |

## Data Flow — QA Fields Through the Pipeline

```
┌─────────────────────────────────────────────────────────────────────────┐
│ escalate-reconcile-worker                                               │
│                                                                         │
│  per escalated segment:                                                 │
│    compute_agreement_score() ──→ QaScore::TwoWay { wer }                │
│                              ──→ QaScore::ThreeWay { margin, spans }    │
│    should_flag(score, threshold) ──→ bool                               │
│                                                                         │
│  per non-escalated segment:                                             │
│    segment.agreement_score = None                                       │
│    segment.flagged_for_review = false                                   │
│    segment.hypotheses = None                                            │
│    segment.contested_spans = None                                       │
│                                                                         │
│  store in Redis hash:                                                   │
│    job:{id} → segment:{n}:qa = { agreement_score, flagged, spans }      │
└────────────────────────────────┬────────────────────────────────────────┘
                                 │ q:speaker-label (passthrough)
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ finalize-worker                                                         │
│                                                                         │
│  for each segment in final result:                                      │
│    read job:{id} → segment:{n}:qa                                       │
│    ┌── if qa present: populate agreement_score, flagged, contested_spans│
│    └── if qa absent:  leave all as None/false (not escalated)           │
│                                                                         │
│  assemble TranscriptResult.segments[] with full QA metadata             │
└────────────────────────────────┬────────────────────────────────────────┘
                                 │ publish completion
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ gateway (API response)                                                  │
│                                                                         │
│  GET /v1/transcriptions/{job_id}                                        │
│    → TranscriptResult {                                                 │
│        segments: [                                                      │
│          {                                                              │
│            text: "...",                                                 │
│            start: 0.0, end: 2.5,                                       │
│            agreement_score: { TwoWay: { wer: 0.15 } },  // or null      │
│            flagged_for_review: false,                                   │
│            hypotheses: [                                                │
│              { model: "whisper-large-v3", text: "...", confidence: 0.9 }│
│            ],                                             // or null    │
│            contested_spans: [                           // or null      │
│              { start_word: 3, end_word: 5,                            │
│                text: "not sure about", margin: 0.45 }                  │
│            ]                                                           │
│          }                                                             │
│        ]                                                               │
│      }                                                                 │
└─────────────────────────────────────────────────────────────────────────┘
```

## Commit Strategy

Branch: `phase-07-qa`

Atomic commits:
1. `feat(core): add agreement score computation (2-way WER, 3-way vote margin)`
2. `feat(escalate): add QA flagging logic with qa_flag_threshold`
3. `feat(core): add contested_spans to Segment type for API surface`
4. `feat(escalate): store QA metadata in job hash for final response assembly`
5. `feat(finalize): include QA fields in final API response`
6. `test(e2e): add QA scoring and flagging validation test`

## Design Decisions

| Decision | Rationale |
|---|---|
| QA scoring only for escalated segments | Non-escalated means primary confidence was high enough; no disagreement to score. Enforced by type/control flow, not runtime check. |
| WER for 2-way, vote margin for 3-way | WER is standard for two-hypothesis comparison. Vote margin is the natural metric from ROVER's alignment output. Different domains, different metrics. |
| Invert WER to "quality" for threshold comparison | Simplifies user-facing semantics: `qa_flag_threshold` means "minimum acceptable quality" regardless of score type. Users don't need to know WER vs margin. |
| Conservative defaults (bias toward flagging) | False negative (missing a bad transcript) is worse than false positive (reviewing a good one). Default threshold 0.7 means "flag unless 70%+ confidence in agreement." |
| Contested span minimum length = 2 words | Single-word disagreements are noise (likely proper nouns, numbers, filler words). Surface spans that indicate a real problem. |
| Hypotheses always retained for escalated segments (even non-flagged) | Reviewer may want to compare models even if automated QA didn't flag. Non-flagged means "QA is confident" but human still gets the data. |
| qa_flag_threshold per-request + env var fallback | Different use cases need different strictness. Per-request lets API consumers tune; env var sets org-wide default. |
| QA metadata stored in job hash, not passed through queue messages | Follows existing pattern from Phase 03 (fan-in via Redis hash). Queue messages carry pointers, not payloads. |
