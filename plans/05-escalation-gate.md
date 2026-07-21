# Phase 05: Real ASR Integration + Escalation Gate (width=1)

**Goal**: Wire real asr-primary + asr-secondary; implement escalation gate with confidence-select reconciliation. The pipeline now produces real transcripts with per-word confidence and escalates low-confidence segments.

**Dependencies**: Phase 02 (asr-primary + asr-secondary model services), Phase 03 (passthrough pipeline with all 8 workers), Phase 04 (crash handling verified on passthrough pipeline).

---

## Architecture: Escalation Gate (width=1) + Confidence-Select

```
preprocess-worker:
    [Phase 03 existing: VAD, write segments]
    NEW: compute SNR per segment, store in job hash

transcribe-worker:
    [Phase 03: consumed q:transcribe-primary with stub]
    NEW: real VllmAsrClient call with logprobs=true
    → PrimaryTranscriptResult { text, tokens, language }
    → compute per-segment avg_confidence from token logprobs
    → store in job hash per segment

diarize-worker:
    [Phase 03: consumed q:diarize with stub]
    NEW: real DiarizationClient call on full audio
    → Vec<DiarizationTurn> { start, end, speaker }
    → store in job hash

align-merge-worker:
    [Phase 03: stub passthrough merge]
    NEW: timestamp-based alignment merge
    → for each diarization turn, collect tokens within [start, end]
    → produce Vec<Segment> with text, confidence, speaker

escalate-reconcile-worker:
    [Phase 03: no-op width=0 passthrough]
    NEW: escalation gate + confidence-select reconciliation

    For each segment:
    1. should_escalate(segment, avg_confidence, snr, thresholds)
       → YES if avg_confidence < escalation_threshold OR snr < snr_threshold
    2. NO:  segment.escalated = false, segment.hypotheses = null
       → passthrough
    3. YES: call asr-secondary with language hint from primary
       → reconcile_confidence_select(primary, secondary)
       → segment.escalated = true, segment.hypotheses = [primary_hypothesis, secondary_hypothesis]
       → segment.text = higher-confidence hypothesis text

    Enqueue q:speaker-label
```

---

## Task Dependency Graph

```
T1 (VllmAsrClient in sap-model)
 │
 ├──> T2 (transcribe-worker wires real ASR)
 │
T3 (DiarizationClient wire) — parallel to T1+T2
 │
T4 (SNR estimation in sap-audio) — parallel to T1+T2+T3
 │
 ├──> T5 (preprocess-worker SNR storage)
 │
T6 (align-merge real merge) — depends on T2+T3 (needs real types for tokens+turns)
 │
T7 (escalate gate+reconcile) — depends on T2+T6 (needs real segments+confidence)
 │
T8 (E2E escalation test) — depends on T1-T7 all done
```

---

## Detailed Tasks

### Task 1: sap-model — VllmAsrClient with logprobs parsing
- **WHERE**: `crates/sap-model/src/asr_primary.rs`
- **HOW** (TDD — wiremock tests first):
  - Implement `VllmAsrClient` struct implementing the `AsrPrimaryClient` trait (defined in Phase 01 Task 6c):
    ```rust
    pub struct VllmAsrClient {
        client: reqwest::Client,
        base_url: String,
        timeout: Duration,
    }
    ```
  - Constructor: `VllmAsrClient::new(base_url: String) -> Self` — creates `reqwest::Client` with 60s timeout, JSON support.
  - `transcribe(&self, audio_bytes: &[u8], keyterms: Option<&[String]>) -> Result<PrimaryTranscriptResult, SapError>`:
    1. Base64-encode `audio_bytes`.
    2. Build OpenAI-compatible chat completions request body:
       ```json
       {
         "model": "qwen3-asr",
         "messages": [
           {
             "role": "user",
             "content": [
               {
                 "type": "audio_url",
                 "audio_url": { "url": "data:audio/wav;base64,<base64>" }
               },
               { "type": "text", "text": "Transcribe the audio.<keyterms_prompt>" }
             ]
           }
         ],
         "logprobs": true,
         "top_logprobs": 1,
         "max_tokens": 1024,
         "temperature": 0.0
       }
       ```
    3. If `keyterms` provided, append to the text prompt: `"Use these key terms for guidance: {terms_csv}"`.
    4. POST to `{base_url}/v1/chat/completions`.
    5. Check HTTP status: non-2xx → `SapError::ModelError { model: "asr-primary".into(), detail: status + body }`.
    6. Parse response JSON:
       - Extract `choices[0].message.content` → `text` field.
       - Extract `choices[0].logprobs.content[]` → iterate entries:
         - Each entry: `{ token: String, logprob: f64, top_logprobs: [{ token: String, logprob: f64 }] }`
         - Convert logprob to linear confidence: `confidence = exp(logprob)`
         - Build `Token { text, confidence, start: 0.0, end: 0.0 }` (timestamps not available from vLLM chat API; interpolate later with `align_merge` using VAD segment boundaries).
       - Extract detected language from response: check `choices[0].message` for `language` field in metadata, fallback to `"en"` if absent.
    7. Compute overall confidence: exponential of average logprob across all tokens.
    8. Return `PrimaryTranscriptResult { text, tokens, language, confidence }`.
  - Error handling: network timeout → retry up to 3x with exponential backoff (1s, 2s, 4s) inside `transcribe()`. All retries exhausted → return error.
  - **Wiremock tests** (RED first):
    - `test_transcribe_success` — mock returns valid chat/completions JSON with logprobs; assert `PrimaryTranscriptResult` parses correctly, text matches, tokens have expected confidence values.
    - `test_transcribe_with_keyterms` — verify keyterms included in request body prompt.
    - `test_transcribe_server_error_500` — mock returns 500; assert error returned (not panic).
    - `test_transcribe_retry_on_timeout` — mock returns timeout first, then success; assert retry logic works.
    - `test_transcribe_logprob_to_confidence` — assert `exp(-1.0)` ≈ 0.3679, `exp(-0.1)` ≈ 0.9048.
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p sap-model` — 5 new wiremock tests pass; `cargo build -p sap-model`

### Task 2: transcribe-worker — wire real asr-primary with per-segment confidence
- **WHERE**: `services/transcribe-worker/src/handler.rs`, `services/transcribe-worker/src/config.rs`
- **HOW** (TDD — handler unit test with wiremock):
  - `config.rs`: `TranscribeWorkerConfig { asr_primary_url: String, retry_max: u32 (default 3), retry_backoff_ms: u64 (default 1000) }`. From env vars + figment.
  - `main.rs`: On startup, create `VllmAsrClient`, pass to handler.
  - `handler.rs` — `async fn process(msg: TranscribeMessage, client: &VllmAsrClient, redis: &mut JobState) -> Result<()>`:
    1. Read segment list from job hash: get `segment_count` set by preprocess-worker.
    2. For each segment `n` (0..segment_count):
       a. Read audio bytes from `{shared_volume_path}/{job_id}/segments/seg_{n}.wav` via `sap-audio::io::read_audio`.
       b. Call `client.transcribe(&audio_bytes, msg.keyterms.as_deref())` — returns `PrimaryTranscriptResult`.
       c. Compute per-segment average confidence: `mean(token.confidence for token in result.tokens)`.
       d. Store in job hash:
          - `segment:{n}:text = result.text`
          - `segment:{n}:language = result.language`
          - `segment:{n}:avg_confidence = <f64>`
          - `segment:{n}:tokens = <JSON array of Token>`
    3. After all segments processed, store aggregate in job hash:
       - `transcription_result = { "segments": [...], "dominant_language": <most common language> }`
    4. Fan-in check (existing from Phase 03):
       - `HSETNX job:{id} transcribe_done true`
       - If `diarize_done` exists → enqueue `q:align-merge`
    5. ACK message AFTER all segment processing + fan-in enqueue succeeds.
  - Error handling per segment: if asr-primary call fails after retries → log error, store error details per segment (`segment:{n}:error`), continue to next segment. If ALL segments fail → set job status to `Failed`.
  - Store detected language per segment; compute dominant language (most frequent) for `TranscriptResult.dominant_language`.
  - **Tests**:
    - `test_process_single_segment` — wiremock asr-primary returns single-segment response; assert job hash populated correctly.
    - `test_process_multiple_segments` — mock returns different text per call; assert all segments stored.
    - `test_confidence_computation` — mock returns tokens with known logprobs; assert per-segment avg_confidence matches expected value.
    - `test_partial_failure` — mock fails for segment 2; assert segment 1 and 3 processed, segment 2 has error field, job not failed.
    - `test_all_failure` — mock fails for all segments; assert job status `Failed`.
    - `test_fanin_trigger` — diarize already done; assert `q:align-merge` enqueued exactly once.
    - `test_dominant_language_detection` — 3 segments "en", 1 segment "fr"; assert dominant = "en".
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p transcribe-worker` — all 7 tests pass

### Task 3: diarize-worker — wire real diarization service
- **WHERE**: `services/diarize-worker/src/handler.rs`, `services/diarize-worker/src/config.rs`
- **HOW** (TDD — handler unit test with wiremock):
  - `config.rs`: `DiarizeWorkerConfig { diarization_url: String, retry_max: u32 (default 3) }`.
  - `handler.rs` — `async fn process(msg: DiarizeMessage, client: &HttpDiarizationClient, redis: &mut JobState) -> Result<()>`:
    1. Read FULL preprocessed audio from shared volume (not segments — diarization needs full file for speaker clustering):
       - Read `{shared_volume_path}/{job_id}/preprocessed.wav` (preprocess-worker writes normalized full audio in Phase 03 Task 2).
       - If not found, fall back to `original.wav`.
    2. Call `client.diarize(&audio_bytes, msg.num_speakers)` — returns `Vec<DiarizationTurn>`.
    3. If `num_speakers` provided in request, it was already passed to diarization service to reduce over/under-clustering. The response turns should cluster around that count.
    4. Store result in job hash:
       - `diarization_result = { "turns": [{ start, end, speaker }] }`
       - `detected_speaker_count = <usize>` (count of unique speakers in turns)
    5. Fan-in check (existing from Phase 03):
       - `HSETNX job:{id} diarize_done true`
       - If `transcribe_done` exists → enqueue `q:align-merge`
    6. ACK after enqueue.
  - Error handling: retry 3x, then fail job with `StageFailed { stage: "diarize", reason }`.
  - **Tests**:
    - `test_process_single_speaker` — wiremock returns 1 speaker; assert job hash populated, detected_speaker_count = 1.
    - `test_process_multi_speaker` — mock returns 3 speakers; assert detected_speaker_count = 3.
    - `test_process_with_num_speakers_hint` — verify `num_speakers` passed in HTTP request header `X-Num-Speakers`.
    - `test_fanin_trigger` — transcribe already done; assert `q:align-merge` enqueued.
    - `test_service_unavailable` — mock returns 503 three times; assert job status `Failed`.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p diarize-worker` — 5 new tests pass; e2e test with multi-speaker audio → correct number of speakers detected

### Task 4: sap-audio — SNR estimation
- **WHERE**: `crates/sap-audio/src/snr.rs`, `crates/sap-audio/src/lib.rs` (add module)
- **HOW** (TDD — unit tests with synthetic signals):
  - `snr.rs`: `fn estimate_snr(audio_samples: &[f32], speech_segments: &[SpeechSegment], sample_rate: u32) -> f64`
    1. Compute signal power:
       - For each `SpeechSegment { start, end }`, convert to sample indices: `start_sample = (start * sample_rate) as usize`, `end_sample = (end * sample_rate) as usize`.
       - Collect all samples within speech regions.
       - `signal_power = mean(sample^2 for sample in speech_samples)`.
    2. Compute noise power:
       - Collect all samples OUTSIDE speech regions.
       - If no non-speech samples exist (entire audio is speech), return `f64::NEG_INFINITY`.
       - `noise_power = mean(sample^2 for sample in noise_samples)`.
    3. `snr_db = 10.0 * log10(signal_power / noise_power)`.
    4. Clamp to reasonable range: `[-20.0, 120.0]` dB (avoid infinities from near-zero noise).
  - Also add helper: `fn estimate_snr_simple(audio: &[f32], sample_rate: u32) -> f64` — energy-based guess when no VAD segments available:
    - Bottom 30% of frames by energy = noise estimate.
    - Top 30% of frames by energy = signal estimate.
    - Same formula as above.
  - **Tests**:
    - `test_snr_clean_signal` — pure 440Hz sine wave (signal) + low white noise (noise floor 0.001). VAD segments cover the sine wave regions. Assert SNR > 20 dB.
    - `test_snr_noisy_signal` — loud white noise (0.5 amplitude) + faint sine (0.01). Assert SNR < 0 dB.
    - `test_snr_all_speech` — entire audio marked as speech → returns `NEG_INFINITY`.
    - `test_snr_all_silence` — no speech segments → returns `NEG_INFINITY`.
    - `test_snr_simple_fallback` — `estimate_snr_simple()` on mixed signal; assert reasonable value.
    - `test_snr_db_conversion` — signal_power=1.0, noise_power=0.01 → 20.0 dB. signal_power=0.01, noise_power=1.0 → -20.0 dB.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-audio` — 6 new SNR tests pass (in addition to existing 9 from Phase 01)

### Task 5: preprocess-worker — compute and store SNR per segment
- **WHERE**: `services/preprocess-worker/src/handler.rs` (extend)
- **HOW**:
  - After VAD segments are detected and segment WAVs are written (existing Phase 03 logic), add SNR computation:
    1. Read full preprocessed audio samples (after normalization) from `AudioData`.
    2. For each VAD-detected segment: call `sap_audio::snr::estimate_snr(&audio_samples, &[segment], sample_rate)`.
    3. Store in job hash: `segment:{n}:snr = <f64>` (dB value).
  - Also: emit preprocessed full-audio WAV to shared volume (`preprocessed.wav`) for diarization worker consumption (Phase 03 may or may not have done this — ensure it exists).
  - Store aggregate SNR stats: `overall_snr_min`, `overall_snr_max`, `overall_snr_avg` in job hash for observability.
  - **Tests**: extend existing preprocess-worker tests — after VAD, assert SNR values stored per segment with reasonable values for synthetic speech-like audio.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p preprocess-worker` — SNR stored in job hash; `cargo test -p sap-audio` — SNR estimation correct

### Task 6: align-merge-worker — real timestamp-based merge logic
- **WHERE**: `services/align-merge-worker/src/merge.rs`, `services/align-merge-worker/src/handler.rs`
- **HOW** (TDD — write failing merge tests first):
  - `merge.rs` — `fn merge(diarization_turns: &[DiarizationTurn], segment_transcripts: &[SegmentTranscriptData]) -> Vec<Segment>`:
    1. **Input**: `DiarizationTurn { start, end, speaker }` from diarization result. `SegmentTranscriptData { segment_id, text, tokens: Vec<Token>, language, avg_confidence }` from transcription result.
    2. **Algorithm**:
       a. Sort diarization turns by `start` time.
       b. For each diarization turn `(turn_start, turn_end, speaker_label)`:
          i. Collect all tokens from all segment transcripts whose timestamps fall within `[turn_start, turn_end]`.
          ii. If no tokens: skip this turn (empty segment — log debug).
          iii. Concatenate token texts (space-separated) to form segment text.
          iv. Compute average confidence from those tokens.
          v. Detect language: majority vote from token source segments that overlap this turn.
          vi. Build `Segment { start: turn_start, end: turn_end, speaker: SpeakerCluster { cluster_id: speaker_label, label: None, confidence: None }, language, text, confidence, escalated: false, agreement_score: None, flagged_for_review: false, hypotheses: None }`.
    3. **Edge cases handled**:
       - **Overlapping turns**: assign each token to the earliest-matching diarization turn that contains it. If a token's timestamp falls in multiple turns (overlap zone), assign to the turn with the smallest `start` time.
       - **Token crossing turn boundary**: a token has `start` in turn A, `end` in turn B. Assign to the turn containing the MAJORITY of the token's duration: `midpoint = (token.start + token.end) / 2.0`; assign to turn containing `midpoint`.
       - **Single-word tokens**: timestamps may not be available from vLLM (all zeros). In this case, evenly distribute tokens across diarization turns proportionally to turn duration. If only one turn, all tokens go to that turn.
       - **Gap between turns**: silence between turns produces no tokens — correct behavior, those gaps become inter-segment silence.
    4. **Return**: `Vec<Segment>`, sorted by `start` time ascending.
  - `handler.rs` — extend Phase 03 handler:
    1. Consume `q:align-merge`.
    2. Read `diarization_result` and `transcription_result` from job hash.
    3. Call `merge::merge()`.
    4. For each resulting Segment, store in job hash:
       - `segment:{idx}:start`, `segment:{idx}:end`, `segment:{idx}:speaker`, `segment:{idx}:text`, `segment:{idx}:language`, `segment:{idx}:confidence`, `segment:{idx}:escalated=false`, `segment:{idx}:agreement_score=null`, `segment:{idx}:flagged_for_review=false`, `segment:{idx}:hypotheses=null`.
    5. Store merged segment count: `merged_segment_count = N`.
    6. Enqueue `q:escalate-reconcile` with `EscalateReconcileMessage { job_id, escalation_width }` (extract width from job request).
    7. ACK after enqueue.
  - **Tests** (merge.rs unit tests):
    - `test_merge_single_turn_single_segment` — one diarization turn covering full audio, one transcript segment → single Segment with all tokens.
    - `test_merge_multi_turn_multi_segment` — three speakers with distinct time ranges, three transcript segments matching → three Segments with correct speaker assignments.
    - `test_merge_overlapping_turns` — two turns overlap in time; assert tokens assigned to earliest-matching turn.
    - `test_merge_token_crossing_boundary` — token at [0.9, 1.1], turn A [0, 1.0], turn B [1.0, 2.0] → assigned to turn B (midpoint 1.0 falls in B).
    - `test_merge_empty_turn` — diarization turn with no matching tokens → skipped, not present in output.
    - `test_merge_zero_timestamps` — all tokens have start=0, end=0 (vLLM mode); one turn → all tokens assigned to that turn.
    - `test_merge_zero_timestamps_multi_turn` — all tokens zero, three turns → tokens distributed proportionally.
    - `test_merge_confidence_average` — tokens with confidences [0.9, 0.8, 0.7] → segment confidence = 0.8.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p align-merge-worker` — 8 merge tests + handler integration test pass

### Task 7: escalate-reconcile-worker — escalation gate + confidence-select (width=1)
- **WHERE**: `services/escalate-reconcile-worker/src/gate.rs`, `services/escalate-reconcile-worker/src/reconcile.rs`, `services/escalate-reconcile-worker/src/handler.rs`, `services/escalate-reconcile-worker/src/config.rs`
- **HOW** (TDD — write gate tests first, then reconcile tests, then handler):

  **7a: `gate.rs` — Escalation Gate Logic**
  ```rust
  /// Determines whether a segment should be escalated to a secondary model.
  ///
  /// Escalation triggers when EITHER:
  /// - Average token confidence falls below `escalation_threshold`
  /// - SNR falls below `snr_threshold` (noisy audio → unreliable primary transcription)
  pub fn should_escalate(
      avg_confidence: f64,
      snr: f64,
      escalation_threshold: f64,
      snr_threshold: f64,
  ) -> bool {
      avg_confidence < escalation_threshold || snr < snr_threshold
  }
  ```
  - Default constants:
    - `DEFAULT_ESCALATION_THRESHOLD: f64 = 0.8` (conservative: escalate anything below 80% confidence)
    - `DEFAULT_SNR_THRESHOLD_DB: f64 = 10.0` (escalate when SNR below 10dB — noisy audio)
  - Both thresholds overridable per-request via `escalation_threshold` field from `TranscriptionRequest` (if present) and `snr_threshold` query parameter.
  - Escalation operates **PER SEGMENT**, not per file — a single job can have some segments escalated and others not.
  - **Tests** (gate.rs unit tests):
    - `test_escalate_low_confidence` — confidence=0.5, threshold=0.8, snr=20.0 → escalate (true).
    - `test_no_escalate_high_confidence` — confidence=0.9, threshold=0.8, snr=20.0 → no escalate (false).
    - `test_escalate_low_snr` — confidence=0.9, threshold=0.8, snr=5.0, snr_threshold=10.0 → escalate (true).
    - `test_no_escalate_high_snr` — confidence=0.9, threshold=0.8, snr=20.0, snr_threshold=10.0 → no escalate (false).
    - `test_escalate_both_bad` — confidence=0.5, snr=5.0 → escalate (true).
    - `test_boundary_confidence_exact` — confidence=0.8, threshold=0.8 → no escalate (strict less-than).
    - `test_boundary_snr_exact` — snr=10.0, snr_threshold=10.0 → no escalate (strict less-than).
    - `test_negative_infinity_snr` — snr=NEG_INFINITY (all-speech or all-silence) → NO escalate (SNR meaningless, don't penalize). Special case.

  **7b: `reconcile.rs` — Confidence-Select Reconciliation (width=1)**
  ```rust
  /// width=1 reconciliation: pick the higher-confidence hypothesis.
  ///
  /// Compares average confidence between primary and secondary transcriptions.
  /// Returns the Segment updated with the winning hypothesis text and metadata.
  pub fn reconcile_confidence_select(
      primary: &Segment,
      secondary: &SecondaryTranscriptResult,
  ) -> Segment
  ```
  - Logic:
    1. Build `Hypothesis` for primary: `{ model: "asr-primary", text: primary.text.clone(), confidence: primary.confidence }`.
    2. Build `Hypothesis` for secondary: `{ model: "asr-secondary", text: secondary.text.clone(), confidence: secondary.confidence }`.
    3. Set `segment.hypotheses = Some(vec![primary_hypothesis, secondary_hypothesis])`.
    4. Set `segment.escalated = true`.
    5. Compare `primary.confidence` vs `secondary.confidence`:
       - If `secondary.confidence > primary.confidence`: use secondary text, confidence.
       - Otherwise: keep primary text, confidence (primary wins ties).
    6. No alignment needed for width=1 — simple comparison.
  - **Tests** (reconcile.rs unit tests):
    - `test_primary_wins` — primary confidence 0.9, secondary 0.7 → segment text unchanged, hypotheses populated.
    - `test_secondary_wins` — primary 0.6, secondary 0.85 → segment text = secondary text, confidence = 0.85.
    - `test_tie_primary_wins` — both 0.8 → primary text retained.
    - `test_hypotheses_populated` — both hypotheses present in segment after reconciliation.
    - `test_escalated_flag_set` — segment.escalated = true after reconciliation.

  **7c: `handler.rs` — Escalate-Reconcile Pipeline**
  ```rust
  pub async fn process(
      msg: EscalateReconcileMessage,
      asr_secondary: &dyn AsrSecondaryClient,
      redis: &mut JobState,
  ) -> Result<()>
  ```
  1. Consume `q:escalate-reconcile`.
  2. Read escalation parameters from job hash (stored at job creation):
     - `escalation_threshold`: from request or default `0.8`.
     - `snr_threshold`: from request or default `10.0`.
     - `escalation_width`: from `EscalateReconcileMessage.escalation_width`.
  3. Read merged segments from job hash (stored by align-merge-worker).
  4. Read SNR values per segment from job hash (stored by preprocess-worker).
  5. **If `escalation_width == 0`**: passthrough — set `escalated: false`, `hypotheses: null`, `agreement_score: null`, `flagged_for_review: false` on all segments. Enqueue `q:speaker-label`. Return.
  6. For each segment:
     a. Get `avg_confidence` (from `segment:{n}:avg_confidence` or compute from `segment:{n}:confidence`).
     b. Get `snr` (from `segment:{n}:snr`).
     c. Call `gate::should_escalate(avg_confidence, snr, escalation_threshold, snr_threshold)`.
     d. **Not escalated**:
        - `segment.escalated = false`
        - `segment.agreement_score = null`
        - `segment.flagged_for_review = false`
        - `segment.hypotheses = null`
     e. **Escalated** (`width=1` path):
        i. Read segment audio from shared volume: `{shared_volume_path}/{job_id}/segments/seg_{n}.wav`.
        ii. Get language hint: use `segment:{n}:language` from primary transcription.
        iii. Call `asr_secondary.transcribe_segment(&audio_bytes, &language)` → `SecondaryTranscriptResult`.
        iv. If asr-secondary call fails: log warning, set `segment.escalation_failed = true` (add field to Segment), keep primary result, `segment.escalated = true`, `segment.hypotheses = vec![primary_only_hypothesis]`.
        v. If success: call `reconcile::reconcile_confidence_select(&segment, &secondary_result)`.
        vi. The `Segment` struct needs a new field: `escalation_failed: bool` (default `false`). Add to `sap-core::types::Segment`.
  7. Store all updated segments back to job hash.
  8. Enqueue `q:speaker-label` with `SpeakerLabelMessage { job_id, speaker_source: None }`.
  9. ACK after enqueue.
  - **Tests** (handler integration with wiremock):
    - `test_width_zero_passthrough` — width=0; all segments have escalated=false, hypotheses=null.
    - `test_width_one_all_escalate` — low threshold (0.99), all segments escalate; wiremock asr-secondary returns unique text per segment; assert all segments escalated, hypotheses populated.
    - `test_width_one_none_escalate` — high threshold (0.01), no segments escalate; all have escalated=false.
    - `test_width_one_partial_escalate` — some segments above threshold, some below; assert only low-confidence segments escalated.
    - `test_width_one_snr_escalate` — confidence OK but SNR below threshold; assert segment escalated.
    - `test_secondary_unavailable` — wiremock returns 503; assert escalation_failed=true, primary result kept, segment.escalated=true.
    - `test_language_hint_passed` — verify `X-Language` header sent to wiremock matches segment language from primary.
    - `test_confidence_select_secondary_wins` — primary confidence 0.5, secondary 0.9; assert segment.text = secondary text.

  **7d: `config.rs`**
  - `EscalateReconcileConfig { asr_secondary_url: String, default_escalation_threshold: f64 (0.8), default_snr_threshold: f64 (10.0), retry_max: u32 (3) }`.
- **Category**: `ultrabrain` | **Skills**: [`programming`]
- **Verify**: `cargo test -p escalate-reconcile-worker` — 8 gate tests + 5 reconcile tests + 8 handler tests = 21 tests pass

### Task 8: sap-core — add `escalation_failed` to Segment
- **WHERE**: `crates/sap-core/src/types.rs`
- **HOW**:
  - Add field to `Segment` struct:
    ```rust
    pub struct Segment {
        pub start: f64,
        pub end: f64,
        pub speaker: SpeakerCluster,
        pub language: String,
        pub text: String,
        pub confidence: f64,
        pub escalated: bool,
        pub escalation_failed: bool,  // NEW: true if secondary model was unavailable during escalation
        pub agreement_score: Option<f64>,
        pub flagged_for_review: bool,
        pub hypotheses: Option<Vec<Hypothesis>>,
    }
    ```
  - Ensure `escalation_failed` defaults to `false` in serde deserialization (use `#[serde(default)]`).
  - Update serde round-trip tests to include new field (both true and false cases).
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core` — existing + updated tests pass

### Task 9: E2E escalation validation test
- **WHERE**: `tests/e2e/escalation.rs` (workspace-level integration test)
- **HOW** (TDD — RED first):
  - Test scenarios:

  **Scenario A: width=1, low threshold (force escalation on everything)**
  1. Submit job with `escalation_width=1`, `escalation_threshold=0.99`, `snr_threshold=120.0`.
  2. Mock asr-secondary via wiremock (or test-only endpoint) returning secondary hypotheses.
  3. Assert:
     - Most/all segments have `escalated: true`.
     - Escalated segments have `hypotheses` populated with 2 entries (primary + secondary).
     - Non-null `hypotheses` on all escalated segments.
     - Response matches PRD §7 shape with all required fields.

  **Scenario B: width=1, high threshold (escalate nothing)**
  1. Submit job with `escalation_width=1`, `escalation_threshold=0.01`, `snr_threshold=-20.0`.
  2. Assert:
     - All segments have `escalated: false`.
     - All segments have `hypotheses: null`.
     - No calls to asr-secondary made.

  **Scenario C: width=0 (no escalation at all)**
  1. Submit job with `escalation_width=0`.
  2. Assert:
     - All segments have `escalated: false`.
     - All segments have `hypotheses: null`.
     - Pipeline completes successfully (all stages traversed).
     - Response shape valid.

  **Scenario D: width=1, mixed (some segments escalate, some don't)**
  1. Use audio with both clean and noisy sections (synthetic fixture).
  2. Mock asr-primary to return low confidence on noisy segments, high on clean.
  3. Assert:
     - Clean segments: `escalated: false`.
     - Noisy segments: `escalated: true`.
     - Count matches expected.

  **Scenario E: secondary unavailable during escalation**
  1. Submit with `escalation_width=1`, `escalation_threshold=0.99`.
  2. Mock asr-secondary to return 503.
  3. Assert:
     - All segments escalated (threshold forces it).
     - All segments have `escalation_failed: true`.
     - Primary text preserved on all segments.
     - Job completes (not failed).

  **Scenario F: request timeout → 202, then GET result**
  1. Submit job with `max_http_wait_seconds=0` (immediate 202).
  2. Assert `GET /v1/transcriptions/{job_id}` returns 202 while processing.
  3. Poll until 200 with result.
  4. Verify escalated segments present in polled result.

  **Scenario G: response shape validation**
  1. Submit any valid job.
  2. Parse JSON response.
  3. Assert all fields from PRD §7 present:
     ```json
     {
       "job_id": "<uuid>",
       "segments": [{
         "start": <f64>,
         "end": <f64>,
         "speaker": { "cluster_id": "<str>", "label": null, "confidence": null },
         "language": "<str>",
         "text": "<str>",
         "confidence": <f64>,
         "escalated": <bool>,
         "escalation_failed": <bool>,
         "agreement_score": null,
         "flagged_for_review": false,
         "hypotheses": null | [{ "model": "<str>", "text": "<str>", "confidence": <f64> }]
       }],
       "dominant_language": "<str>",
       "duration_seconds": <f64>,
       "completed_at": "<ISO 8601>"
     }
     ```

- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test escalation` passes all 7 scenario assertions

---

## Acceptance Criteria

- [ ] `VllmAsrClient` parses vLLM chat/completions response with logprobs correctly; converts logprobs to linear confidence
- [ ] `transcribe-worker` calls real asr-primary per segment, stores per-segment confidence and language in job hash
- [ ] `diarize-worker` calls real diarization service on full audio, detects correct speaker count
- [ ] `sap-audio::snr::estimate_snr` correctly computes SNR in dB from signal/noise regions
- [ ] `preprocess-worker` computes and stores SNR per segment after VAD
- [ ] `align-merge-worker` correctly merges timestamp-aligned tokens across diarization turns; handles edge cases (overlaps, boundary-crossing tokens, zero timestamps)
- [ ] Escalation gate (`should_escalate`) correctly identifies low-confidence segments (below threshold) and low-SNR segments (below SNR threshold)
- [ ] width=1 reconciliation: `reconcile_confidence_select` picks higher-confidence hypothesis; sets `escalated: true`, populates `hypotheses`
- [ ] Language hint from primary fed correctly to asr-secondary calls via `X-Language` header
- [ ] Escalated segments have `escalated: true`, `hypotheses` populated with primary + secondary hypotheses
- [ ] Non-escalated segments have `escalated: false`, `hypotheses: null`
- [ ] `escalation_failed: true` set when asr-secondary unavailable; primary result preserved
- [ ] width=0 path still works (passthrough from Phase 03)
- [ ] Response shape matches PRD §7 contract exactly (all fields present, correct types)
- [ ] Error handling: model service unavailable → retry 3x, then fail gracefully with error logged and job status set
- [ ] E2E escalation test passes all 7 scenarios (A–G)
- [ ] All existing Phase 03 tests still pass (no regression on passthrough pipeline)

---

## Commit Strategy

Branch: `phase-05-escalation`

Atomic commits (in dependency order):

1. `feat(model): implement VllmAsrClient with logprobs parsing`
   - `crates/sap-model/src/asr_primary.rs`: VllmAsrClient struct, transcribe() with retry, logprob→confidence conversion
   - Tests: 5 wiremock tests (success, keyterms, 500 error, retry, logprob math)

2. `feat(transcribe): wire real asr-primary with per-segment confidence`
   - `services/transcribe-worker/src/handler.rs`: real VllmAsrClient call per segment
   - `services/transcribe-worker/src/config.rs`: asr-primary URL config
   - Tests: 7 handler tests (single segment, multi segment, confidence, partial failure, all failure, fan-in, language detection)

3. `feat(diarize): wire real diarization service with num_speakers hint`
   - `services/diarize-worker/src/handler.rs`: real DiarizationClient call
   - `services/diarize-worker/src/config.rs`: diarization URL config
   - Tests: 5 handler tests

4. `feat(audio): add SNR estimation to sap-audio`
   - `crates/sap-audio/src/snr.rs`: estimate_snr, estimate_snr_simple
   - `crates/sap-audio/src/lib.rs`: add snr module
   - Tests: 6 SNR unit tests

5. `feat(preprocess): compute and store SNR per segment`
   - `services/preprocess-worker/src/handler.rs`: add SNR computation after VAD
   - Tests: extend existing tests

6. `feat(align-merge): implement timestamp-based alignment merge`
   - `services/align-merge-worker/src/merge.rs`: real merge algorithm with edge case handling
   - `services/align-merge-worker/src/handler.rs`: wire real merge
   - Tests: 8 merge unit tests + handler integration

7. `feat(escalate): add escalation gate with dual-threshold logic`
   - `services/escalate-reconcile-worker/src/gate.rs`: should_escalate function
   - `services/escalate-reconcile-worker/src/config.rs`: escalation config
   - Tests: 8 gate unit tests

8. `feat(escalate): add confidence-select reconciliation for width=1`
   - `services/escalate-reconcile-worker/src/reconcile.rs`: reconcile_confidence_select
   - `services/escalate-reconcile-worker/src/handler.rs`: full escalation pipeline (width=0 + width=1 paths)
   - `crates/sap-core/src/types.rs`: add escalation_failed field to Segment
   - Tests: 5 reconcile tests + 8 handler integration tests + updated sap-core tests

9. `test(e2e): add escalation validation test with all width/confidence combinations`
   - `tests/e2e/escalation.rs`: 7 scenarios (A–G)
   - All assertions pass
