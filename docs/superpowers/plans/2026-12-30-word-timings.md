# Word Timings Aligner Implementation Plan

> **Architecture revision after PR #166 review:** Concrete Qwen Python service work,
> `/v1/align`, Python weight fetching, Compose/env/legacy `SAP_ASR_ALIGNER_URL` wiring,
> and the Qwen aligner manifest were removed. #146 removes `services/vllm-qwen3-asr` for a
> single Rust GPU worker and concrete Qwen/Cohere adapters are blocked on #141/#146 shared
> worker alignment support. Implemented scope is the model-agnostic Rust foundation:
> `Aligner`/`AlignerRouter`/`AlignedTranscriber`, alignment stage/provenance/audit,
> `align_words`, normalized ordering/bounds, failure fallback, and fake-aligner tests.
> See `docs/discoveries/2026-12-30-issue-136-word-timings.md`.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep real word timings for models without token timestamps by adding a model-manifest aligner stage (Qwen3-ForcedAligner default), graceful estimated-time fallback, caller opt-out, and timestamp bounds after text edits.

**Architecture:** A cross-model `Aligner` trait takes encoded audio, language, and transcript text and returns timed text units. `AlignedTranscriber` wraps an ASR transcriber, calls the aligner only for utterances with estimated words in supported languages, maps returned units onto existing word IDs, and warns/falls back on failure. The declarative model pipeline adds `StageKind::Alignment` / `SidecarProtocol::QwenForcedAligner` so manifests, checksums, compliance filtering, weights, and audit records cover the aligner; legacy server config adds `SAP_ASR_ALIGNER_URL`. The existing `vllm-qwen3-asr` service exposes `/v1/align` backed by the locally pinned Qwen3-ForcedAligner-0.6B checkpoint. Cohere Nano (#141) is only a future adapter behind the same trait and is not implemented here.

**Tech Stack:** Rust (sap-processing, sap-domain, sap-server), async-trait, reqwest, wiremock; Python FastAPI/Transformers service; shell fetch script; OpenAPI/SDK generation.

**Spec:** Issue #136 (`gh issue view 136 --repo Wundero/sap`).

## Global Constraints

- Work only on branch `issue/136-word-timings` in `/home/sam/repos/sap/worktrees/issue/136-word-timings`; do not touch external tracking files.
- No large weight/dataset downloads and no cloud calls; verify upstream metadata only.
- Do not invent latency, GPU memory, or timing-accuracy measurements; report them as manual/deferred.
- Pinned aligner checkpoint: `Qwen/Qwen3-ForcedAligner-0.6B-hf`, revision `c07281df297b9905d24a508279258cccf987a064`, weight `model.safetensors` SHA-256 `00568245ceca5af1991d28562a75fe1ddc9bfeb041c27fda66947ea05c47fb86` (1,835,545,960 bytes), licence Apache-2.0. No remote code or `trust_remote_code`; load only the local checkpoint.
- Qwen aligner languages: `zh`, `en`, `yue`, `fr`, `de`, `it`, `ja`, `ko`, `pt`, `ru`, `es`. Other Qwen ASR languages keep `estimated: true`.
- Cohere Nano comparison, per-language choice for its coverage, accuracy vs ROVER, and GPU memory/time measurements are deferred/manual and must be documented as such.

## Review Focus

- Alignment failure (HTTP error, malformed response, text mismatch) must still return the transcript with original estimated times and a warning, never a failed job.
- Unsupported languages and `align_words: false` must make no alignment request and keep `estimated: true`.
- Aligned timings that arrive out of order, beyond segment bounds, or spanning punctuation/character units must map deterministically onto existing word IDs, become monotonic, and stay within utterance bounds after find/replace and filler removal.
- A manifest aligner denied by session compliance must be dropped from the permitted pipeline without breaking ASR, and audit records must include the aligner's model/version/checksum when permitted.
- Caller audio/transcript content must never be logged or echoed in service errors/warnings.

---

### Task 1: Domain provenance, policy opt-out, and API schema

**Files:**
- Modify: `crates/sap-domain/src/transcript.rs`
- Modify: `crates/sap-processing/src/lib.rs` (`TranscribePolicy`)
- Modify: `services/sap/src/wire.rs`
- Modify: `services/sap/src/openapi.rs`
- Regenerate: `packages/sap-server-sdk/openapi/public.json`, `packages/sap-server-sdk/src/api-types.ts`, `packages/sap-server-sdk/src/zod.ts`, `packages/sap-client-sdk/src/api-types.ts`, `packages/sap-client-sdk/src/zod.ts`

**Interfaces:**
- Produces: `ModelPurpose::Alignment` (`"alignment"` in JSON).
- Produces: `TranscribePolicy.align_words: bool` default `true`, serialized/deserialized as `align_words`.

- [ ] **Step 1: Write failing tests**
  - `crates/sap-domain/src/transcript.rs`: `model_purpose_round_trips_alignment` asserts `serde_json::to_value(ModelPurpose::Alignment)` is `"alignment"`.
  - `crates/sap-processing/src/lib.rs`: `TranscribePolicy::default().align_words` is true; deserializing `{}` gives true; deserializing `{"align_words":false}` gives false.
  - `services/sap/src/openapi.rs`: assert `TranscribePolicy` schema has boolean `align_words` with default `true`.
- [ ] **Step 2: Run failing tests** (`cargo test -p sap-domain model_purpose ...`; `cargo test -p sap-processing align_words`; openapi test) and confirm missing variants/fields.
- [ ] **Step 3: Implement** the variant, field/default, `wire.rs` schema property (description: "Run optional forced word alignment for estimated word timings; default true."), and update existing exhaustive matches if any.
- [ ] **Step 4: Regenerate OpenAPI/SDK artifacts** using the repo package scripts; add a generated SDK assertion only if the existing generated tests require it.
- [ ] **Step 5: Run** `cargo fmt -p sap-domain -p sap-processing -p sap-server`, targeted tests, and commit `feat(domain): add alignment provenance and opt-out switch`.

### Task 2: Aligner trait, timing application, bounded normalization, and aligned transcriber

**Files:**
- Create: `crates/sap-processing/src/aligner.rs`
- Modify: `crates/sap-processing/src/lib.rs` (module/export)
- Test: unit tests inside `aligner.rs`

**Interfaces:**
- Produces:
  - `pub const QWEN3_ALIGNER_LANGUAGES: &[&str]`
  - `pub struct AlignedTiming { pub text: String, pub start_ms: u64, pub end_ms: u64 }`
  - `#[async_trait] pub trait Aligner: Send + Sync { async fn align(&self, audio: AudioInput<'_>, language: &str, text: &str) -> Result<Vec<AlignedTiming>, TranscribeError>; fn model(&self) -> ModelInfo; fn supported_languages(&self) -> &'static [&'static str]; fn model_identity(&self) -> Value; }`
  - `pub struct QwenForcedAlignerClient` with `new(base_url)`, `with_token`, `with_model`, `with_manifest_id`; posts `{audio, language, text}` to `{base_url}/v1/align` and parses `{words: [{text,start_ms,end_ms}]}`.
  - `pub struct AlignedTranscriber` with `new(inner: Box<dyn Transcriber>, aligner: Arc<dyn Aligner>)` implementing `Transcriber`.
  - `pub fn apply_alignment(utterance: &mut Utterance, timings: &[AlignedTiming]) -> bool`
  - `pub fn normalize_word_times(words: &mut [Word], segment_start_ms: u64, segment_end_ms: u64)`
- Behavior:
  - Map timing units to words by normalized alphanumeric lowercase characters; character-level timings (zh/ja/etc.) merge into each word's span. On normalized length/text mismatch return `false` without mutating the utterance.
  - Successful mapping sets `estimated = false`, preserves word IDs/confidence/text, clamps each word within `[utterance.start_ms, utterance.end_ms]`, and enforces monotonic non-overlapping order.
  - `AlignedTranscriber` skips when `!policy.align_words`, when language is missing/unsupported, or when no word is estimated. On success merges a succeeded `alignment` provenance entry; on aligner error or mapping mismatch keeps estimated times, appends a warning `"word alignment failed; word timings remain estimated: ..."`, and records failed `alignment` provenance. `supports_source()` is `false`; `models()` delegates only ASR models.
- [ ] **Step 1: Write failing tests**
  - `apply_alignment_merges_character_timings_and_is_monotonic`
  - `apply_alignment_rejects_mismatched_text_without_mutation`
  - `normalize_word_times_clamps_out_of_order_and_out_of_bounds`
  - `aligned_transcriber_skips_when_disabled_or_unsupported`
  - `aligned_transcriber_falls_back_with_warning_on_error`
  - `qwen_client_sends_audio_text_language_and_parses_words` (wiremock)
- [ ] **Step 2: Run tests to verify failure** (module/type missing).
- [ ] **Step 3: Implement minimal aligner module and exports.**
- [ ] **Step 4: Run `cargo test -p sap-processing aligner` and full `cargo test -p sap-processing`.**
- [ ] **Step 5: Commit** `feat(processing): add cross-model word aligner stage`.

### Task 3: Registry, pipeline, compliance, weights, and audit integration

**Files:**
- Modify: `crates/sap-processing/src/registry.rs` (`StageKind::Alignment`, `SidecarProtocol::QwenForcedAligner`)
- Modify: `crates/sap-processing/src/stages.rs` (`pub trait AlignerStage`, `BoundAligner`, `BackendFactory::build_aligner`, sidecar validation/build)
- Modify: `crates/sap-processing/src/pipeline.rs` (`PipelineSpec.alignment: Option<SubstageSpec>`, `ValidatedPipeline.alignment`, validation/permit/model_bindings/build wrapping each ASR slot with `AlignedTranscriber`)
- Modify: `services/sap/src/audit.rs` (`records_for_bindings` purpose `"alignment"`)
- Create: `config/models/qwen3-forced-aligner-0.6b.toml`
- Modify: `docs/model-registry.md`, `docs/asr-pipeline.md`, `docs/model-audit.md`

**Interfaces:**
- Produces: manifest/backend support for `stages = ["alignment"]` + `protocol = "qwen_forced_aligner"`.
- Produces: pipeline TOML `[pipeline.alignment] model = ... url = ...`; optional stage dropped by `permit` when not permitted; included in `model_bindings`/weights; audited with purpose `"alignment"`.
- Built ASR slots are wrapped with `AlignedTranscriber` when alignment is configured so Qwen (or future Cohere Nano) gets real times before ROVER and previews.

- [ ] **Step 1: Write failing tests**
  - Registry/pipeline test parses `config/models/qwen3-forced-aligner-0.6b.toml`, validates alignment stage/protocol, rejects wrong protocol, drops non-permitted alignment while keeping ASR, builds and calls a fake aligner through `AlignedTranscriber` (fake ASR returns estimated words; assert real timestamps).
  - Audit test asserts `records_for_bindings` includes `purpose == "alignment"` with model/version/checksum.
- [ ] **Step 2: Run tests to verify failure.**
- [ ] **Step 3: Implement registry/pipeline/stages/audit + sample manifest + docs.**
- [ ] **Step 4: Run** `cargo fmt`/tests for `sap-processing` and `sap-server`, plus audit tests.
- [ ] **Step 5: Commit** `feat(processing): integrate aligner into model pipeline and audit`.

### Task 4: Post-processing ordering and bounds

**Files:**
- Modify: `crates/sap-processing/src/postprocess.rs`
- Test: `crates/sap-processing/src/postprocess.rs`

**Interfaces:**
- Calls `aligner::normalize_word_times` after find/replace and filler deletion in `process_utterance_with_filler`.

- [ ] **Step 1: Write failing tests**
  - `aligned_times_stay_ordered_and_inside_segment_after_find_replace_and_filler_removal`: utterance bounds `[1000, 5000]` with aligned words; find/replace merges words and filler removal drops a filler; assert monotonic, non-overlapping, and every word within bounds.
  - `postprocess_clamps_out_of_bounds_word_times`.
- [ ] **Step 2: Run tests to verify failure.**
- [ ] **Step 3: Implement normalization call + update docs/transcripts if behavior notes needed.**
- [ ] **Step 4: Run `cargo test -p sap-processing postprocess` and package tests.**
- [ ] **Step 5: Commit** `fix(processing): keep word times ordered and inside segments`.

### Task 5: Legacy config wiring and deployment switches

**Files:**
- Modify: `services/sap/src/config.rs` (`asr_aligner_url`, `worker.asr_aligner_url`, `SAP_ASR_ALIGNER_URL`)
- Modify: `services/sap/src/main.rs` (wrap legacy ASR models with `AlignedTranscriber` when aligner URL set)
- Modify: `docker/platform-compose.yml` (mount aligner checkpoint, `ALIGNER_MODEL_PATH`)
- Modify: `docker/env/asr.env`, `docker/env/gpu.env` (`SAP_ASR_ALIGNER_URL=http://vllm-qwen3-asr:8000`)
- Modify: `docs/platform-configuration.md`

- [ ] **Step 1: Write failing test** in `config.rs`: parses `[worker] asr_aligner_url = ...`; empty URLs are treated as unset; config docs explain `SAP_ASR_ALIGNER_URL` and request `align_words: false` opt-out.
- [ ] **Step 2: Run test to verify failure.**
- [ ] **Step 3: Implement config/main/env/compose/docs.**
- [ ] **Step 4: Run** config/main tests and `cargo check -p sap-server`.
- [ ] **Step 5: Commit** `feat(server): wire optional Qwen word aligner`.

### Task 6: Qwen aligner service endpoint and pinned weights

**Files:**
- Modify: `services/vllm-qwen3-asr/serve.py`
- Modify: `services/vllm-qwen3-asr/pyproject.toml` (pin `transformers==5.27.1`; update lock if offline command works)
- Modify: `services/vllm-qwen3-asr/README.md`
- Modify: `services/vllm-qwen3-asr/tests/test_smoke.py`
- Modify: `scripts/fetch-models.sh`
- Test: Python smoke tests

**Interfaces:**
- `ALIGNER_MODEL_PATH` default `/models/qwen3-forced-aligner-0.6b`; lazy local-only load via `AutoProcessor`/`AutoModelForTokenClassification` with no remote code.
- `POST /v1/align` request `{"audio": "<base64 wav>", "language": "<code>", "text": "..."}`; response `{"language": "<code>", "words": [{"text","start_ms","end_ms"}]}`.
- Reject unsupported languages (400), clips over 300 seconds (400), empty text returns empty words without model call. Errors never include transcript/audio.
- `scripts/fetch-models.sh` downloads pinned revision files into `docker/models/qwen3-forced-aligner-0.6b` and verifies pinned SHA-256 for every downloaded file; README records Apache-2.0 licence, revision, checksums, and local-only loading.

- [ ] **Step 1: Write failing smoke tests** with fake aligner model/processor: align response ms conversion; unsupported language rejected; long audio rejected; empty text; model not loaded/inference failure returns 500 without leaking text. Also test lazy load uses only local path/flags if practical.
- [ ] **Step 2: Run** `(cd services/vllm-qwen3-asr && uv run pytest)` to verify failure.
- [ ] **Step 3: Implement** endpoint/lazy loader, pyproject pin, README, fetch script pinned files+checksums.
- [ ] **Step 4: Run Python tests** (no model weights) and shell syntax check `bash -n scripts/fetch-models.sh`.
- [ ] **Step 5: Commit** `feat(qwen-asr): add pinned forced aligner endpoint`.

### Task 7: Final docs, discovery, manual/deferred notes, verification, PR

**Files:**
- Create: `docs/discoveries/2026-12-30-issue-136-word-timings.md`
- Update: `docs/asr-pipeline.md`, `docs/transcripts.md`, `docs/model-audit.md` as needed
- Tests: full touched-package suites

- [ ] **Step 1: Document** trait/adapter status, Qwen alignment coverage + non-covered Qwen languages keeping estimates, failure/opt-out behavior, manifest checksum/licence/version pin, Cohere Nano comparison/per-language choice deferred to #141, and accuracy/GPU/latency measurements manual/deferred.
- [ ] **Step 2: Run verification**:
  - `cargo fmt -p sap-domain -p sap-processing -p sap-server` (and check touched files)
  - `cargo test -p sap-domain -p sap-processing`
  - `cargo test -p sap-server` (unit tests; note any DB-dependent tests requiring docker/Postgres)
  - `cargo clippy -p sap-domain -p sap-processing -p sap-server --all-targets -- -D warnings`
  - `(cd services/vllm-qwen3-asr && uv run pytest)`
  - `bash -n scripts/fetch-models.sh`
- [ ] **Step 3: Commit** docs/discovery atomically, push branch, open PR against `issue/135-review-flags` with `Refs #136` (not `Closes`), report PR URL and done-when mapping.
