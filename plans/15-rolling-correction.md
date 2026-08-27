# Phase 15: Rolling Correction Pass for Live Transcription

**Goal**: Build live-correction-worker that periodically re-decodes completed turns with asr-primary (higher accuracy Qwen3-ASR) and streams correction spans to the client over the existing WebSocket. Opt-in per session via `rolling_correction` config.

**Dependencies**: Phase 13 (turn detection, turn_end events, stored turn text in Redis), Phase 02 (asr-primary model service).

**Estimated time**: 4-6 hours

---

## Architecture Flow (this phase)

```
live-gateway (Phase 13 session):
    → stream audio → live ASR produces fast partial/final + turn_end events
    → publish turn_end to Redis: session:{id}:turns
    → store fast-tier turn text in Redis per turn

live-correction-worker (THIS PHASE):
    → subscribe to session:{id}:turns (per active correction-enabled session)
    → per session: maintain trigger state (window_lifetime or turn_count)
    →
    ├── NOT triggered yet: accumulate turns, update state in Redis
    │
    └── TRIGGERED (cumulative duration ≥ window OR turn count reached):
        │
        ├── 1. Determine correction window [start_ts, end_ts] from accumulated turns
        │
        ├── 2. Extract audio segment from /data/audio/live/{session_id}/recording.raw
        │       byte_offset = timestamp × sample_rate × bytes_per_sample
        │
        ├── 3. Call asr-primary (VllmAsrClient /v1/chat/completions) with extracted audio
        │       → accurate transcript with word-level timestamps
        │       timeout: 5s for ~30s window; if unavailable → skip, retry next window
        │
        ├── 4. Diff fast-tier text vs accurate text via edit-distance alignment
        │       reuse sap-core::rover alignment, comparing TWO hypotheses
        │       → Vec<CorrectionSpan> { from_word_ts, to_word_ts, text }
        │
        └── 5. Publish correction to Redis: session:{id}:corrections
                → live-gateway relays as WebSocket event { type: "correction", spans: [...] }
                → client applies spans to replace/insert/delete at referenced word positions
```

**Turn-boundary snapping invariant**: Both trigger modes are turn-boundary-snapped. Never cut mid-turn. If a single turn exceeds the window lifetime, wait for its `turn_end` however long it takes (per PRD §14 resolved design note).

> **Mutual exclusivity with progressive delivery (addendum §3).** `rolling_correction` and
> `progressive_offline_quality` are mutually exclusive at session creation (validated in
> Phase 12 / Phase 25) — one targets lighter `asr-primary`-only correction, the other full
> replacement of the same segments by the async pipeline. They must never both be enabled.
>
> **Relationship to progressive-delivery `correction` events (addendum §4).** This phase's
> corrections are pure `asr-primary` re-decodes — they carry *no* diarization. Phase 25's
> progressive-delivery mode reuses this phase's `correction` event type and stable per-word
> references, but its events *may* carry provisional, turn-only-context diarization that the
> whole-session pass silently supersedes. The event schema this phase defines is the shared
> contract both modes emit; the client contract below is unchanged.

---

## Task Dependency Graph

```
T1 (trigger logic — window_lifetime + turn_count modes)
 │
 ├──> T2 (audio extraction from shared volume recording)
 │
 ├──> T3 (asr-primary re-transcription via VllmAsrClient)
 │
 ├──> T4 (fast-vs-accurate text diffing via edit-distance alignment)
 │
 ├──> T5 (correction event publishing via Redis pub/sub + WebSocket relay)
 │       depends on T1 (need trigger to fire) + T4 (need spans to publish)
 │
 └──> T6 (E2E rolling correction test)
         depends on T1-T5 all done
```

T1, T2, T3 are parallelizable. T4 can start in parallel but needs T3's accurate text to diff. T5 depends on T1 + T4. T6 is the final gate.

---

## Detailed Tasks

### Task 1: Correction trigger logic — two modes

- **WHERE**: `services/live-correction-worker/src/trigger.rs` (NEW), `services/live-correction-worker/src/main.rs` (NEW)
- **HOW** (TDD):
  - Create `live-correction-worker` crate: `services/live-correction-worker/Cargo.toml`, `src/main.rs`, `src/lib.rs`, `src/trigger.rs`, `src/config.rs`.
  - `config.rs`:
    ```rust
    pub struct CorrectionWorkerConfig {
        /// Redis connection URL
        pub redis_url: String,
        /// Default window lifetime in seconds (used when session config is absent)
        pub default_window_lifetime_seconds: f64,
        /// Default turn count (used when session config is absent)
        pub default_turn_count: u32,
        /// Path to shared audio volume
        pub audio_volume_path: String,
        /// asr-primary base URL
        pub asr_primary_url: String,
    }
    ```
  - **Session config** (from Phase 12 session creation):
    ```rust
    pub struct RollingCorrectionConfig {
        pub enabled: bool,
        pub mode: CorrectionMode,
    }

    pub enum CorrectionMode {
        WindowLifetime { window_lifetime_seconds: f64 },
        TurnCount { turn_count: u32 },
    }
    ```
  - Modes are mutually exclusive. Validated at session creation in Phase 12. Worker reads the config from Redis per session.
  - `trigger.rs` — `CorrectionTrigger` struct:
    ```rust
    pub struct CorrectionTrigger {
        session_id: String,
        mode: CorrectionMode,
        /// Accumulated turn duration (seconds) — window_lifetime mode
        accumulated_duration: f64,
        /// Accumulated turn count — turn_count mode
        accumulated_turns: u32,
        /// Redis key prefix for trigger state
        state_key: String,
    }
    ```
  - `CorrectionTrigger` methods:
    - `async fn new(redis: &RedisClient, session_id: &str) -> Result<Self>` — reads mode from Redis session config, restores accumulator state from `correction:{session_id}:trigger`.
    - `async fn on_turn_end(&mut self, turn_duration: f64, redis: &RedisClient) -> Result<Option<CorrectionWindow>>`:
      1. In `window_lifetime` mode:
         a. Add `turn_duration` to `accumulated_duration`.
         b. If `accumulated_duration >= window_lifetime_seconds`: reset accumulator to 0.0, return `Some(CorrectionWindow { start_ts, end_ts })`.
         c. Else: return `None`.
      2. In `turn_count` mode:
         a. Increment `accumulated_turns` by 1.
         b. If `accumulated_turns >= turn_count`: reset accumulator to 0, return `Some(CorrectionWindow)`.
         c. Else: return `None`.
      3. After each turn: persist accumulator state to Redis `correction:{session_id}:trigger`.
  - `CorrectionWindow`: `{ session_id: String, start_ts: f64, end_ts: f64, turn_ids: Vec<String> }` — the time range and turn IDs encompassed by this correction.
  - Turn-boundary snapping: the trigger fires ONLY on `turn_end`. If a single turn's duration exceeds the window lifetime, the `on_turn_end` check still accumulates it fully and fires at that `turn_end`, covering the entire long turn (plus any previous turns). The window is never cut mid-turn.
  - `main.rs`:
    - On startup: create Redis connection pool, read config.
    - Subscribe to Redis pub/sub pattern `session:{id}:turns` via `PSUBSCRIBE session:*:turns`.
    - For each `turn_end` message: parse `session_id`, `turn_duration`, `turn_id`.
    - If session has `rolling_correction.enabled == true`: create or retrieve `CorrectionTrigger`, call `on_turn_end`. If `Some(window)` returned, dispatch correction pipeline (Tasks 2-5).
    - If session has `rolling_correction.enabled == false` or no config: ignore.
  - **Tests**:
    - `test_window_lifetime_triggers_at_correct_duration`: accumulate 3 turns of 5s each with `window_lifetime_seconds=12` → first two turns return `None`, third turn (total 15s ≥ 12s) returns `Some(CorrectionWindow)` covering all 3 turns.
    - `test_window_lifetime_long_single_turn`: single turn of 45s with `window_lifetime_seconds=30` → `on_turn_end` fires with window covering the full 45s turn. Accumulator resets to 0 after.
    - `test_window_lifetime_exact_boundary`: `window_lifetime_seconds=10`, accumulate 10s exactly → triggers at 10.0 (≥).
    - `test_turn_count_triggers_at_correct_count`: `turn_count=3`, accumulate 3 turns → first two return `None`, third returns `Some(CorrectionWindow)`.
    - `test_turn_count_reset_after_trigger`: after trigger, next turn returns `None` (counter reset to 0).
    - `test_state_persistence`: trigger accumulator persists to Redis; worker restart restores correct accumulator values.
    - `test_disabled_session_ignored`: session with `rolling_correction.enabled: false` → `on_turn_end` never called.
    - `test_mutually_exclusive_modes`: session creation rejects both modes set simultaneously (validated in Phase 12, but worker can assert in debug).
- **Category**: `ultrabrain` | Skills: [`programming`]
- **Verify**: `cargo test -p live-correction-worker` — trigger logic for both modes, state persistence, long-turn boundary snapping

### Task 2: Audio window extraction from shared volume

- **WHERE**: `services/live-correction-worker/src/audio_extractor.rs` (NEW)
- **HOW** (TDD):
  - `audio_extractor.rs`:
    ```rust
    /// Extract an audio segment from the session's continuous recording.
    ///
    /// The recording is raw PCM stored at:
    /// {audio_volume_path}/live/{session_id}/recording.raw
    ///
    /// Byte offset calculation:
    ///   byte_offset = timestamp_seconds × sample_rate × bytes_per_sample
    ///   where bytes_per_sample = 2 (16-bit PCM) × channels (1 for mono)
    pub fn extract_audio_window(
        recording_path: &Path,
        start_ts: f64,
        end_ts: f64,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Vec<u8>>
    ```
  - Implementation:
    1. Open `recording.raw` file.
    2. Compute `bytes_per_second = sample_rate as u64 × channels as u64 × 2` (16-bit = 2 bytes).
    3. `start_byte = (start_ts * bytes_per_second as f64) as u64`.
    4. `end_byte = (end_ts * bytes_per_second as f64) as u64`.
    5. `length = end_byte - start_byte`.
    6. Seek to `start_byte`, read `length` bytes into buffer.
    7. Return raw PCM bytes.
  - Edge cases:
    - `start_ts < 0` → clamp to 0.
    - `end_ts` beyond current file length → read to EOF, return available bytes (don't error — recording may still be in progress at the very end).
    - `start_ts >= end_ts` → return empty `Vec<u8>`.
    - File not found → `Err("recording not found for session {id}")`.
    - Read error → `Err` with IO error detail.
  - Sample rate and channel count come from session config stored in Redis at session creation (or default to 16000 Hz / 1 channel mono — the live ASR standard).
  - No sidecar index needed. Straight byte-offset math works for raw PCM with known sample rate.
  - Helper: `fn build_recording_path(base_path: &Path, session_id: &str) -> PathBuf` — returns `{base_path}/live/{session_id}/recording.raw`.
  - **Tests**:
    - `test_extract_full_window`: write 5s of known PCM data (e.g., sine wave) at 16000 Hz mono → extract from 1.0s to 3.0s → verify correct byte range (32000 bytes at offset 32000).
    - `test_extract_from_start`: extract from 0.0s → correct bytes from beginning.
    - `test_extract_to_end_clamp`: request end_ts beyond file → returns available bytes, no error.
    - `test_extract_zero_length`: start_ts == end_ts → empty Vec.
    - `test_extract_negative_start_clamp`: start_ts = -1.0 → clamped to 0.0.
    - `test_extract_file_not_found`: recording doesn't exist for session → appropriate error.
    - `test_byte_offset_calculation`: verify math: 16000 Hz × 1 channel × 2 bytes = 32000 bytes/sec. 1.5s → offset 48000.
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p live-correction-worker` — audio extraction from recording

### Task 3: High-accuracy re-transcription via asr-primary

- **WHERE**: `services/live-correction-worker/src/corrector.rs` (NEW)
- **HOW** (TDD):
  - `corrector.rs`:
    ```rust
    use sap_model::VllmAsrClient;
    use sap_core::types::Token;

    pub struct CorrectionResult {
        pub text: String,
        pub tokens: Vec<Token>,
        pub language: String,
        pub confidence: f64,
    }

    /// Re-transcribe an audio window using asr-primary (Qwen3-ASR via vLLM).
    ///
    /// This is a regular HTTP call to the same service used by the async pipeline.
    /// Not streaming — we need the complete accurate result for diffing.
    ///
    /// Timeout: 5 seconds for a ~30s audio window.
    /// If asr-primary is unavailable, returns Err — caller skips this window
    /// and retries the next.
    pub async fn retranscribe_window(
        client: &VllmAsrClient,
        audio_bytes: &[u8],
        language_hint: &str,
        timeout: Duration,
    ) -> Result<CorrectionResult>
    ```
  - Implementation:
    1. `VllmAsrClient` is the same client from Phase 05 (`crates/sap-model/src/asr_primary.rs`).
    2. Call `client.transcribe(audio_bytes, None)` with keyterms=[] (no keyterms needed for correction — this is pure re-transcription of existing speech).
    3. The vLLM endpoint (`/v1/chat/completions`) returns `PrimaryTranscriptResult { text, tokens, language, confidence }`.
    4. Wrap call in `tokio::time::timeout(timeout, ...)`. If timeout expires: return `Err("asr-primary correction timed out after {timeout:?}")`.
    5. Map `PrimaryTranscriptResult` to `CorrectionResult`.
  - Error handling:
    - `VllmAsrClient` already has retry logic (Phase 05: 3 retries with exponential backoff). Correction worker uses the same retry policy.
    - On failure after all retries: log warning with session_id + window range. Return `Err`. DO NOT retry the correction window — the client moves on.
    - On timeout: log warning. Return `Err`. Next correction window will be attempted fresh.
    - asr-primary unavailable does NOT affect the live session. Wait for next window.
  - **Why asr-primary for correction?** The same Qwen3-ASR model, but called with non-streaming mode and full audio context (entire correction window, not incremental chunks), produces higher-accuracy output than the incremental live ASR. Word-level timestamps from the non-streaming decode are more reliable.
  - **Tests** (with wiremock):
    - `test_retranscribe_success`: wiremock returns valid chat/completions JSON → Ok(CorrectionResult) with text, tokens, confidence.
    - `test_retranscribe_timeout`: wiremock delays beyond 5s timeout → Err with "timed out".
    - `test_retranscribe_server_error`: wiremock returns 503 → Err (after retries exhausted).
    - `test_retranscribe_empty_audio`: wiremock returns empty text+tokens → Ok with empty result.
    - `test_retranscribe_language_in_result`: verify language field propagated from vLLM response.
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p live-correction-worker` — wiremock asr-primary tests pass

### Task 4: Diffing — compare fast text vs accurate text

- **WHERE**: `services/live-correction-worker/src/differ.rs` (NEW)
- **HOW** (TDD):
  - Reuse edit-distance alignment from `crates/sap-core/src/rover.rs` (Phase 06). The rover module implements NIST SCTK ROVER-style pairwise Levenshtein alignment via `levenshtein_align`.
  - This task compares TWO hypotheses (fast + accurate) instead of three. The underlying alignment algorithm is the same.
  - `differ.rs`:
    ```rust
    use sap_core::rover;

    /// A single correction span to apply to the client's transcript.
    ///
    /// word_ts values reference the word_refs emitted in partial/final
    /// events during live transcription (Phase 13). The client uses these
    /// to locate the text that needs correction.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    pub struct CorrectionSpan {
        /// The word reference timestamp of the first affected word.
        /// This is the same word_ref emitted by the live ASR.
        pub from_word_ts: f64,
        /// The word reference timestamp of the last affected word.
        pub to_word_ts: f64,
        /// The corrected text for this span.
        /// Replace: new text replaces words in [from_word_ts, to_word_ts].
        /// Insert: new text inserted between to_word_ts and next word (from_word_ts == to_word_ts).
        /// Delete: text is empty string, words in [from_word_ts, to_word_ts] removed.
        pub text: String,
        /// Type of correction for client-side rendering hints.
        pub kind: CorrectionKind,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    #[serde(rename_all = "snake_case")]
    pub enum CorrectionKind {
        Replace,
        Insert,
        Delete,
    }

    /// Fast-tier word token, as emitted by the live ASR during streaming.
    #[derive(Debug, Clone)]
    pub struct LiveWordToken {
        pub text: String,
        pub word_ts: f64,  // word_ref timestamp from Phase 13 partial/final event
        pub confidence: f64,
    }

    /// Accurate-tier word token, from asr-primary re-transcription.
    #[derive(Debug, Clone)]
    pub struct AccurateWordToken {
        pub text: String,
        pub timestamp: f64,  // word-level timestamp from asr-primary
        pub confidence: f64,
    }

    /// Diff fast-tier word sequence against accurate word sequence.
    ///
    /// Returns correction spans that, when applied to the fast-tier text,
    /// produce the accurate-tier text.
    ///
    /// Algorithm:
    /// 1. Tokenize both texts into word sequences using sap-core::rover tokenizer.
    /// 2. Compute Levenshtein edit-distance alignment between the two sequences.
    /// 3. Walk the alignment ops:
    ///    - Match: skip (no correction needed)
    ///    - Substitution: emit Replace span with accurate word text
    ///    - Insertion: emit Insert span with accurate word text
    ///    - Deletion: emit Delete span with empty text
    /// 4. Coalesce adjacent spans of the same kind into single spans
    ///    to minimize event count.
    pub fn diff_fast_vs_accurate(
        fast_text: &str,
        fast_tokens: &[LiveWordToken],
        accurate_tokens: &[AccurateWordToken],
    ) -> Vec<CorrectionSpan>
    ```
  - Implementation details:
    1. Extract word strings from both token sequences.
    2. Normalize: lowercase, trim whitespace, collapse multiple spaces.
    3. Call `rover::levenshtein_align(&fast_words, &accurate_words)` to get `Vec<AlignmentOp>`.
    4. Walk the ops in order:
       - **Match**(fast_idx, acc_idx): no span emitted. Advance both cursors.
       - **Sub**(fast_idx, acc_idx): emit `Replace` span with `fast_tokens[fast_idx].word_ts` as both `from_word_ts` and `to_word_ts`, and `accurate_tokens[acc_idx].text` as the replacement.
       - **Insert**(acc_idx): emit `Insert` span with `from_word_ts == to_word_ts == last_fast_word_ts` (insert after the last matched word), and `accurate_tokens[acc_idx].text`.
       - **Delete**(fast_idx): emit `Delete` span with `fast_tokens[fast_idx].word_ts` as both `from_word_ts` and `to_word_ts`, and empty `text`.
    5. Coalesce: after building raw spans, merge consecutive spans of the same `kind` by extending `to_word_ts` and concatenating `text` with a space separator.
  - Edge cases:
    - Identical texts → empty `Vec<CorrectionSpan>`.
    - Empty fast text, non-empty accurate → all Insert spans.
    - Non-empty fast text, empty accurate → all Delete spans.
    - Single-word substitution → one Replace span.
  - **Tests**:
    - `test_identical_texts_no_corrections`: fast "hello world" vs accurate "hello world" → empty vec.
    - `test_single_substitution`: fast "helo world" vs accurate "hello world" → one Replace span: { from_word_ts: fast[0].word_ts, to_word_ts: fast[0].word_ts, text: "hello" }.
    - `test_single_insertion`: fast "hello world" vs accurate "hello big world" → one Insert span at position after "hello", before "world".
    - `test_single_deletion`: fast "hello big world" vs accurate "hello world" → one Delete span for "big".
    - `test_multi_word_substitution`: fast "the quick fox" vs accurate "the fast brown fox" → Replace for "quick" + Insert for "brown".
    - `test_coalesce_consecutive_replace`: fast "helo wrld" vs accurate "hello world" → ONE Replace span with { from_word_ts: fast[0], to_word_ts: fast[1], text: "hello world" } (coalesced).
    - `test_coalesce_consecutive_insert`: fast "hello" vs accurate "hello big beautiful world" → ONE Insert span with coalesced text "big beautiful" (coalesced).
    - `test_empty_fast`: fast "" vs accurate "hello" → Insert spans for all accurate words.
    - `test_empty_accurate`: fast "hello world" vs accurate "" → Delete spans for all fast words.
    - `test_unchanged_words_no_spans`: fast "the cat sat" vs accurate "the dog sat" → one Replace for "dog", no spans for "the" or "sat".
- **Category**: `ultrabrain` | Skills: [`programming`]
- **Verify**: `cargo test -p live-correction-worker -- differ` — all 10 diff tests pass; diffing produces correct correction spans with proper word_ts references and coalescing

### Task 5: Correction event publishing

- **WHERE**: `services/live-correction-worker/src/publisher.rs` (NEW), `services/live-gateway/src/event_relay.rs` (extend)
- **HOW** (TDD):
  - `publisher.rs` — correction worker side:
    ```rust
    /// Publish correction spans to Redis pub/sub for relay to WebSocket client.
    ///
    /// Publishes to channel: session:{session_id}:corrections
    /// Message format (JSON):
    /// {
    ///   "session_id": "...",
    ///   "correction_window": { "start_ts": 1.2, "end_ts": 4.5 },
    ///   "spans": [
    ///     { "from_word_ts": 1.3, "to_word_ts": 1.3, "text": "hello", "kind": "replace" },
    ///     { "from_word_ts": 2.5, "to_word_ts": 2.5, "text": "world", "kind": "insert" }
    ///   ]
    /// }
    pub async fn publish_correction(
        redis: &RedisClient,
        session_id: &str,
        window: &CorrectionWindow,
        spans: &[CorrectionSpan],
    ) -> Result<()>
    ```
  - Implementation: `redis.publish(format!("session:{}:corrections", session_id), serde_json::to_string(&correction_event)?)`.
  - This is fire-and-forget from the correction worker's perspective. If publish fails, log warning and continue (don't block the correction pipeline).
  - `event_relay.rs` — live-gateway side (extend Phase 13 gateway):
    - On session startup: if `rolling_correction.enabled`, subscribe to `session:{session_id}:corrections` via Redis pub/sub.
    - On receiving a correction message: parse JSON, validate `session_id` matches active session.
    - Build WebSocket event:
      ```json
      {
        "type": "correction",
        "window": { "start_ts": 1.2, "end_ts": 4.5 },
        "spans": [
          { "from_word_ts": 1.3, "to_word_ts": 1.3, "text": "hello", "kind": "replace" },
          { "from_word_ts": 2.5, "to_word_ts": 2.5, "text": "world", "kind": "insert" }
        ]
      }
      ```
    - Send to the session's WebSocket.
    - If WebSocket is disconnected: drop the correction. Don't queue, don't retry. Corrections are best-effort.
    - On session close: unsubscribe from correction channel.
  - **Client contract** (documented, not implemented):
    - Client receives `correction` event with spans.
    - For each span:
      - `Replace`: remove words between `from_word_ts` and `to_word_ts` inclusive, insert `text` at that position.
      - `Insert`: insert `text` after the word at `to_word_ts` (or before `from_word_ts` if at start).
      - `Delete`: remove words between `from_word_ts` and `to_word_ts` inclusive.
    - Client must have kept word_ref → DOM/text-node mapping from partial/final events.
  - **Tests** (publisher.rs):
    - `test_publish_success`: publish correction → message appears on Redis channel (verified via test subscriber).
    - `test_publish_multiple_spans`: correction with 3 spans → all present in JSON message.
    - `test_publish_empty_spans`: no corrections to publish → message not sent (early return).
  - **Tests** (live-gateway event_relay.rs):
    - `test_relay_correction_to_websocket`: subscribe to correction channel, publish test message → WebSocket client receives `correction` event with correct structure.
    - `test_client_disconnect_drops_correction`: publish correction after client disconnects → no error, correction silently dropped.
    - `test_correction_disabled_session_no_subscription`: session without rolling_correction → no subscription to corrections channel.
    - `test_correction_channel_unsubscribe_on_close`: session closes → Redis subscription removed.
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p live-correction-worker` — pub/sub (2 tests); `cargo test -p live-gateway` — relay to WebSocket (4 tests)

### Task 6: E2E rolling correction test

- **WHERE**: `tests/e2e/live_correction.rs` (NEW)
- **HOW** — 8 scenarios:

  1. **turn_count mode triggers correction**: Create session with `rolling_correction: { enabled: true, mode: "turn_count", turn_count: 3 }`. Stream audio with 3+ turns (simulated turn_end events). After 3rd `turn_end`, verify `correction` event received on WebSocket. Spans reference correct word positions from partial/final events.

  2. **window_lifetime mode triggers correction**: Create session with `rolling_correction: { enabled: true, mode: "window_lifetime", window_lifetime_seconds: 15 }`. Stream ~20s of speech across multiple turns. Verify `correction` event received after cumulative turn duration exceeds 15s and a `turn_end` fires. Window `start_ts`/`end_ts` cover the accumulated turns.

  3. **correction disabled (no events)**: Create session without `rolling_correction` or with `enabled: false`. Stream audio with multiple turns. Verify NO `correction` events received on WebSocket.

  4. **long single turn doesn't cut mid-turn**: Create session with `rolling_correction: { enabled: true, mode: "window_lifetime", window_lifetime_seconds: 10 }`. Stream a single very long turn (30s). Verify no correction fired at 10s. Correction fires at turn_end (30s), window covers the full 30s turn.

  5. **correction spans are correct (replace)**: Mock asr-primary to return text differing from fast ASR by one word. Verify correction span has `kind: "replace"`, correct `from_word_ts`/`to_word_ts`, and correct replacement text.

  6. **correction spans are correct (insert/delete)**: Mock asr-primary to return text with an extra word (insert) and a missing word (delete). Verify both span kinds present with correct positions.

  7. **asr-primary unavailable (graceful skip)**: Stop asr-primary service or mock 503. Stream audio with correction enabled. Verify no correction event, no error on WebSocket, session continues unaffected. Next correction window retried normally.

  8. **multiple correction windows**: Create session with `turn_count=2`. Stream 6 turns. Verify 3 separate `correction` events received (one after turns 2, 4, 6). Each event's spans reference their respective window.

- **Test infrastructure**:
  - Start full docker compose: asr-primary (or wiremock), Redis, live-correction-worker, live-gateway.
  - Generate synthetic audio (sine wave with gaps to simulate speech/non-speech for turn detection).
  - Simulate turn_end events by publishing to `session:{id}:turns` Redis channel.
  - Use wiremock for asr-primary to return controlled accurate transcripts.
  - Connect WebSocket client to live-gateway; collect events.
- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test live_correction` passes all 8 scenarios

---

## Acceptance Criteria

- [ ] **window_lifetime mode**: correction triggered at correct cumulative duration, snapped to turn boundaries. Accumulator persists across worker restarts.
- [ ] **turn_count mode**: correction triggered at correct turn count. Counter resets after trigger.
- [ ] **Turn-boundary snapping**: very long single turns don't trigger mid-turn. Wait for `turn_end` however long it takes.
- [ ] **Audio window extraction**: raw PCM extracted from shared volume recording at correct byte offsets. Edge cases handled (clamping, missing file, empty range).
- [ ] **asr-primary re-transcription**: `VllmAsrClient` call produces higher-accuracy text with word-level timestamps. Timeout handled. Unavailability handled gracefully.
- [ ] **Diffing**: Levenshtein alignment produces correct replace/insert/delete spans. Consecutive spans of same kind coalesced. Identical texts produce empty span list.
- [ ] **Correction spans**: `CorrectionSpan.word_ts` values reference `word_ref` timestamps from Phase 13 partial/final events. Client can map spans to displayed text.
- [ ] **Correction events streamed**: `correction` WebSocket event delivered to client for correction-enabled sessions only.
- [ ] **Correction disabled by default**: no subscription, no events, no worker activity for sessions without `rolling_correction.enabled`.
- [ ] **asr-primary unavailable**: correction skipped gracefully. Warning logged. Session continues. Next window retried.
- [ ] **Mutually exclusive modes**: `window_lifetime` and `turn_count` cannot both be active. Validated at session creation (Phase 12).
- [ ] **Mutually exclusive with progressive delivery**: `rolling_correction.enabled` and `progressive_offline_quality` cannot both be true (addendum §3).
- [ ] **Client disconnect**: correction dropped silently. No retry, no queue, no error.
- [ ] **Fire-and-forget**: correction publishing does not block the worker pipeline. Redis publish failure logged and skipped.
- [ ] **E2E test suite**: all 8 scenarios pass (`cargo test --test live_correction`).

---

## Commit Strategy

Branch: `phase-15-correction`

Atomic commits (order matters — each builds on the prior):

1. `feat(correction-worker): bootstrap live-correction-worker crate with config and trigger logic`
   - `services/live-correction-worker/Cargo.toml` (NEW)
   - `services/live-correction-worker/src/lib.rs` (NEW)
   - `services/live-correction-worker/src/main.rs` (NEW): subscribe to turn events, dispatch trigger
   - `services/live-correction-worker/src/config.rs` (NEW): worker + session correction config
   - `services/live-correction-worker/src/trigger.rs` (NEW): `CorrectionTrigger`, `on_turn_end`, window_lifetime + turn_count modes, Redis state persistence, turn-boundary snapping
   - Tests: 8 trigger unit tests

2. `feat(correction-worker): add audio window extraction from shared volume recording`
   - `services/live-correction-worker/src/audio_extractor.rs` (NEW): `extract_audio_window`, byte-offset math, edge case handling
   - Tests: 7 audio extraction unit tests

3. `feat(correction-worker): add asr-primary re-transcription for high-accuracy decode`
   - `services/live-correction-worker/src/corrector.rs` (NEW): `retranscribe_window` using `VllmAsrClient`, timeout handling, error handling
   - Tests: 5 wiremock-based re-transcription tests

4. `feat(correction-worker): add fast-vs-accurate text diffing with edit-distance alignment`
   - `services/live-correction-worker/src/differ.rs` (NEW): `diff_fast_vs_accurate`, `CorrectionSpan`, `CorrectionKind`, span coalescing
   - Uses `sap-core::rover::levenshtein_align` from Phase 06
   - Tests: 10 diffing unit tests

5. `feat(correction-worker): add correction event publishing via Redis pub/sub`
   - `services/live-correction-worker/src/publisher.rs` (NEW): `publish_correction`, fire-and-forget, per-session channel
   - Tests: 2 publisher unit tests

6. `feat(live-gateway): relay correction events to client WebSocket`
   - `services/live-gateway/src/event_relay.rs` (extend): subscribe to correction channel per session, parse correction JSON, relay `correction` event to WebSocket, handle disconnect + session close
   - Tests: 4 relay integration tests

7. `test(e2e): add rolling correction integration test`
   - `tests/e2e/live_correction.rs` (NEW): 8 E2E scenarios (turn_count, window_lifetime, disabled, long turn, replace, insert/delete, asr-primary unavailable, multiple windows)

---

## Risk Register

| Risk | Likelihood | Impact | Mitigation |
|------|-----------|--------|------------|
| asr-primary latency for correction windows exceeds timeout | Medium | Medium | 5s timeout per window. If exceeded, skip this window and retry next. Accumulated turns are still served via live ASR (best-effort). Missing correction is non-fatal. |
| Raw PCM byte-offset math drifts due to sample rate mismatch between live gateway recording and correction worker config | Low | High | Sample rate stored per session in Redis at creation time. Correction worker reads it. Assert sample rate match on first extraction. |
| Live gateway recording is still being written while correction worker reads from it | Medium | Low | Read to EOF gracefully (Task 2). File position is independent of write position. OS handles concurrent read/write on the same file correctly for raw bytes. |
| Redis pub/sub message loss under load | Low | Medium | Missing a `turn_end` message delays correction by one turn. Correctness is not affected — the next turn_end message will trigger the accumulator check. Missing a `correction` message means one correction is dropped; client sees stale text until next correction. Acceptable for best-effort feature. |
| Single turn holding correction hostage (e.g., 5-minute monologue) | Medium | Medium | Per PRD §14: wait for `turn_end`. If this is unacceptable, session operator can switch to `turn_count` mode or disable correction. Document this tradeoff. |
| vLLM chat/completions endpoint not returning word-level timestamps | Medium | Medium | Qwen3-ASR via vLLM returns tokens with logprobs but not timestamps (Phase 05 established this). For diffing, the asr-primary output's token ORDER is used for alignment, but individual token timestamps are not needed — only the word_ts from the LIVE FAST tier are needed for `CorrectionSpan.from_word_ts` / `to_word_ts`. The accurate transcript provides the correct TEXT; the fast tier provides the POSITIONS. |
| Worker crash loses in-memory accumulator state | Low | Low | Accumulator state is persisted to Redis on every `on_turn_end` call (Task 1). Worker restart restores from Redis. |
| Multiple correction workers processing same session (race condition) | Low | High | Use Redis distributed lock per session: `SETNX correction:{session_id}:lock` with short TTL. Only the worker holding the lock processes a given session's corrections. If lock acquisition fails, another worker is handling it. |
