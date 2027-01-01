# Invented model output filters (#177)

**Goal:** Remove prompt echoes and trailing subtitle credits from raw model segments, trim near-silent Whisper edges, flag and count every removal, and cover recordings, live text, and rolling corrections with an evaluation report before/after.

**Architecture:** A pure `sap_processing::invented` module detects prompt echoes against the keyterm list and trailing subtitle credits from a language-grouped data file; real-sentence credits require no-speech evidence. `FilteredTranscriber` wraps each ASR model before ROVER/chunk merging and before find/replace. Removals use the shared text-edit engine to keep words, times, and keyterm offsets aligned, add `FlagReason::PromptEcho` / `FlagReason::SubtitleCredit`, update `Utterance.flagged_for_review`, and count removals on `Transcript`. Global config `filter_invented_text` (TOML `[worker]` / `SAP_FILTER_INVENTED_TEXT`) disables all filters. Whisper trims near-silent edges to ~0.5 s in both Candle and onnx-whisper. Live streaming and rolling corrections call the same filter. Audit records include filter config and post-run removal counts/reasons without transcript text.

**Tech Stack:** Rust, serde, utoipa, existing sap-processing rewrite/text/speech_check modules.

**Spec:** GitHub issue #177 (`Wundero/sap`), fetched 2026-12-30.

## Global Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/177-invented-text` on `issue/177-invented-text`.
- No cloud/bulk data; real model metrics and tuning remain manual.
- Never log transcript text; only reasons and counts.
- Legacy transcripts deserialize unchanged; new fields default empty/zero.
- TDD: write a failing test before each implementation step.
- Run fmt/tests/clippy for touched packages; add a new discovery file; commit atomically.

## Review Focus

- A real user saying one keyterm once is kept (only repeated/list/runs are echoes).
- A credit phrase mid-sentence or followed by speech is kept; only trailing suffix removes.
- Real-sentence credits (Turkish/Norwegian "thanks for watching") are only removed with no-speech evidence.
- Credit removal keeps remaining words/timestamps/keyterm offsets aligned.
- Turning the filter off restores raw model output.

---

### Task 1: Domain flags and transcript counts

**Files:** `crates/sap-domain/src/transcript.rs`, `crates/sap-domain/src/lib.rs`

**Interfaces:**
- Produces: `FlagReason::{PromptEcho, SubtitleCredit}` (snake_case), `InventedTextRemovals { prompt_echo: u64, subtitle_credit: u64 }` (default zero, `is_empty`), `Transcript.invented_text_removed: InventedTextRemovals`.

- [ ] **Step 1:** Add failing domain tests for new `FlagReason` round-trips and legacy transcript defaults.
- [ ] **Step 2:** Add enum variants, struct, field with `#[serde(default)]`; update constructors.
- [ ] **Step 3:** Run domain tests and commit.

### Task 2: Pure invented-text filters

**Files:** create `crates/sap-processing/data/subtitle_credits.json`, `crates/sap-processing/src/invented.rs`, modify `crates/sap-processing/src/lib.rs`

**Interfaces:**
- Produces: `filter_transcript(transcript, keyterms, no_speech_evidence, enabled, counts)` / `filter_utterance`, `FilteredTranscriber::new(inner, enabled)`, `trim_near_silent_edges` in `sap-audio`, and public exports.

- [ ] **Step 1:** Failing tests: prompt echo full list/prefix/suffix/repeated; keep single keyterm; keep one real term inside sentence; subtitle credits trailing only; keep mid-sentence credit; real-sentence credit kept without no-speech and removed with evidence; words/times/keyterms remapped; flags + counts; config off no-op.
- [ ] **Step 2:** Implement normalization/tokenization, prompt echo `is_echo`, credit data lookup and suffix deletion via shared `TextEdit`, flags/counts, `FilteredTranscriber`.
- [ ] **Step 3:** Run tests and commit.

### Task 3: Whisper near-silent edge trim

**Files:** `crates/sap-audio/src/io.rs` (or new module), `crates/sap-candle/src/whisper.rs`, `services/onnx-whisper/src/handler.rs`, `services/onnx-whisper/Cargo.toml`

**Interfaces:**
- Produces: `trim_near_silent_edges(samples: &[f32], sample_rate: u32, keep_ms: u64) -> Vec<f32>`.

- [ ] **Step 1:** Failing tests: leading/trailing silence trimmed to ~500 ms around speech; speech preserved; short/all-silence case safe; Candle wiring uses it.
- [ ] **Step 2:** Implement energy-frame trim and wire before Whisper inference.
- [ ] **Step 3:** Run tests/check and commit.

### Task 4: Pipeline, recordings, live, corrections, config, audit

**Files:** `crates/sap-processing/src/pipeline.rs`, `services/sap/src/config.rs`, `services/sap/src/main.rs`, `services/sap/src/model_pipeline.rs`, `services/sap/src/session.rs`, `services/sap/src/correction.rs`, `services/sap/src/worker.rs`, `services/sap/src/api.rs`, `services/sap/src/audit.rs`, tests.

**Interfaces:**
- Produces: global `filter_invented_text: bool` default true (`SAP_FILTER_INVENTED_TEXT` / `[worker]`), pipeline wrapper around each ASR slot, session streaming/non-streaming filtering, correction accurate-transcript filtering, worker explicit fallback, audit parameters/removal counts.

- [ ] **Step 1:** Failing config parse test, pipeline wrapper test, live streaming test, correction test, audit test.
- [ ] **Step 2:** Wire config through pipeline builder, legacy/main, AppState, CorrectionHandler, TranscriptionHandler; add no-speech policy signal and second-check filtering; merge counts/flags through ROVER/review; append/update audit record with counts and reason keys only.
- [ ] **Step 3:** Run tests and commit.

### Task 5: Evaluation report, docs, SDK/OpenAPI

**Files:** `docs/discoveries/2026-12-30-issue-177-invented-text.md`, `docs/asr-pipeline.md`, `docs/transcripts.md`, `docs/platform-configuration.md`, `services/sap/src/openapi.rs`, SDK packages/tests, new evaluation test/report.

- [ ] **Step 1:** Add deterministic no-speech evaluation report test (filter off vs on, text metrics/counts before/after) and run it.
- [ ] **Step 2:** Update OpenAPI contracts, regenerate SDKs/types, update docs/discovery with results and manual real-model items.
- [ ] **Step 3:** fmt/test/clippy touched packages, commit, push, open PR against `issue/176-second-speech-check` with `Refs #177`.
