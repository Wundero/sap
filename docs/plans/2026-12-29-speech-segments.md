# Speech Segments and Per-Utterance Language Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace fixed 30-second ASR windows with speech-aware chunks that carry a language, confidence, and source on every utterance and a time-weighted language summary on the transcript.

**Architecture:** Add language metadata to canonical transcript types, expose a streaming wrapper around the existing earshot VAD, and make `ChunkedTranscriber` stream audio through bounded speech/detection chunks. Each detection chunk is transcribed and saved as an `asr_segment`, then neighbours in the same language are joined into transcription segments up to `window_ms` (default 30s). `ProcessingPipeline` runs diarization first so speaker changes split speech chunks. Post-processing selects the utterance language before the transcript fallback, and API/OpenAPI/SDKs expose the new fields with serde defaults for old stored transcripts.

**Tech Stack:** Rust 2024 workspace (`sap-domain`, `sap-audio`, `sap-processing`, `sap-server`, `sap-store`, `sap-asr-eval`, `sap-candle`), utoipa OpenAPI, TypeScript/Bun SDKs.

**Spec:** GitHub issue #132 (`Wundero/sap`), authoritative body fetched 2026-12-29.

## Global Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/132-speech-segments`, branch `issue/132-speech-segments`.
- No cloud services, no bulk dataset downloads, no edits outside the worktree.
- `unsafe_code = "deny"`, `missing_docs = "warn"`, `unused_crate_dependencies = "warn"`; clippy with `-D warnings` for touched packages.
- Stored transcripts from before this change must deserialize successfully.
- Retries must resume per-segment saved results; old `asr_window` saved results must not be loaded by the new segmentation.
- Recordings over two hours must not retain a second full decoded copy of the audio; keep only bounded streaming buffers plus transcript results.
- Default transcription segment maximum is 30 seconds (`SAP_ASR_WINDOW_MS` / `worker.asr_window_ms`); detection chunks target 3–10 seconds.
- Per-utterance fields: `language: Option<String>`, `language_confidence: Option<f64>`, `language_source: Option<LanguageSource>` (`"detected" | "inherited" | "caller"`).
- Transcript fields: `language: Option<String>` becomes the language spoken for the most time; `languages: Vec<String>` lists every language found.

## Review Focus

- A speaker change inside continuous speech must split a detection chunk without dropping or duplicating samples at the cut.
- A short (<3s) reply between long silences must inherit a neighbouring language instead of publishing a low-confidence guess.
- A recording with only long silences must not call the model or emit bogus utterances.
- A stored transcript missing utterance language fields and `languages` must still load and serialize.
- An old saved `asr_window` stage result must be ignored while new `asr_segment` results resume on retry.

---

### Task 1: Domain language metadata and legacy compatibility

**Files:**
- Modify: `crates/sap-domain/src/transcript.rs`
- Modify: `crates/sap-domain/src/lib.rs`
- Test: inline `crates/sap-domain/src/transcript.rs` tests

**Interfaces:**
- Produces: `pub enum LanguageSource { Detected, Inherited, Caller }` serialized snake_case and exported from `sap_domain`.
- Produces on `Utterance`: `pub language: Option<String>`, `pub language_confidence: Option<f64>`, `pub language_source: Option<LanguageSource>`, all `#[serde(default)]`.
- Produces on `Transcript`: `#[serde(default)] pub languages: Vec<String>`.
- Produces: `impl Transcript { pub fn update_language_summary(&mut self) }`.

- [ ] **Step 1: Write failing tests**
  - `legacy_transcript_without_utterance_language_deserializes`: JSON with one utterance missing language fields and transcript missing `languages` parses with `None` values and empty `languages`.
  - `language_source_round_trips_as_snake_case`: all three variants serialize to `"detected"`, `"inherited"`, `"caller"`.
  - `update_language_summary_picks_language_with_most_spoken_time`: en 1000ms, fr 3000ms, en 500ms -> `language == Some("fr")`, `languages == ["fr", "en"]`; ties preserve first occurrence.
- [ ] **Step 2: Run `cargo test -p sap-domain` and verify the new tests fail to compile.**
- [ ] **Step 3: Implement the enum, fields, export, and summary method.**
- [ ] **Step 4: Run `cargo test -p sap-domain`; expect all pass.**
- [ ] **Step 5: Commit** `feat(domain): add per-utterance language metadata`.

### Task 2: Streaming earshot VAD

**Files:**
- Modify: `crates/sap-audio/src/vad.rs`
- Test: inline `crates/sap-audio/src/vad.rs` tests

**Interfaces:**
- Produces: `pub struct StreamingVadDetector` with `new()`, `push(&mut self, samples: &[f32]) -> Vec<SpeechSegment>`, `finish(self) -> Vec<SpeechSegment>`, `in_speech(&self) -> bool`, `speech_start_seconds(&self) -> Option<f64>`, `processed_seconds(&self) -> f64`.
- `VadDetector::detect_speech` uses the streaming detector so batch and streaming match.

- [ ] **Step 1: Write failing tests**
  - `streaming_vad_matches_batch_detection`: feed a speech+silence+speech signal in small chunks (e.g. 1000 samples) and compare with `detect_speech`.
  - `streaming_vad_exposes_active_speech_start`: while inside speech, `in_speech()` is true and `speech_start_seconds()` is finite; after finish it is false.
- [ ] **Step 2: Run `cargo test -p sap-audio vad` and verify failure.**
- [ ] **Step 3: Implement the frame-state streaming VAD with the existing thresholds (7 speech frames, 13 silence frames, 256-sample frames) and use it from `detect_speech`.**
- [ ] **Step 4: Run `cargo test -p sap-audio`; expect pass.**
- [ ] **Step 5: Commit** `feat(audio): add streaming earshot VAD`.

### Task 3: Speech-aware detection chunks and language assignment

**Files:**
- Modify: `crates/sap-processing/src/lib.rs`
- Test: inline `crates/sap-processing/src/lib.rs` tests

**Interfaces:**
- Produces internal `SpeechSegmenter` streaming chunks with `push(&mut self, samples: &[i16]) -> Vec<DetectionChunk>` and `finish(self) -> Vec<DetectionChunk>`, with speaker boundaries split and bounded buffering.
- Constants: `MIN_DETECTION_CHUNK_MS = 3_000`, `MAX_DETECTION_CHUNK_MS = 10_000`, `MAX_SEGMENT_GAP_MS = 1_000`.
- `ChunkedTranscriber` stage name becomes `asr_segment`; `model_identity` version changes; stage models key includes a SHA-256 hash of speaker boundary splits.
- Produces per-utterance language resolution: caller language wins (`Caller`, confidence `1.0`); otherwise model language is normalized (`Detected`); chunks shorter than the effective detection minimum inherit nearest reliable neighbour (`Inherited`), falling back to their own detected language when no neighbour exists.
- Produces joining of neighbour chunks with the same language, no speaker boundary between, gap <= `MAX_SEGMENT_GAP_MS`, and total span <= `window_ms`; merged utterance combines text, words, timed spans, and preserves absolute recording times.
- Produces transcript `update_language_summary()` call on output.

- [ ] **Step 1: Write failing tests**
  - `chunked_transcriber_switches_language_and_summarizes_by_spoken_time`: a recording with en/fr/en chunks yields utterances tagged `en`/`fr`/`en` with sources, transcript language majority by duration, and `languages` listing both.
  - `chunked_transcriber_single_language_marks_all_utterances_detected`: one language across speech chunks; joined up to max segment, all fields populated.
  - `chunked_transcriber_very_short_reply_inherits_neighbour_language`: long speech en, long silence, short 0.5s reply chunk, long silence; short utterance language en source `Inherited`.
  - `chunked_transcriber_skips_long_silences_and_preserves_times`: long silence start/middle/end, model call count equals speech chunks only, utterance/word times exact.
  - `chunked_transcriber_keeps_contiguous_audio_at_segment_edges`: stub records received PCM lengths/checksums; concatenating chunk PCM reproduces exactly the detected speech slices with no overlap/gap in times.
  - `chunked_transcriber_resumes_from_saved_segments_and_ignores_old_windows`: seed old `asr_window` results (not reused), fail mid-way, retry only missing segment calls; verify new stage key changes with speaker boundaries/model.
  - `segmenter_bounds_buffer_over_long_input`: feed >2h of sparse speech in blocks and assert buffered audio stays bounded and emitted timestamps remain monotonic/non-overlapping.
- [ ] **Step 2: Run targeted tests and verify failure (or compile failure).**
- [ ] **Step 3: Implement `StreamingVadDetector` integration, `SpeechSegmenter`, chunk transcription with `asr_segment` stages, language resolution/inheritance, merging, summary, and warnings/provenance handling.**
- [ ] **Step 4: Run `cargo test -p sap-processing`; expect targeted tests pass (update existing expectations legitimately changed by segmenting).**
- [ ] **Step 5: Commit** `feat(processing): segment speech and tag utterance languages`.

### Task 4: Diarization-first speaker splits and metadata propagation

**Files:**
- Modify: `crates/sap-processing/src/lib.rs` (`Transcriber::transcribe_with_boundaries`, `ProcessingPipeline::process`, `assign_speakers`)
- Test: inline `crates/sap-processing/src/lib.rs` tests and `services/sap/src/worker.rs` stage tests

**Interfaces:**
- Add default-as-forwarding trait method:
  `async fn transcribe_with_boundaries(&self, audio, policy, stages, speaker_boundaries_ms: &[u64]) -> Result<Transcript, TranscribeError>`.
- `ChunkedTranscriber` implements it; `ProcessingPipeline` loads/saves diarization first, computes sorted speaker split points from turn transitions, and calls its inner transcriber with them.
- `assign_speakers` preserves `language`, `language_confidence`, and `language_source` when splitting utterances.

- [ ] **Step 1: Write failing tests**
  - `processing_pipeline_splits_chunks_at_speaker_changes`: stub diarizer returns two speakers with boundary inside continuous speech; stub ASR captures chunk PCM/start times; assert call boundary aligns to turn start and no sample lost/repeated.
  - `assign_speakers_preserves_utterance_language_fields`: utterance split at speaker change keeps language metadata on all parts.
  - Update worker retry tests for diarization-first order; assert retry still resumes saved ASR segments and does not repeat saved diarization.
- [ ] **Step 2: Run tests and verify failure.**
- [ ] **Step 3: Implement the trait method, diarization-first pipeline, boundary derivation, and field copying.**
- [ ] **Step 4: Run `cargo test -p sap-processing` and worker tests if database is available; otherwise `cargo test -p sap-server --lib worker` compile check.**
- [ ] **Step 5: Commit** `feat(processing): split speech segments at speaker changes`.

### Task 5: Utterance-language post-processing

**Files:**
- Modify: `crates/sap-processing/src/postprocess.rs`
- Test: inline `crates/sap-processing/src/postprocess.rs` tests

**Interfaces:**
- `postprocess_with_filler` chooses `utterance.language.as_deref().or(transcript.language.as_deref())` per utterance (legacy fallback remains).

- [ ] **Step 1: Write failing test**
  - `filler_and_postprocess_use_utterance_language_not_transcript_language`: transcript language `fr`, one utterance en with `"um hello"` -> filler removed; another utterance fr with `"euh bonjour"` -> `euh` removed; an utterance with no language falls back to transcript language.
- [ ] **Step 2: Run test and verify failure.**
- [ ] **Step 3: Implement per-utterance language selection and pass it through the shared per-utterance postprocess path.**
- [ ] **Step 4: Run `cargo test -p sap-processing postprocess`; expect pass.**
- [ ] **Step 5: Commit** `fix(processing): post-process with each utterance language`.

### Task 6: Other transcript producers and consumers

**Files:**
- Modify: `crates/sap-processing/src/lib.rs` (Primary/Secondary HTTP clients), `crates/sap-processing/src/rover.rs`, `crates/sap-processing/src/correction.rs`, `crates/sap-candle/src/whisper.rs`, `crates/sap-asr-eval/src/{runner.rs,e2e.rs,capture.rs}`, `services/sap/src/{session.rs,correction.rs,worker.rs}`
- Test: `services/sap/tests/*` and crate unit tests

**Interfaces:**
- Model clients set utterance language/source/confidence and transcript `languages`; ROVER sets consensus language metadata and summary; live session updates utterance language on final events and refreshes summary; correction/session constructors populate new fields.

- [ ] **Step 1: Update compile with new fields and add focused tests for HTTP response language metadata and ROVER language fields.**
- [ ] **Step 2: Run `cargo test -p sap-processing -p sap-candle` and compile `sap-asr-eval`, `sap-server`; fix failures.**
- [ ] **Step 3: Commit** `feat: populate utterance language across transcript producers`.

### Task 7: API/OpenAPI and both SDKs

**Files:**
- Modify: `services/sap/src/openapi.rs`, `packages/sap-server-sdk/openapi/public.json`, generated `api-types.ts`, `zod.ts`, `generated.ts` (via generation scripts)
- Modify: `packages/sap-server-sdk/src/types.ts`
- Modify: `packages/sap-client-sdk/src/transcript.ts`, generated `api-types.ts`, `zod.ts`
- Test: `services/sap/src/openapi.rs` tests, `packages/sap-server-sdk/tests/contract.test.ts`, `packages/sap-client-sdk/tests/transcript.test.ts`

**Interfaces:**
- OpenAPI `LanguageSource` schema (`detected`, `inherited`, `caller`), `TranscriptUtterance` required nullable fields `language`, `language_confidence`, `language_source`, and `Transcript` required `languages` string array.
- Hand-written TS types add optional/nullable fields for compatibility; generated schemas parse old and new transcripts.

- [ ] **Step 1: Write failing assertions**
  - `openapi.rs` asserts required utterance fields and `LanguageSource` enum.
  - SDK tests parse legacy transcript JSON with missing fields and new transcript with language metadata; type-level contract asserts include new fields.
- [ ] **Step 2: Run Rust openapi test and `bun test` before generation and verify failures.**
- [ ] **Step 3: Register schema, regenerate OpenAPI + api-types + zod + generated client using local tooling, update hand-written SDK types.**
- [ ] **Step 4: Run Rust openapi tests and both SDK test suites/typecheck/lint.**
- [ ] **Step 5: Commit** `feat(api): expose utterance language metadata and regenerate SDKs`.

### Task 8: Documentation, discovery, full verification, PR

**Files:**
- Modify: `docs/asr-pipeline.md`
- Create: `docs/discoveries/2026-12-29-speech-segments.md`

- [ ] **Step 1: Document speech detection chunks, transcription segments, language metadata/summary, diarization-first stage order, and `asr_segment` resume behavior.**
- [ ] **Step 2: Record non-obvious findings (stage invalidation/name change, diarization-first retry semantics, bounded buffering, short-clip inheritance) in the discovery file.**
- [ ] **Step 3: Run formatting, tests, and `-D warnings` clippy for touched Rust packages; run SDK tests/typecheck/lint.**
- [ ] **Step 4: Commit docs/discovery, push branch, open PR against `main` using `Refs #132` with change/test/manual summary.**
