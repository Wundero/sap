# Single-Model Uncertainty Review Flags Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Flag uncertain single-model utterances using word confidence, language certainty, repetition, and text-length plausibility, with per-model calibration, flag reasons, uncertain word spans, API/SDK/docs exposure, and evaluation tooling comparing catch and false-positive rates by language against agreement flags.

**Architecture:** Add domain-level `confidence_score` and `flag_reasons` fields (`FlagReason` enum) while keeping `agreement_score` and existing ROVER behavior unchanged. Implement a pure scorer in `sap-processing::qa` that combines available signals, treats missing/Whisper confidence as unknown, emits per-model thresholded reasons, and reuses `contested_spans` for uncertain word runs. Wire scoring into both ROVER's single-survivor path and a `ReviewFlagTranscriber` wrapper for direct single-model paths; expose per-model calibration via server TOML config and keep request `qa_flag_threshold` as the override. Capture the new fields in eval runs and add a `review-report` command that enforces the shared allowed-use check and reports catch/false-positive rates by language for agreement flags vs confidence flags.

**Tech Stack:** Rust 2024 workspace, serde, utoipa OpenAPI, TypeScript/Bun SDK generation, Python/Rust eval tooling.

**Spec:** GitHub issue #135 (`Wundero/sap`), fetched 2026-12-30.

## Global Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/135-review-flags` on branch `issue/135-review-flags`.
- Do not modify other worktrees, `issues-tracking.2026-12-29.md`, or `checklist.md`.
- No cloud services, no dataset downloads; do not invent measured tuning values.
- Older stored transcripts missing new fields must deserialize.
- ROVER `agreement_score`, `flagged_for_review`, and contested-span behavior stays intact for 2+ models.
- Missing confidence (including Whisper's fallback `1.0`) must never count as certain/high confidence.
- Thresholds must be per-model/configurable; tuning/report tooling must use shared allowed-use checks, and tuning must require the `dev` split.
- `unsafe_code = "deny"`, `missing_docs = "warn"`, `unused_crate_dependencies = "warn"`; clippy `-D warnings` for touched packages.
- Add a new discovery file and open the PR against `issue/132-speech-segments` with `Refs #135`.

## Review Focus

- An utterance with all word confidence values missing must not receive a confidence score from defaulting missing values to `1.0`.
- Whisper tokens that arrive as `confidence: 1.0` from the current service must be treated as unknown word confidence.
- A single-model low-confidence utterance must produce `flag_reasons` and mark uncertain words in `contested_spans` without setting `agreement_score`.
- A request `qa_flag_threshold` override must change single-model flagging just as it changes agreement flagging.
- Evaluation flag reporting must filter disallowed items via `sap-asr-eval` allowed-use helpers and refuse tuning off the `dev` split.

---

### Task 1: Domain fields and QA single-model scorer

**Files:**
- Modify: `crates/sap-domain/src/transcript.rs`, `crates/sap-domain/src/lib.rs`
- Modify: `crates/sap-processing/src/qa.rs`, all `Utterance` literals across workspace
- Test: inline `sap-domain` and `sap-processing::qa` tests

**Interfaces:**
- `pub enum FlagReason { LowAgreement, LowWordConfidence, UncertainLanguage, Repetition, ImplausibleTextLength, UnknownWordConfidence }` serialized snake_case and exported from `sap_domain`.
- On `Utterance`: `#[serde(default)] pub confidence_score: Option<f64>`, `#[serde(default)] pub flag_reasons: Vec<FlagReason>`.
- `sap_processing::qa::ConfidenceCalibration` with `Default` and fields `threshold`, `low_word_confidence`, `low_language_confidence`, `max_repetition_ratio`, `min_chars_per_second`, `max_chars_per_second`, `word_confidence_available`; `ConfidenceConfig` with `default` + per-model overrides and `calibration_for(model)`.
- `score_single_model_utterance(utterance, model, config, threshold_override) -> SingleModelReview` producing `confidence_score`, `flag_reasons`, `flagged_for_review`, `spans`.

**Steps:**
- [ ] Add failing domain test that legacy JSON defaults `confidence_score: None` and empty `flag_reasons`; add `FlagReason` round-trip test.
- [ ] Add failing QA tests for low word confidence, missing confidence not treated as 1.0, Whisper 1.0 ignored, repetition, implausible length, uncertain language, per-model thresholds, custom threshold override, and uncertain spans.
- [ ] Implement domain fields/export and update all `Utterance` literals.
- [ ] Implement calibration config, signal scoring, reason generation, and uncertainty span detection.
- [ ] Run `cargo test -p sap-domain -p sap-processing qa`; commit `feat(domain): add single-model review confidence fields`.

### Task 2: Wire scoring into rover and single-model pipelines

**Files:**
- Modify: `crates/sap-processing/src/rover.rs`, `crates/sap-processing/src/lib.rs`
- Test: inline rover and processing tests

**Interfaces:**
- `rover_vote_hypotheses_with_config(hypotheses, &ConfidenceConfig, qa_override: Option<f64>)`; existing functions delegate with defaults.
- `ReviewFlagTranscriber` wrapping `Box<dyn Transcriber>` and applying single-model review to utterances with `agreement_score == None && confidence_score == None`.
- `MultiModelTranscriber::with_confidence_config(ConfidenceConfig)`.
- `merge_segment_utterances` and `assign_speakers` preserve `confidence_score`, `flag_reasons`, and split/offset spans.

**Steps:**
- [ ] Add failing rover tests: single input gets `agreement_score == None`, `confidence_score` Some, flag reason, uncertain span; low-confidence utterance flagged with request threshold; two/three-model agreement behavior unchanged and `flag_reasons` carries `low_agreement`; missing confidence remains unknown.
- [ ] Add failing processing test that `ReviewFlagTranscriber` flags a direct single-model stub and respects `policy.qa_flag_threshold`.
- [ ] Implement single-model branch in rover, reason spans conversion, config plumbing, wrapper, and field propagation in merge/split.
- [ ] Run `cargo test -p sap-processing`; commit `feat(processing): flag single-model transcripts for review`.

### Task 3: Admin config and request override

**Files:**
- Modify: `services/sap/src/config.rs`, `services/sap/src/main.rs`, `services/sap/src/model_pipeline.rs`/processing wiring
- Test: `services/sap/src/config.rs` tests

**Interfaces:**
- `Config.confidence: sap_processing::ConfidenceConfig` built from `qa_flag_threshold` as global default and optional `[worker.confidence.models."<model>"]` TOML overrides (`threshold`, `low_word_confidence`, `low_language_confidence`, `max_repetition_ratio`, `min_chars_per_second`, `max_chars_per_second`, `word_confidence_available`).
- Worker wraps single-model/direct transcriber paths with `ReviewFlagTranscriber` and passes `confidence` config to `MultiModelTranscriber`.

**Steps:**
- [ ] Add failing config test parsing per-model confidence overrides and rejecting invalid ranges.
- [ ] Implement config structs/validation and wire into main worker/multi-model paths.
- [ ] Run relevant `cargo test -p sap-server` (or compile/test subset without DB); commit `feat(server): configure per-model review confidence thresholds`.

### Task 4: API/OpenAPI/SDKs and docs

**Files:**
- Regenerate `packages/sap-server-sdk/openapi/public.json`, `packages/sap-server-sdk/src/{api-types,zod,generated}.ts`, `packages/sap-client-sdk/src/{api-types,zod}.ts`; update manual `types.ts`, `transcript.ts`, OpenAPI assertions/contract fixtures.
- Update `docs/asr-pipeline.md`, `docs/transcripts.md`, `docs/platform-configuration.md`, `docs/qa-calibration.md`.

**Steps:**
- [ ] Update domain schema descriptions and OpenAPI test assertions for new fields/enum.
- [ ] Regenerate OpenAPI and SDKs; update manual TS types and fixtures; run `bun test`/typecheck/lint for SDK packages.
- [ ] Document single-model confidence scoring, reasons, uncertain spans, per-model calibration config, request override, and manual tuning caveat/status.
- [ ] Commit `feat(api): expose review confidence scores and flag reasons` and `docs: document single-model review calibration`.

### Task 5: Evaluation capture and flag comparison report

**Files:**
- Modify: `crates/sap-asr-eval/src/capture.rs`, `runner.rs`, `cli.rs`, `lib.rs`; new module `review.rs`
- Test: inline capture, runner, CLI tests

**Interfaces:**
- `CapturedUtterance` includes `confidence_score`, `flag_reasons`, `language`, `flagged_for_review`, `agreement_score`, `text`.
- New `sap-asr-eval review-report --corpus <manifest> --run <run> --data-dir <dir> --split dev|test|all [--thresholds ...] [--json] [--strict]` that filters with shared `AllowedUse::Evaluation` (and `Tuning`/dev requirement when recommending thresholds), aligns reference errors to utterance text, and outputs per-language catch rate/error-word capture and false-positive rate for agreement flags, saved confidence flags, and candidate confidence thresholds.
- Eval single-model runs score each model's output so saved runs contain confidence metadata.

**Steps:**
- [ ] Add failing tests for `CapturedUtterance` serialization including new fields, single-model eval scoring, and review-report computation/per-language metrics and allowed-use/dev enforcement.
- [ ] Implement capture fields, scoring wiring in runner, `review.rs` report/command.
- [ ] Run `cargo test -p sap-asr-eval`; commit `feat(eval): compare single-model review flags by language`.

### Task 6: Discovery, verification, commit, PR

**Files:**
- Create `docs/discoveries/2026-12-30-issue-135-review-flags.md`

**Steps:**
- [ ] Run formatting, tests, clippy for touched packages; run SDK tests/typecheck/lint.
- [ ] Write discovery file with non-obvious findings (Whisper confidence handling, single-path wiring, allowed-use report).
- [ ] Commit docs/discovery, push branch, open PR against `issue/132-speech-segments` with `Refs #135`; report URL and manual calibration items.
