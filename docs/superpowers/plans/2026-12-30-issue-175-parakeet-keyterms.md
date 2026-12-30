# Parakeet Keyterms Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Support keyterm vocabulary biasing on Parakeet through the pinned transcribe-cpp fork, safely gate sounds-like alternates, protect live hints and logs, and warn when keyterms are unsupported or dropped.

**Architecture:** `sap-processing` derives a model-aware vocabulary plan from policy: expanded keyterms are audio-checked vocabulary terms, while sounds-like spellings come only from `find_replace` rules with `replace: true` and target an existing keyterm. The GPU child loads per-model capability bits from the pinned fork (`Feature::Vocabulary`, `Feature::ContextPrompt`, Parakeet extension support), builds `RunOptions` plus the Parakeet vocabulary extension, drops/excludes terms that exceed model limits, disables native logs so terms cannot leak, and returns stable warnings. Live streaming and native Candle Whisper paths report ignored keyterms/prompts through the shared warning helpers.

**Tech Stack:** Rust workspace, serde, sap-processing, sap-gpu-worker, pinned transcribe-cpp fork (MIT).

**Spec:** GitHub issue #175.

## Global Constraints

- Never pass live hint text (`TranscribePolicy.hints` / `ClipPolicy.hints`) as Parakeet vocabulary.
- Sounds-like alternate spellings are only sent when a `find_replace` rule explicitly has `replace: true` and maps an existing keyterm spelling to an existing keyterm; `replace: false` (warn/annotate-only) rules must never become unconditional sounds-like replacements.
- Key terms, prompt text, and generated keyterm guidance never appear in logs, warnings, or errors.
- Results without key terms are unchanged (no new warnings, vocabulary, or transcript fields).
- Respect the pinned fork's Parakeet limits (128 terms, 128 bytes per term, 256 sounds-like spellings) and append a warning when terms/spellings are dropped; warnings never include term text.
- Models that ignore key terms still return a warning, including GPU models without `Feature::Vocabulary`, HTTP sidecars, native Candle Whisper, and live streaming.
- Do not tune boost or interpret #179 measurements here; default boost stays the fork default and corpus evaluation is manual with #179.

## Review Focus

- A Parakeet clip with draft hints and keyterms must never carry hint text into `vocabulary`, `sounds_like`, `prompt`, or warnings.
- A `find_replace` rule with `replace: false` must not become a sounds-like rewrite; the same rule with `replace: true` and a known keyterm should.
- A long keyterm list (including many group variants) must be truncated to the model limit with a warning that contains counts, not term text.
- GPU models whose capability probe says vocabulary/prompt are unsupported must receive neither vocabulary nor prompt and must append stable warnings without echoing policy values.
- Parakeet must get no prompt (it has no context prompt slot) and a prompt warning, while Qwen/Whisper prompts remain passed through.

---

### Task 1: Policy vocabulary derivation and model limits

**Files:**
- Modify: `crates/sap-processing/src/keyterms.rs`
- Modify: `crates/sap-processing/src/lib.rs`

**Interfaces:**
- Produces `KeytermLimits { max_terms: Option<usize>, max_term_bytes: Option<usize>, max_sounds_like: Option<usize>, sounds_like: bool, hints_as_vocabulary: bool }` with `Default`.
- Produces `keyterm_limits(architecture: Option<&str>) -> KeytermLimits` returning Parakeet limits (`128`, `128`, `256`, sounds_like true, hints false) and unrestricted defaults elsewhere.
- Produces `KeytermSoundsLike { term: String, spelling: String }` and `keyterm_sounds_like(keyterms: Option<&[KeytermEntry]>, find_replace: Option<&[FindReplaceEntry]>) -> Vec<KeytermSoundsLike>`.
- Produces public `keyterm_ignored_warning`, `prompt_ignored_warning`, and `append_keyterm_and_prompt_ignored_warnings`.

- [x] Write tests in `keyterms.rs` for Parakeet limits, unrestricted defaults, replace-true sounds-like mapping, replace-false exclusion, unknown-target exclusion, and group alternates not becoming sounds-like.
- [x] Run `cargo test -p sap-processing keyterms --lib` and confirm failure.
- [x] Implement the types/functions and warning helpers; update `unsupported_biasing_warnings` to reuse them.
- [x] Re-run the targeted tests.
- [x] Commit `feat(processing): derive keyterm limits and sounds-like policy rules`.

### Task 2: GPU protocol and transcriber mapping

**Files:**
- Modify: `crates/sap-gpu-worker/src/protocol.rs`
- Modify: `crates/sap-gpu-worker/src/transcriber.rs`

**Interfaces:**
- Consumes `KeytermSoundsLike`, `keyterm_sounds_like`.
- Produces `ClipPolicy.sounds_like: Vec<KeytermSoundsLike>` (`serde(default)`), `ClipPolicy.keyterms` containing only expanded keyterms, `ClipPolicy.hints` carrying draft hints separately.

- [x] Write failing tests in `protocol.rs` (sounds_like round-trip, legacy JSON defaults empty) and `transcriber.rs` (`clip_policy_for` keeps hints separate and derives sounds_like only from replace-true rules).
- [x] Run `cargo test -p sap-gpu-worker` and confirm failure.
- [x] Implement protocol field and mapping.
- [x] Re-run tests.
- [x] Commit `feat(gpu-worker): carry keyterm sounds-like hints separately from draft hints`.

### Task 3: Engine biasing plan, capability checks, warnings, and log privacy

**Files:**
- Modify: `crates/sap-gpu-worker/src/engine.rs`

**Interfaces:**
- Consumes `KeytermLimits`, `keyterm_limits`, `KeytermSoundsLike`.
- Produces pure `BiasingSupport`, `BiasingPlan`, and `plan_biasing(&ClipPolicy, model_id, &BiasingSupport) -> BiasingPlan` (unit-tested without native engine feature).
- Native engine stores capability bits at load, sends Parakeet vocabulary extension only for accepted Parakeet models, disables native logging in `TranscribeCppEngine::new`, and appends plan warnings to successful transcripts.

- [x] Write failing pure tests in `engine.rs`: Parakeet excludes hints, maps sounds_like indices, drops prompt with warning; unsupported vocabulary warns and sends nothing; Qwen keeps hints/prompt; term-count and byte limits truncate with count-only warnings; no-keyterm policy produces empty plan/no warnings; no secret term text appears in warnings.
- [x] Run `cargo test -p sap-gpu-worker` and confirm failure.
- [x] Implement pure plan and native wiring.
- [x] Re-run `cargo test -p sap-gpu-worker`; run `cargo check -p sap-gpu-worker --features engine` if the native toolchain is available, otherwise record it as unverified.
- [x] Commit `feat(gpu-worker): bias Parakeet keyterms with checked limits and warnings`.

### Task 4: Remaining ignored-keyterm warnings, docs, discovery, verification, PR

**Files:**
- Modify: `crates/sap-candle/src/lib.rs`
- Modify: `services/sap/src/session.rs`
- Modify: `docs/asr-pipeline.md`, `docs/platform-configuration.md`, `THIRD_PARTY_NOTICES.md`
- Create: `docs/discoveries/2026-12-30-issue-175-parakeet-keyterms.md`

- [x] Add failing/verifying tests for shared ignored warnings (no keyterm text), then wire Candle Whisper and live streaming paths.
- [x] Update docs with per-model keyterm support, audio-checked Parakeet behavior, find_replace gating, limits, warnings, and #179 manual validation.
- [x] Write discovery file with findings, tests, and manual/unverified items.
- [x] Run fmt/test/clippy for touched packages (and SDK tests if OpenAPI untouched not required).
- [x] Commit docs/discovery, push branch, open PR against `issue/174-expected-languages` with `Refs #175`.
