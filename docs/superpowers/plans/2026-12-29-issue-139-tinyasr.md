# tinyasr In-Process Backend Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a pinned Apache-2.0 tinyasr dependency and in-process `native` ASR backend with checksum-verified, opt-in pack fetching, language/script selection, bounded blocking execution, panic containment, streaming, compliance/audit metadata, and image licence/attribution notices.

**Architecture:** `crates/sap-tinyasr` implements `BackendFactory` for `BackendKind::Native` with `architecture = "tinyasr"`. A single verified artifact directory or tar contains only configured `.tzf` packs, `silero_vad.onnx`, and optional `tinypar.tpar`; requests resolve a language/script to a pack, load packs lazily into a bounded LRU cache, and run tinyasr transcription in blocking tasks under the existing `FaultIsolatedTranscriber` limits. The server's native factory dispatches by manifest `architecture` between Candle (`whisper`) and tinyasr (`tinyasr`). Configuring packs is an explicit fetch-script step; no packs are downloaded by default or baked into images.

**Tech Stack:** Rust edition 2024, `tinyasr` git rev `ded454fb883c967cbb970a866170ada4b7f85fc9` (Apache-2.0), Tokio blocking tasks, existing `sap-processing` backend/stage contracts, Python 3 stdlib fetch helper, cargo-deny/notices (#130).

**Spec:** GitHub issue #139 (`gh issue view 139 --repo Wundero/sap`) and #134 route-table contract.

## Global Constraints

- Never depend on crates.io `tinyasr` 0.1.0 (GPL-3.0-or-later). Only the pinned git revision `ded454fb883c967cbb970a866170ada4b7f85fc9` or a newer explicitly Apache-2.0 commit/release.
- No model packs in git, no pack downloads by default, no cloud calls in tests, and no extra container/process.
- `unsafe_code = "deny"`; workspace clippy `all`/`pedantic`/`nursery`/`cargo` must pass with `-D warnings`; `missing_docs = "warn"`.
- Release builds must use `panic = "unwind"` so `catch_unwind`/task panic isolation works.
- Unknown, missing, or unsupported language must return a clear error naming the supported choices; explicit script tags (for example `sr-Latn`, `uz-Cyrl`) must select and report that script.
- Model/licence metadata and audit entries come from the existing manifest contracts: SPDX Apache-2.0, YODAS v3 (CC BY 3.0) attribution, local/zero-retention native compliance defaults.
- Do not implement #134 route-table logic; expose manifest `capabilities.languages` and supported-language/stream interfaces for it.

## Review Focus

- A request with no language or a language outside the configured packs errors clearly instead of guessing or passing an empty language to tinyasr.
- A pack file whose runtime SHA-256 differs from the pinned catalog is rejected before model construction; tampered tar paths/links are rejected.
- Pack cache eviction never drops a pack still in use by an in-flight blocking transcription; load attempts beyond the limit are serialized and deterministic.
- A panic inside model/inference is contained as a transcription error and the next request works; release profile uses unwind.
- Concurrent transcriptions cannot exceed the blocking/concurrency limits or exhaust Tokio blocking threads, and live sessions share loaded packs without self-referential unsafe code.

---

### Task 1: Pin tinyasr and add the pack catalog plus opt-in fetch

**Files:**
- Create: `crates/sap-tinyasr/Cargo.toml` (lib, license MIT OR Apache-2.0, deps pinned git crate)
- Create: `config/tinyasr-models.json` (38 packs + shared VAD/tinypar, pinned commit, gz/runtime SHA-256 and sizes, languages, Apache-2.0/YODAS attribution)
- Create: `scripts/fetch_tinyasr_packs.py`, `scripts/test_tinyasr_packs.py`
- Modify: `scripts/fetch-models.sh`

**Interfaces:**
- Produces: `config/tinyasr-models.json` schema `{schema, source{repository,commit,license,license_url,attribution}, aliases, shared[], packs[]}`.
- Produces: `python3 scripts/fetch_tinyasr_packs.py --packs <comma-ids> --dest <dir> [--manifest <path>] [--archive <tar>]`; no packs configured is a no-op. Verifies compressed and decompressed SHA-256/size before atomic publish; only selected packs plus shared VAD/tinypar are downloaded.

- [ ] **Step 1: Write failing Python unit tests** covering: empty pack selection downloads nothing; unknown pack id fails listing valid ids; selected pack downloads/verifies/decompresses only that pack + shared files; checksum mismatch removes temp file; deterministic `--archive` checksum/tar contains only selected files.
- [ ] **Step 2: Run `python3 -m unittest scripts/test_tinyasr_packs.py -v`** and observe failure because script is missing.
- [ ] **Step 3: Generate the pinned catalog** from the checked-out pinned model files (all 38 packs and shared VAD/tinypar) with real checksums/sizes, canonical script codes, and upstream raw URLs at commit `ded454f`.
- [ ] **Step 4: Implement fetch script and wire opt-in into `scripts/fetch-models.sh`** via `TINYASR_PACKS` only; rerun tests green.
- [ ] **Step 5: Commit** (`feat(tinyasr): add pinned pack catalog and opt-in fetch`).

### Task 2: Catalog loading, language/script resolution, and shared artifact extraction

**Files:**
- Create: `crates/sap-tinyasr/src/catalog.rs`, `crates/sap-tinyasr/src/language.rs`
- Create: `crates/sap-processing/src/model_assets.rs`; export from `crates/sap-processing/src/lib.rs`
- Modify: `crates/sap-candle/src/lib.rs`, delete `crates/sap-candle/src/assets.rs`
- Create: `crates/sap-processing/Cargo.toml` (`tar` dependency)

**Interfaces:**
- Consumes: catalog JSON from Task 1.
- Produces: `PackCatalog::bundled() -> Result<PackCatalog, String>`, `PackCatalog::validate()`, `PackCatalog::pack(id)`, `resolve_language(catalog, available_pack_ids, requested: Option<&str>) -> Result<LanguageMatch, String>` where `LanguageMatch { pack_id, model_code, transcript_language }`.
- Produces: `sap_processing::prepare_model_assets(weights_path: &Path) -> Result<PathBuf, String>` (directory as-is or safe tar extraction with `.ready` reuse).
- Language tests: missing/blank/multi-language errors name supported languages; `sr-Latn` and `uz-Cyrl` select/report requested scripts; `nn` alias resolves `no-Nynorsk`; unknown language errors; only available configured packs are offered.
- Extraction tests: directory/tar reuse, path traversal/symlink rejection (moved/extended from Candle).

- [ ] **Step 1: Write failing tests** for catalog validation, language/script resolution, and extraction safety/reuse.
- [ ] **Step 2: Run `cargo test -p sap-tinyasr -p sap-processing -p sap-candle`** and confirm failure.
- [ ] **Step 3: Implement catalog/language modules and shared extraction helper; switch Candle to the helper.**
- [ ] **Step 4: Re-run tests green and clippy on touched packages.**
- [ ] **Step 5: Commit** (`feat(tinyasr): resolve pack languages and verify model artifacts`).

### Task 3: Release panic containment and wrapper streaming delegation

**Files:**
- Modify: `Cargo.toml` (`[profile.release] panic = "unwind"` with comment)
- Modify: `crates/sap-processing/src/stages.rs` (`BoundAsr`, `FaultIsolatedTranscriber` delegate `model_identity`, `supported_languages`, `supports_streaming`, `open_stream`)
- Create: `crates/sap-processing/tests/panic_isolation.rs`

**Interfaces:**
- Produces: release profile unwind; wrappers preserve streaming capability/model metadata for in-process backends.
- Test: `panic_isolation` asserts `cfg!(panic = "unwind")` and a panicking transcriber under `FaultIsolatedTranscriber` fails only that call while a second call succeeds.

- [ ] **Step 1: Write failing delegation and release-unwind tests.**
- [ ] **Step 2: Run `cargo test -p sap-processing` and release test `cargo test --release -p sap-processing --test panic_isolation`** (debug first; release confirms profile).
- [ ] **Step 3: Implement delegation and `panic = "unwind"`; keep Candle/tests green.**
- [ ] **Step 4: Verify release test passes in both debug and release.**
- [ ] **Step 5: Commit** (`fix(runtime): keep panic unwinding for in-process models`).

### Task 4: tinyasr backend with pack cache, blocking limits, and transcript conversion

**Files:**
- Create: `crates/sap-tinyasr/src/lib.rs`, `crates/sap-tinyasr/src/pack.rs`, `crates/sap-tinyasr/src/transcript.rs`

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces: `TinyAsrBackendFactory::new()`, `.with_limits(max_concurrency, queue_timeout)`, `.with_worker_threads(threads)`, `.with_max_loaded_packs(max)` implementing `BackendFactory` for `BackendKind::Native`, `architecture = "tinyasr"`, `asr` only.
- Produces: bounded generic LRU cache (evicted packs stay valid if in use via `Arc`), lazy pack load after runtime SHA-256 check against catalog, `Models::set_threads`, optional tinypar, clear missing/corrupt pack/language errors, transcript mapping preserving punctuation/word times/`join`.
- Produces: `TinyAsrTranscriber` with `spawn_blocking` + `catch_unwind`, `FaultIsolatedTranscriber` wrapping, panic invalidates failed pack, and `StreamingSession` implementation using a blocking worker owning `Arc<LoadedPack>` + `tinyasr::Session` (no unsafe/self-reference), mapping `Commit`/`Partial`/`Replace`/`Eou` events to `StreamEvent::{Final, Partial, TurnEnd}` with language.
- Tests: factory validation/rejection; missing weights/default dir; LRU eviction/retention semantics; fake engine/stream event mapping; script language error; concurrency queue timeout with fake slow engine? At minimum LRU + pure event/transcript mapping + missing/corrupt artifact; panic containment through a fake transcriber.

- [ ] **Step 1: Write failing unit tests** for LRU, language/pack lookup, transcript/stream event conversion, validation and error paths.
- [ ] **Step 2: Run `cargo test -p sap-tinyasr` and observe expected failures.**
- [ ] **Step 3: Implement pack store/cache/transcriber/stream and factory.**
- [ ] **Step 4: Re-run tests green; format/clippy touched crate.**
- [ ] **Step 5: Commit** (`feat(tinyasr): add in-process tinyasr ASR backend`).

### Task 5: Server native architecture dispatch, env limits, model metadata, and #130 notices

**Files:**
- Modify: `services/sap/Cargo.toml` (sap-tinyasr dep)
- Modify: `services/sap/src/backends.rs` (native composite factory dispatching `architecture`)
- Modify: `.github/workflows/ci.yml` (format/test/clippy package list, image notice check)
- Modify: `services/sap/Dockerfile` (copy `config/tinyasr-models.json` to `/usr/share/doc/sap/`)
- Modify: `scripts/generate_third_party_notices.py` only if needed; regenerate `THIRD_PARTY_NOTICES.md`
- Create: `config/tinyasr-model.example.toml` (manifest template with architecture tinyasr, Apache-2.0, YODAS attribution, local compliance, checksum placeholder/comment)
- Create: `.changeset/issue-139-tinyasr.md`

**Interfaces:**
- Consumes: `sap_tinyasr::TinyAsrBackendFactory`.
- Env vars: `SAP_TINYASR_CONCURRENCY` (default 1), `SAP_TINYASR_QUEUE_TIMEOUT_MS` (default 30000), `SAP_TINYASR_THREADS` (default 1), `SAP_TINYASR_MAX_PACKS` (default 1).
- Dispatch: `whisper` -> Candle, `tinyasr` -> tinyasr; unknown/missing architecture gives clear supported list. Model manifests/compliance/audit reuse existing pipeline (test config accepts architecture tinyasr; audit record includes binding/checksum/language).
- Tests: server backend registry chooses by architecture; config accepts tinyasr native model manifest; image/notice files mention Apache-2.0 + YODAS; `cargo deny check licenses` passes for pinned git dependency.

- [ ] **Step 1: Write failing server/backends/config tests** for architecture dispatch, tinyasr manifest acceptance, and notices/catalog attribution.
- [ ] **Step 2: Implement composite native factory, env limits, Dockerfile/CI/changeset/manifest example.**
- [ ] **Step 3: Update Cargo.lock, regenerate `THIRD_PARTY_NOTICES.md`, run cargo-deny.**
- [ ] **Step 4: Run touched package fmt/clippy/tests; verify notices freshness and changeset validation.**
- [ ] **Step 5: Commit** (`feat(server): wire tinyasr native backend and notices`).

### Task 6: Documentation, discovery, and final verification

**Files:**
- Create: `docs/tinyasr-backend.md`
- Create: `docs/discoveries/2026-12-29-issue-139-tinyasr.md`
- Modify: `docs/candle-inference.md`, `docs/model-registry.md`, `docs/platform-configuration.md` (brief cross-references/unwind note)

**Interfaces:**
- Produces: operator docs for pinned commit/licence, selecting packs, fetch/archive/checksum flow, manifest example, env limits, language/script behavior, streaming, panic isolation, compliance/audit, #134 interface, and manual real-weight verification checklist.

- [ ] **Step 1: Write docs and discovery findings** (pin/licence, pack sizes/scripts, git dependency size concern, no-weights test limits, release unwind, language codes).
- [ ] **Step 2: Run final verification:** `cargo fmt -p sap-tinyasr -p sap-processing -p sap-candle -p sap-server -- --check`; `cargo clippy -p sap-tinyasr -p sap-processing -p sap-candle -p sap-server --all-targets -- -D warnings`; `cargo test -p sap-tinyasr -p sap-processing -p sap-candle`; server tests requiring DB if available; `cargo test --release -p sap-processing --test panic_isolation`; `python3 -m unittest scripts/test_tinyasr_packs.py scripts/test_generate_third_party_notices.py -v`; `python3 scripts/generate_third_party_notices.py --check`; `cargo deny check licenses`; `python3 scripts/validate_changesets.py`; release build check of `sap-server` if feasible.
- [ ] **Step 3: Commit** (`docs(tinyasr): document backend and record discoveries`) and push branch.
