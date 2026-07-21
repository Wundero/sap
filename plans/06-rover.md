# Phase 06: Full ROVER Reconciliation (escalation_width=2)

**Goal**: Add asr-tertiary (Parakeet-TDT) integration and implement full ROVER-style Multiple Sequence Alignment with per-word confidence-weighted majority voting across 3 hypotheses. Reference: NIST SCTK ROVER algorithm (Fiscus, 1997).

**Dependencies**: Phase 02 (asr-tertiary model service running), Phase 05 (escalation gate + width=1 confidence-select path).

## Architecture Flow (this phase)

```
escalate-reconcile-worker (consumes q:escalate-reconcile):
    → read escalation_width from message
    →
    if width == 0: passthrough (unchanged from Phase 03)
    if width == 1: confidence-select (unchanged from Phase 05)
    if width == 2:
        for each escalated segment:
            → tokio::join!(
                asr_secondary.transcribe_segment(segment_audio, lang_hint),
                asr_tertiary.transcribe_segment(segment_audio, lang_hint),
            )
            → if both succeed:
                → rover_align([primary_tokens, secondary_tokens, tertiary_tokens],
                              [primary_confs, secondary_confs, tertiary_confs])
                → rover_vote(alignment_columns)
                → build merged segment from voted words
                → compute whole-segment confidence = mean(vote_margins)
                → set escalated: true
                → store all 3 hypotheses with model tags
            → if one fails:
                → fall back to width=1 (confidence-select with surviving model)
                → log warning with failed model name
            → if both fail:
                → keep primary only
                → set escalation_failed: true
                → log error

    for non-escalated segments:
        → passthrough primary
        → set escalated: false, hypotheses: None

    → enqueue q:speaker-label
```

## Detailed Tasks

### Task 1: ROVER alignment algorithm — edit-distance-based MSA

- **WHERE**: `crates/sap-core/src/rover.rs` (NEW module)
- **HOW** (TDD — write alignment tests first with known NIST SCTK reference cases):

  **Step 1a**: Create `crates/sap-core/src/rover.rs` with module declaration in `lib.rs`.

  **Step 1b**: Define data structures:

  ```rust
  /// One column in a Word Confusion Network (WCN).
  /// Each column represents a set of words from different hypotheses
  /// that align to the same position in the reference sequence.
  #[derive(Debug, Clone, PartialEq)]
  pub struct AlignedColumn {
      /// Words from each hypothesis at this position.
      /// None = null word (ε) indicating insertion or deletion.
      pub words: Vec<Option<String>>,
      /// Per-word confidences. None when word is None.
      pub confidences: Vec<Option<f64>>,
  }

  impl AlignedColumn {
      /// Number of non-null (real) words in this column.
      pub fn real_word_count(&self) -> usize;
      /// Whether this column contains only null words (all deletions).
      pub fn is_all_null(&self) -> bool;
  }
  ```

  **Step 1c**: Implement `rover_align`:

  ```rust
  /// Align N word sequences into a Word Confusion Network via
  /// iterative pairwise edit-distance alignment.
  ///
  /// Algorithm (NIST SCTK ROVER):
  /// 1. Start with primary hypothesis as reference alignment (1 row)
  /// 2. For each subsequent hypothesis:
  ///    a. Compute Levenshtein edit distance between reference and new hypothesis
  ///    b. Trace back to get alignment: match, substitution, insertion, deletion
  ///    c. Merge: insert null words (ε) where new hypothesis has insertions
  ///       relative to reference, and vice versa for deletions
  ///    d. Update reference alignment matrix
  /// 3. Return final WCN as Vec<AlignedColumn>
  ///
  /// Edit costs:
  /// - Substitution: cost = 1.0 (always; word identity determines match)
  /// - Insertion: cost = 1.0
  /// - Deletion: cost = 1.0
  ///
  /// Word matching: case-insensitive, whitespace-normalized.
  /// Null word representation: empty string "" maps to None in output.
  pub fn rover_align(
      hypotheses: &[&[String]],
      confidences: &[&[f64]],
  ) -> Vec<AlignedColumn>
  ```

  **Step 1d**: Levenshtein helper (private):

  ```rust
  fn levenshtein_align(
      ref_words: &[String],
      hyp_words: &[String],
  ) -> Vec<AlignmentOp>
  // AlignmentOp: Match(usize, usize) | Sub(usize, usize) |
  //              Insert(usize) | Delete(usize)
  ```

  **Step 1e**: Tests (written FIRST, before implementation):

  | Test name | Given | Then |
  |---|---|---|
  | `align_identical_three_way` | 3 hypotheses: all "hello world" | 2 columns, each with 3 identical non-null words |
  | `align_substitution` | "hello world" vs "helo world" vs "hello world" | col 1: {hello, helo, hello} — substitution |
  | `align_deletion` | "the cat sat" vs "cat sat" vs "the cat sat" | col 1: {the, ε, the} — deletion in hyp 2 |
  | `align_insertion` | "cat sat" vs "the cat sat" vs "cat sat" | col 1: {ε, the, ε} — insertion in hyp 2 |
  | `align_mixed_three_way` | "the quick brown fox" vs "quick brown fox" vs "the quick red fox" | correct alignment matrix with both deletion (col 1) and substitution (col 3) |
  | `align_empty_input` | `&[]` | empty Vec |
  | `align_single_hypothesis` | 1 hypothesis "hello" | each word in its own column |
  | `align_case_insensitive` | "Hello" vs "hello" vs "HELLO" | treated as match |
  | `align_different_lengths` | "a b c d" vs "a c d" vs "a b x d" | columns correctly handle deletion + substitution + insertion |

- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core --lib rover` — all 9 alignment test cases pass; alignment output matches expected confusion network structure

### Task 2: Per-word voting — confidence-weighted majority

- **WHERE**: `crates/sap-core/src/rover.rs` (extend)
- **HOW** (TDD):

  **Step 2a**: Define result structures:

  ```rust
  /// Result of ROVER voting on a single aligned column.
  #[derive(Debug, Clone, PartialEq)]
  pub struct RoverWord {
      /// The winning word for this column.
      pub word: String,
      /// Vote margin: winner_weight / total_weight.
      /// Range (0.5, 1.0]. 1.0 = unanimous.
      /// Computed as sum of confidences for winning word
      /// divided by sum of all confidences in the column.
      pub vote_margin: f64,
  }

  /// Complete ROVER voting result.
  #[derive(Debug, Clone, PartialEq)]
  pub struct RoverResult {
      /// Concatenated winning words (space-joined).
      pub text: String,
      /// Per-word vote margins, one per output word.
      pub words: Vec<RoverWord>,
  }
  ```

  **Step 2b**: Implement `rover_vote`:

  ```rust
  /// Apply confidence-weighted majority voting to WCN columns.
  ///
  /// For each column:
  /// 1. Gather all non-null (word, confidence) pairs
  /// 2. Group by word identity (case-insensitive)
  /// 3. For each distinct word: total_weight = sum of confidences
  ///    of all hypotheses that produced that word
  /// 4. Winner = word with highest total_weight
  /// 5. vote_margin = winner_total_weight / sum(all_weights)
  /// 6. If column is all-null → skip (no output word)
  ///
  /// Tie-breaking: if two words have equal total_weight,
  /// prefer the one from the primary hypothesis (first row).
  pub fn rover_vote(columns: &[AlignedColumn]) -> RoverResult
  ```

  **Step 2c**: Tests (written FIRST):

  | Test name | Given | Then |
  |---|---|---|
  | `vote_unanimous` | 3-way identical: "hello" [0.9, 0.8, 0.7] | word="hello", margin=1.0 |
  | `vote_simple_tie` | "hello"[0.5,0.5], "helo"[0.5] | word="hello", margin=0.67 (1.0/1.5) |
  | `vote_weighted_minority_win` | "hello"[0.95], "helo"[0.3,0.3] | word="hello", margin=0.61 (0.95/1.55) |
  | `vote_all_null_column_skipped` | col with [ε, ε, ε] | skipped, no output word |
  | `vote_mixed_null_real` | "the"[0.9], ε, "the"[0.8] | word="the", margin=1.0 (only one distinct word with weight 1.7) |
  | `vote_primary_tiebreaker` | "hello"[0.5] (primary), "helo"[0.5] (secondary) | word="hello" (primary wins tie) |
  | `vote_multi_column` | 3 columns: ["the" unanimous, "cat" split, "sat" unanimous] | 3 output words with correct margins |
  | `vote_empty_columns` | `&[]` | text="", words=[] |
  | `vote_single_word_column` | only one real word: "hello"[0.8] | word="hello", margin=1.0 |
  | `vote_confidence_range` | margins always in (0.5, 1.0] | all margins within valid range |
  | `vote_three_way_close` | "a"[0.4], "b"[0.35], "c"[0.25] | word="a", margin=0.4 |

- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core --lib rover` — all 11 voting test cases pass

### Task 3: sap-model — implement TertiaryAsrClient

- **WHERE**: `crates/sap-model/src/asr_tertiary.rs` (implement real HTTP client)
- **HOW**:

  **Step 3a**: Implement `SherpaOnnxTertiaryClient`:

  ```rust
  /// HTTP client for asr-tertiary (sherpa-onnx Parakeet-TDT).
  ///
  /// Calls POST {base_url}/asr with raw audio bytes
  /// and optional language hint.
  pub struct SherpaOnnxTertiaryClient {
      client: reqwest::Client,
      base_url: String,
  }

  impl SherpaOnnxTertiaryClient {
      /// Create with configurable timeout (default 30s).
      pub fn new(base_url: String) -> Self;

      /// Create with custom reqwest::Client (for testing).
      pub fn with_client(client: reqwest::Client, base_url: String) -> Self;
  }

  #[async_trait]
  impl AsrTertiaryClient for SherpaOnnxTertiaryClient {
      async fn transcribe_segment(
          &self,
          audio_bytes: &[u8],
          language_hint: &str,
      ) -> Result<TertiaryTranscriptResult, String>;
  }
  ```

  **Step 3b**: Request/response format:
  - POST `{base_url}/asr`
  - Headers: `Content-Type: application/octet-stream`, `X-Language: {language_hint}`
  - Body: raw audio bytes (WAV, 16kHz mono 16-bit PCM)
  - Response (200): `{ "text": "...", "tokens": [{ "text": "...", "confidence": 0.95, "start": 0.0, "end": 0.5 }], "language": "en" }`
  - Error response: `{ "error": "..." }` with appropriate HTTP status

  **Step 3c**: Error handling:
  - Connection refused → `"tertiary: service unavailable"`
  - Timeout (30s) → `"tertiary: request timed out after 30s"`
  - HTTP 4xx → `"tertiary: bad request: {detail}"`
  - HTTP 5xx → `"tertiary: server error: {detail}"`
  - Invalid JSON response → `"tertiary: invalid response format"`

  **Step 3d**: `TertiaryTranscriptResult` type:
  ```rust
  #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
  pub struct TertiaryTranscriptResult {
      pub text: String,
      pub tokens: Vec<TertiaryToken>,
      pub language: String,
  }

  #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
  pub struct TertiaryToken {
      pub text: String,
      pub confidence: f64,
      pub start: f64,
      pub end: f64,
  }
  ```

  **Step 3e**: Tests with wiremock:
  - `test_tertiary_transcribe_success`: mock returns valid JSON → Ok(result) with correct fields
  - `test_tertiary_transcribe_server_error`: mock returns 500 → Err with "server error"
  - `test_tertiary_transcribe_timeout`: mock delays beyond timeout → Err with "timed out"
  - `test_tertiary_transcribe_invalid_json`: mock returns malformed JSON → Err with "invalid response format"
  - `test_tertiary_transcribe_empty_audio`: mock returns empty result → Ok with empty text

- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-model -- asr_tertiary` — 5 tests pass

### Task 4: escalate-reconcile-worker — width=2 ROVER path

- **WHERE**: `services/escalate-reconcile-worker/src/reconcile.rs` (extend), `services/escalate-reconcile-worker/src/handler.rs` (extend)
- **HOW** (TDD):

  **Step 4a**: `reconcile.rs` — Add `reconcile_rover`:

  ```rust
  use sap_core::rover::{rover_align, rover_vote, RoverResult};
  use sap_model::{AsrSecondaryClient, AsrTertiaryClient};

  /// Reconcile a segment using full 3-way ROVER voting.
  ///
  /// Steps:
  /// 1. Tokenize primary, secondary, tertiary transcripts into words
  /// 2. Extract per-word confidences from each token stream
  /// 3. Align via edit-distance MSA (rover_align)
  /// 4. Vote via confidence-weighted majority (rover_vote)
  /// 5. Build merged Segment from voted words
  /// 6. Store all 3 hypotheses with model tags
  /// 7. Compute per-word vote margins → qa_data
  pub async fn reconcile_rover(
      primary: &Segment,
      primary_tokens: &[Token],
      secondary: &SecondaryTranscriptResult,
      tertiary: &TertiaryTranscriptResult,
  ) -> Result<Segment, ReconcilerError>
  ```

  **Step 4b**: Tokenization helper:

  ```rust
  /// Split transcript text into word tokens.
  /// Preserves per-word confidence from model output.
  /// Handles: whitespace normalization, empty strings,
  /// multi-word tokens (split into multiple words, each with same confidence).
  fn tokenize_to_words(text: &str, tokens: &[impl HasTokenFields]) -> (Vec<String>, Vec<f64>)
  ```

  **Step 4c**: Segment building from ROVER result:

  ```rust
  fn build_merged_segment(
      primary: &Segment,
      rover_result: &RoverResult,
      secondary_hypothesis: &Hypothesis,
      tertiary_hypothesis: &Hypothesis,
  ) -> Segment
  ```
  - Sets `text` to `rover_result.text`
  - Sets `confidence` to mean of all `vote_margin` values
  - Sets `escalated: true`
  - Sets `agreement_score` to Some(mean vote margin)
  - Stores 3 hypotheses in `hypotheses` field:
    - `Hypothesis { model: "primary".into(), text: primary.text, confidence: primary.confidence }`
    - `Hypothesis { model: "secondary".into(), text: secondary.text, confidence: secondary.confidence }`
    - `Hypothesis { model: "tertiary".into(), text: tertiary.text, confidence: tertiary.confidence }`
  - Sets `flagged_for_review`: true if mean vote margin < 0.7
  - Stores per-word margins in segment metadata (e.g., `qa_data` field)

  **Step 4d**: `handler.rs` — Width=2 dispatch:

  ```rust
  async fn handle_escalated_segment_width2(
      segment: &Segment,
      segment_audio: &[u8],
      language_hint: &str,
      secondary_client: &dyn AsrSecondaryClient,
      tertiary_client: &dyn AsrTertiaryClient,
  ) -> Segment
  {
      // Call secondary and tertiary in parallel
      let (secondary_result, tertiary_result) = tokio::join!(
          secondary_client.transcribe_segment(segment_audio, language_hint),
          tertiary_client.transcribe_segment(segment_audio, language_hint),
      );

      match (secondary_result, tertiary_result) {
          (Ok(sec), Ok(tert)) => {
              // Full ROVER: both succeeded
              reconcile_rover(segment, &segment.tokens, &sec, &tert)
                  .unwrap_or_else(|e| {
                      tracing::warn!(error = %e, "ROVER reconcile failed, falling back to primary");
                      segment.clone()
                  })
          }
          (Ok(sec), Err(e)) => {
              // Tertiary failed: degrade to width=1
              tracing::warn!(error = %e, "Tertiary ASR failed, falling back to width=1");
              reconcile_confidence_select(segment, &sec)
          }
          (Err(e), Ok(tert)) => {
              // Secondary failed: degrade to width=1 with tertiary
              tracing::warn!(error = %e, "Secondary ASR failed, using tertiary for width=1");
              reconcile_confidence_select_with_tertiary(segment, &tert)
          }
          (Err(e1), Err(e2)) => {
              // Both failed: keep primary
              tracing::error!(
                  secondary_error = %e1,
                  tertiary_error = %e2,
                  "Both secondary and tertiary ASR failed"
              );
              let mut s = segment.clone();
              s.escalated = false;
              s.escalation_failed = true;
              s
          }
      }
  }
  ```

  **Step 4e**: Main handler dispatch (extend existing):

  ```rust
  async fn handle_message(msg: EscalateReconcileMessage) -> Result<()> {
      let segments = load_segments(&msg.job_id).await?;

      let processed: Vec<Segment> = match msg.escalation_width {
          0 => segments, // passthrough
          1 => process_width1(&segments, msg).await?,
          2 => process_width2(&segments, msg).await?,
          w => return Err(anyhow!("unsupported escalation_width: {}", w)),
      };

      store_segments(&msg.job_id, &processed).await?;
      enqueue_speaker_label(&msg.job_id).await?;
      Ok(())
  }
  ```

  **Step 4f**: Tests:

  Unit tests (`reconcile.rs`):
  - `test_reconcile_rover_unanimous`: synthetic 3-way identical transcripts → merged text matches
  - `test_reconcile_rover_with_substitution`: one model has typo → ROVER selects correct word
  - `test_reconcile_rover_hypotheses_stored`: all 3 hypotheses present with correct model tags
  - `test_reconcile_rover_vote_margins`: qa_data contains per-word margins in (0.5, 1.0]
  - `test_tokenize_to_words_single`: one token → one word
  - `test_tokenize_to_words_multi_word_token`: "hello world" as single token → split into two words
  - `test_build_merged_segment_confidence`: segment confidence = mean of vote margins
  - `test_build_merged_segment_review_flag`: low agreement → flagged_for_review = true

  Integration tests (`handler.rs`):
  - `test_width2_both_succeed`: mock secondary + tertiary succeed → segment has ROVER text + 3 hypotheses
  - `test_width2_tertiary_fails_gracefully`: mock tertiary error → segment processed with width=1 fallback
  - `test_width2_secondary_fails_gracefully`: mock secondary error → tertiary used for width=1
  - `test_width2_both_fail`: mock both errors → primary kept, escalation_failed=true
  - `test_width2_parallel_calls`: verify secondary and tertiary called concurrently (use tokio time metrics)
  - `test_width2_language_hint_passed`: verify language hint sent to both model clients
  - `test_width2_non_escalated_passthrough`: non-escalated segment unchanged
  - `test_width2_mixed_segments`: some escalated, some not → only escalated segments processed

- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p escalate-reconcile-worker` — 16 tests pass (8 reconcile unit + 8 handler integration)

### Task 5: E2E ROVER validation test

- **WHERE**: `tests/e2e/rover.rs`
- **HOW**:

  **Step 5a**: E2E test scenarios:

  | Test | Setup | Assertions |
  |---|---|---|
  | `rover_width2_escalation_full_pipeline` | Submit job with `escalation_width=2`, `escalation_threshold=0.99` (force escalation). All 3 model services available. | 1. Response contains `escalated: true` on at least one segment. 2. Escalated segment has exactly 3 hypotheses. 3. Each hypothesis has correct `model` tag. 4. Merged `text` is non-empty. 5. `agreement_score` is Some and in (0, 1]. |
  | `rover_width2_high_threshold_no_escalation` | Submit job with `escalation_width=2`, `escalation_threshold=0.0` (never escalate). | All segments have `escalated: false`, `hypotheses: null`. |
  | `rover_width1_only_two_hypotheses` | Submit job with `escalation_width=1`, low threshold. | Escalated segments have exactly 2 hypotheses (primary + secondary). No tertiary. |
  | `rover_width2_tertiary_down_fallback` | Submit job with width=2, tertiary service stopped. | Pipeline completes. Escalated segments have 2 hypotheses (primary + secondary). `escalation_failed: true` on affected segments. |
  | `rover_width2_long_audio_stress` | Submit 3+ minute audio file with width=2, low threshold. | ROVER completes within 2x width-1 latency. No OOM. No timeout. Result contains valid merged text. |
  | `rover_width2_response_schema` | Submit job, inspect response JSON. | Response matches PRD §7 contract: `segments[].escalated`, `segments[].agreement_score`, `segments[].hypotheses[]` with `model` + `text` + `confidence` fields all present. |
  | `rover_width2_language_hint_propagation` | Submit job with `language: "es"`. | Verify secondary and tertiary receive `X-Language: es` header (via wiremock request recording). |
  | `rover_width2_segment_level_confidence` | Inspect merged segment confidence. | Confidence = mean of per-word vote margins. Value in (0, 1]. |

  **Step 5b**: Test fixtures:
  - Standard test WAV: `tests/e2e/fixtures/sample_audio.wav` (from Phase 03)
  - Long audio WAV: `tests/e2e/fixtures/long_audio.wav` (2+ minutes, generated or from test dataset)

  **Step 5c**: Test infrastructure:
  - Start full docker compose with all 3 model services (primary, secondary, tertiary) + redis + postgres + all stage workers
  - Wiremock for tertiary failure scenarios: intercept and return 503
  - Measure latency: record start time before POST, end time when response received

  **Step 5d**: Stress test assertions:
  - Response time < (width-1 time * 2.0)
  - Memory usage stable (no monotonic growth across segments)
  - All segments have consistent structure (no partial/missing data)
  - `cargo test --test rover -- --nocapture` to see timing output

- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test rover` — all 8 E2E test scenarios pass

## Acceptance Criteria

- [ ] ROVER alignment algorithm correctly aligns 3 word sequences (9 alignment tests pass)
- [ ] Per-word voting: confidence-weighted majority produces correct merged text (11 voting tests pass)
- [ ] Vote margins computed for every word in merged output, range (0.5, 1.0]
- [ ] `SherpaOnnxTertiaryClient` implemented with correct HTTP contract and error handling (5 tests pass)
- [ ] width=2 escalation: both secondary and tertiary called in parallel for escalated segments
- [ ] ROVER-merged text present in response for escalated segments
- [ ] All 3 hypotheses retained per escalated segment with correct model tags (`"primary"`, `"secondary"`, `"tertiary"`)
- [ ] Language hints passed correctly to secondary and tertiary (verified via wiremock)
- [ ] Fallback: if tertiary fails, width=2 degrades to width=1 gracefully (warning logged, not error)
- [ ] Fallback: if secondary fails, tertiary used for width=1 degrade (warning logged)
- [ ] Fallback: if both secondary+tertiary fail, primary kept with `escalation_failed: true` (error logged)
- [ ] ROVER doesn't introduce significant latency (< 2x width=1 time per segment on 2+ min audio)
- [ ] Response still matches PRD §7 contract shape (all fields present, no breaking changes)
- [ ] Zero clippy warnings, zero `unwrap()`/`expect()` in library code
- [ ] All public functions in `rover.rs` have rustdoc comments with examples
- [ ] `escalation_failed` field added to `Segment` type in `sap-core`

## Commit Strategy

Branch: `phase-06-rover`

Atomic commits:

1. `feat(core): implement ROVER multiple sequence alignment algorithm`
   - `crates/sap-core/src/rover.rs` (new): `rover_align`, `AlignedColumn`, `levenshtein_align`
   - `crates/sap-core/src/lib.rs`: add `pub mod rover;`

2. `feat(core): implement confidence-weighted per-word voting`
   - `crates/sap-core/src/rover.rs` (extend): `rover_vote`, `RoverResult`, `RoverWord`

3. `feat(model): implement SherpaOnnxTertiaryClient for asr-tertiary`
   - `crates/sap-model/src/asr_tertiary.rs` (extend): `SherpaOnnxTertiaryClient` impl, `TertiaryTranscriptResult`, `TertiaryToken`
   - `crates/sap-core/src/types.rs`: add `escalation_failed: bool` field to `Segment`

4. `feat(escalate): add width=2 ROVER reconciliation path with parallel secondary+tertiary calls`
   - `services/escalate-reconcile-worker/src/reconcile.rs` (extend): `reconcile_rover`, `tokenize_to_words`, `build_merged_segment`
   - `services/escalate-reconcile-worker/src/handler.rs` (extend): `handle_escalated_segment_width2`, width dispatch in `handle_message`

5. `feat(escalate): add graceful degradation when tertiary or secondary unavailable`
   - `services/escalate-reconcile-worker/src/handler.rs` (extend): width-2 fallback matrix (both fail, one fails, other fails)

6. `test(e2e): add ROVER validation test with all width/threshold combinations`
   - `tests/e2e/rover.rs` (new): 8 E2E scenario tests
   - `tests/e2e/fixtures/long_audio.wav` (new): stress test fixture

## Risk Register

| Risk | Likelihood | Impact | Mitigation |
|------|-----------|--------|------------|
| ROVER alignment O(n²·m) where n=words, m=hypotheses could be slow on long segments | Low | Medium | Word-level alignment, not character-level. Typical segment is 5-30 words. Cap at 3 hypotheses. Benchmark on 2+ min audio in E2E. |
| Parakeet-TDT produces different tokenization than Whisper (subword vs word) | Medium | Medium | `tokenize_to_words` normalizes both to whitespace-split words. Test with real Parakeet-TDT output. |
| `tokio::join!` on two HTTP calls doubles failure surface | Medium | Low | Graceful degradation handles all 4 failure combinations. Warning logs distinguish types. |
| Vote margins purely confidence-based may miss semantic differences (e.g., "two" vs "too") | Low | Low | Phase 07 (QA scoring) adds semantic similarity. ROVER is syntactic alignment only. |
| `escalation_failed` field added to `Segment` is a schema change; may break downstream workers | Low | High | Add field with `#[serde(default)]` so existing serialized segments deserialize correctly. Test backward compatibility. |
| Tertiary model not available in all deployment environments | Medium | Medium | Feature-gate behind `escalation_width=2`. Width=1 is default. Document that width=2 requires tertiary service. |
| `cargo test -p sap-core --lib rover` test count grows with Phase 05 core tests | Low | Low | 20 new rover tests (9 align + 11 vote). Total sap-core lib tests: ~28. Still well within test suite budget. |

## Dependency Graph

```
Phase 05 (escalation gate + width=1)  ──┐
                                         ├──> Task 1 (rover_align) ──> Task 2 (rover_vote)
Phase 02 (asr-tertiary service)  ────────┤                                        │
                                         │                                        ▼
                                         └──> Task 3 (TertiaryAsrClient) ──> Task 4 (width=2 handler)
                                                                                  │
                                                                                  ▼
                                                                           Task 5 (E2E rover test)
```

Tasks 1 and 3 are parallelizable. Task 2 depends on Task 1 (needs `AlignedColumn`). Task 4 depends on Tasks 2+3. Task 5 is the final gate.
