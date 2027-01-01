# Expected Languages Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let callers supply `expected_languages` on jobs, sessions, and recordings, apply it on the GPU worker through the pinned `allowed_languages` fork, record language evidence, and flag low-confidence results for review while leaving no-list results unchanged.

**Architecture:** `TranscribePolicy` carries a validated `expected_languages` list and treats a single `language` hint as higher precedence. GPU worker child clips receive the list when no hint is set; `transcribe-cpp` applies PICK (Whisper/Qwen3/Cohere) or SCRIPT (Parakeet/Granite) and returns allowed-mass/fallback evidence. Canonical `Transcript.language_evidence` records the evidence, unsupported families warn, and low scores set existing review flags. #133 detector and #134 router are not on this branch; their integration seam is the effective policy list plus `LanguageEvidence::low_score`.

**Tech Stack:** Rust workspace, serde/utoipa, Axum API, `sap-processing`, `sap-gpu-worker`, pinned `transcribe-cpp` fork (MIT), Bun/TypeScript SDK generators.

**Spec:** GitHub issue #174.

## Global Constraints

- Single `language` hint wins over `expected_languages`; with no list, transcript results and JSON are unchanged.
- Only known ISO 639-1/BCP 47 primary subtags (and documented aliases) are accepted in `expected_languages`; unknown codes return a clear validation error.
- Pin `transcribe-cpp`, `transcribe-cpp-sys`, and `transcribe-cpp-types` with `[patch.crates-io]` to the anomalyco fork commit `e5570b1e4584eacfb075d245366dc22a940e0f6e`; record it in third-party notices with a removal plan.
- No cloud, model downloads, or large weights; tests use local/fake models.
- Do not tune thresholds or claim own-corpus measurements; upstream/patch decision and corpus measurements are manual follow-ups.
- Do not run workspace-wide `cargo fmt --check`; format/test/clippy only touched packages.

## Review Focus

- **Precedence:** a request with both `language` and `expected_languages` must behave exactly like today and must not send the list to the model.
- **Unknown codes:** malformed, empty, oversized, and unrecognized codes must fail at accept time with a clear `expected_languages` error, not silently fall back to auto.
- **No-list parity:** a transcript produced without a list must serialise exactly as before (no new metadata/warnings/flags).
- **Unsupported models:** a GPU model whose capabilities report no allowed-languages support, and legacy HTTP sidecars, must warn that the list was ignored instead of pretending it applied.
- **Merged results:** chunked windows and ROVER consensus must retain language evidence and review flags from contributing windows/models.

---

### Task 1: Policy field, validation, and API/OpenAPI surface

**Files:**
- Create: `crates/sap-processing/src/expected_languages.rs`
- Modify: `crates/sap-processing/src/lib.rs` (`TranscribePolicy`, `validate`, `Default`, export module)
- Modify: `services/sap/src/wire.rs` (`policy_schema`)
- Modify: `services/sap/src/openapi.rs` (schema assertions)
- Modify: `packages/sap-server-sdk/src/types.ts` (`TranscribePolicy.expected_languages`)

**Interfaces:**
- Produces: `TranscribePolicy.expected_languages: Option<Vec<String>>`
- Produces: `TranscribePolicy::effective_expected_languages(&self) -> Option<&[String]>` (returns `None` when a non-empty `language` is set or list is empty)
- Produces: `TranscribePolicy::has_expected_languages(&self) -> bool`
- Produces: `validate_expected_languages(languages: Option<&[String]>) -> Result<(), String>`
- Produces: constants `MAX_EXPECTED_LANGUAGES = 100`, `MAX_LANGUAGE_CODE_CHARS = 32`

- [ ] **Step 1: Write failing tests** in `crates/sap-processing/src/lib.rs` policy validation tests:
  - `validate_policy_json(&json!({"expected_languages": ["en", "es"]}))` is `Ok`
  - `["en-US", "es_MX"]` is `Ok`
  - empty list is `Err` containing `expected_languages`
  - unknown `["en", "xx"]` is `Err` containing `expected_languages` and `xx`
  - malformed `["e!"]` and >32-char code are `Err` containing `expected_languages`
  - more than `MAX_EXPECTED_LANGUAGES` entries is `Err` containing `at most`
  - `TranscribePolicy { language: Some("fr"), expected_languages: Some(vec!["en"]) }.effective_expected_languages()` is `None`
- [ ] **Step 2: Run** `cargo test -p sap-processing policy_validation --lib` and confirm new tests fail.
- [ ] **Step 3: Implement** `expected_languages.rs` with the canonical known-code set (union covering Whisper, Qwen3, Parakeet, Cohere, and the fork writing-system table), canonical alias folding (`iw→he`, `jw→jv`, `in→id`, `ji→yi`, `nb→no`, `fil→tl`, `cmn→zh`), primary-subtag matching, limits, and clear errors. Add the field/methods/validation to `TranscribePolicy` and the schema property (`nullable` string array, `maxItems: 100`, item `maxLength: 32`, description covering precedence and rejection).
- [ ] **Step 4: Add OpenAPI test assertions** in `services/sap/src/openapi.rs` for the `expected_languages` property and rerun `cargo test -p sap-processing` and `cargo test -p sap-server openapi --lib`.
- [ ] **Step 5: Commit** `feat(processing): add validated expected_languages policy field`.

### Task 2: Transcript language evidence, supported-family map, warnings, and review flags

**Files:**
- Modify: `crates/sap-domain/src/transcript.rs` (`LanguageEvidence`, `Transcript.language_evidence`, legacy default tests)
- Modify: `crates/sap-domain/src/lib.rs` (export `LanguageEvidence`)
- Modify: `crates/sap-processing/src/expected_languages.rs` (`ExpectedLanguagesMode`, `ExpectedLanguagesSupport`, support map, review threshold defaults)
- Modify: `crates/sap-processing/src/lib.rs` (merge helper, review flag application, HTTP sidecar warnings, ROVER/chunk merges)
- Modify: `crates/sap-processing/src/rover.rs` (merge evidence from hypotheses)
- Modify: `services/sap/src/openapi.rs` (register/assert `LanguageEvidence`)
- Modify: all `Transcript { ... }` literals in workspace for the new default field.

**Interfaces:**
- Produces: `LanguageEvidence { allowed_mass: Option<f32>, fallback_used: bool, low_score: bool }` with `Default`, `merge`.
- Produces: `Transcript.language_evidence: Option<LanguageEvidence>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`).
- Produces: `ExpectedLanguagesMode { Pick, Script, Unsupported }` and `expected_languages_support(architecture: Option<&str>) -> ExpectedLanguagesSupport { mode, review_threshold }`: Whisper `Pick` 0.7; Qwen3 `Pick` 0.9; Cohere `Pick` 0.9; Parakeet/Granite `Script` 0.7; others `Unsupported`.
- Produces: `apply_language_review_flag(transcript: &mut Transcript)` sets every utterance `flagged_for_review = true` when evidence `low_score` is true.
- Produces: `merge_language_evidence(&mut Option<LanguageEvidence>, Option<LanguageEvidence>)` taking minimum `allowed_mass`, OR of `fallback_used`/`low_score`.
- Produces: HTTP transcribers append `"{label} does not support expected_languages; expected_languages ignored"` when an effective list is set.

- [ ] **Step 1: Write failing tests**:
  - domain legacy transcript without `language_evidence` deserializes to `None`; transcript without list serializes with no `language_evidence` key.
  - support map test covers whisper/qwen3/cohere `Pick`, parakeet `Script`, unknown/`None` `Unsupported`, and thresholds.
  - processing test merges evidence across two parts (min mass, OR flags) and sets `flagged_for_review` for low score while leaving high-score/unscored flags unchanged.
  - ROVER test merges evidence and preserves low-score review flag.
  - HTTP sidecar test with `expected_languages` warns ignored; with `language` plus list it does not warn.
- [ ] **Step 2: Run** `cargo test -p sap-domain -p sap-processing` and confirm failures.
- [ ] **Step 3: Implement** domain metadata + codemod all literals; implement support map, merge/flag helper, invoke it in `SegmentRunner::finish`, ROVER result construction, `MultiModelTranscriber` results, and `ChunkedTranscriber` post-merge; add sidecar warnings.
- [ ] **Step 4: Rerun** `cargo test -p sap-domain -p sap-processing` and confirm pass; update OpenAPI schema/tests.
- [ ] **Step 5: Commit** `feat(transcripts): record expected-language evidence and review flags`.

### Task 3: Pin transcribe-cpp fork and wire list through GPU worker

**Files:**
- Modify: `Cargo.toml` (`[patch.crates-io]` for `transcribe-cpp`, `transcribe-cpp-sys`, `transcribe-cpp-types` at rev `e5570b1e4584eacfb075d245366dc22a940e0f6e`)
- Modify: `Cargo.lock` (lockfile update)
- Modify: `crates/sap-gpu-worker/src/protocol.rs` (`ClipPolicy.expected_languages`, round-trip/compat tests)
- Modify: `crates/sap-gpu-worker/src/transcriber.rs` (map policy list with language precedence; tests)
- Modify: `crates/sap-gpu-worker/src/engine.rs` (LoadedEngineModel stores capabilities/arch/threshold; `RunOptions.allowed_languages`; evidence/warnings/low score; pure tests)
- Modify: `crates/sap-gpu-worker/src/bin/sap-gpu-test-child.rs` / `child.rs` compile fields if literals.
- Create: `THIRD_PARTY_NOTICES.md` (fork entry + removal plan).

**Interfaces:**
- Consumes: Task 1 `TranscribePolicy::effective_expected_languages`, Task 2 `LanguageEvidence`, `expected_languages_support`, `apply_language_review_flag`.
- Produces: `ClipPolicy.expected_languages: Vec<String>` (`#[serde(default)]`), empty when single `language` is set.
- Produces: GPU engine sets `RunOptions.allowed_languages` only when list is effective and capabilities mode is not `None`; never sets `fallback_language`.
- Produces: engine outcome attaches `LanguageEvidence` for supported models (PICK reports `allowed_mass`/`fallback_used`, low score at family threshold; SCRIPT reports `allowed_mass: None`), and for unsupported models appends warning `"{model} does not support expected_languages; expected_languages ignored"` without metadata.
- Produces: no-list / language-hint path sets no allowed_languages, no evidence, no warning changes.

- [ ] **Step 1: Write failing tests**:
  - protocol: `ClipPolicy` with expected_languages round-trips; JSON without field defaults empty.
  - transcriber: `clip_policy_for` copies list when no language, omits list when language present.
  - engine pure mapping: supported PICK result with mass 0.4 / threshold 0.7 sets evidence `low_score=true` and flags utterances; mass 0.95 sets `low_score=false`; SCRIPT evidence has `allowed_mass: None`; unsupported adds warning; no-list result has `language_evidence: None` and no new warnings.
- [ ] **Step 2: Run** `cargo test -p sap-gpu-worker` (default features) and confirm failures.
- [ ] **Step 3: Implement** patch pin, protocol field, transcriber precedence, engine capability/arch wiring and mapping, warnings, and evidence/flag application. Update test child/compile literals.
- [ ] **Step 4: Rerun** `cargo test -p sap-gpu-worker` and `cargo check -p sap-gpu-worker --features engine` (if native C++ build is unavailable, record unverified explicitly).
- [ ] **Step 5: Commit** `feat(gpu-worker): wire expected languages through transcribe-cpp fork`.

### Task 4: OpenAPI/SDK regeneration, docs, verification, PR

**Files:**
- Regenerate: `services/sap/examples/dump_openapi` output -> `packages/sap-server-sdk/openapi/public.json`, both SDKs' `api-types.ts`, `zod.ts`, `generated.ts`
- Modify: `packages/sap-server-sdk/src/types.ts`, `packages/sap-client-sdk/src/transcript.ts`, SDK tests for `expected_languages` and `language_evidence` legacy parsing
- Modify: `docs/asr-pipeline.md`, `docs/transcripts.md`
- Create: `docs/discoveries/2026-12-30-issue-174-expected-languages.md`

- [ ] **Step 1: Update SDK tests first** for accepting/limiting `expected_languages` in generated Zod and optional `language_evidence` parsing, then regenerate OpenAPI and both SDKs until tests pass.
- [ ] **Step 2: Document** policy semantics/precedence, per-family support (PICK vs SCRIPT), unsupported-model warnings, evidence fields, review-flag seam, #133/#134 integration seam (`effective_expected_languages` + `LanguageEvidence::low_score`), manual threshold/corpus measurement steps, and fork removal plan.
- [ ] **Step 3: Write discovery file** capturing non-obvious findings, tests run, and unverified/manual items (real GPU/weights, own-corpus thresholds, upstream/patch comparison).
- [ ] **Step 4: Run verification**:
  - `cargo fmt -p sap-domain -p sap-processing -p sap-gpu-worker -p sap-server -- --check` (or format touched packages first)
  - `cargo test -p sap-domain -p sap-processing -p sap-gpu-worker`
  - `cargo test -p sap-server --lib` (and targeted openapi/policy tests)
  - `cargo clippy -p sap-domain -p sap-processing -p sap-gpu-worker -p sap-server --all-targets -- -D warnings` (note if engine feature/native libs unavailable)
  - `bun test` for both SDKs + `typecheck`
- [ ] **Step 5: Commit** docs/generated changes atomically, push branch, open PR against `issue/173-correction-cache` with `Refs #174`.
