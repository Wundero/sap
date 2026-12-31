# Direct Public-Host Model Assets Implementation Plan

> **For agentic workers:** Use the repository's plan conventions (checkbox tasks, explicit files/interfaces, verification steps).

**Goal:** Add a catalog-driven direct public-host asset resolver for on-device model files without requiring a sap server, covering all built-in model files and the tinyasr model catalog, with pinned immutable URLs, compressed/uncompressed verification, mirrors/custom base URLs, caching/offline reuse, opt-in persistence, polite 429 retry, cancellation, licence/attribution metadata, docs, and browser/unit drift tests.

**Architecture:** `config/on-device-models.json` and `config/tinyasr-models.json` remain the single sources of truth. A generator emits `packages/sap-client-sdk/src/model-catalog.generated.ts`; `local.ts` derives its pinned files and built-in model metadata from the generated catalog instead of hand-maintaining a second copy. `createDirectAssetResolver(modelId, options)` resolves catalog files directly from pinned hosts or custom mirrors via the existing Cache Storage/verification pipeline, verifies gzip downloads and uncompressed runtime bytes with `DecompressionStream`, and never sends sap credentials/headers. The existing `createProxyAssetResolver` keeps its authenticated server-proxy behavior.

**Tech Stack:** TypeScript/Bun, Playwright (Chromium/Firefox/WebKit), Python stdlib for tinyasr catalog/fetch tooling, Rust (`sap-tinyasr`/`sap-server` catalog consumers).

**Spec:** GitHub issue #187 and parent #139/#156 (`config/tinyasr-models.json`), with upstream immutable model pins verified against Hugging Face commit `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`.

## Global Constraints

- Never use `main` or `raw.githubusercontent.com` or jsDelivr for model downloads; pin every URL to a commit/version.
- Verify upstream hashes/sizes instead of inventing them. Hugging Face compressed gzip bytes differ from GitHub for 16 tinyasr archives (same uncompressed runtime hashes); pin the verified HF compressed values and record the discrepancy.
- Direct downloads must send no sap credentials or custom headers; proxy resolver behavior stays unchanged.
- Keep later issues (#188 local transcription loader, #190 local TTS) out of scope, but keep catalog/licence/attribution/resolver metadata generic enough for audio model assets.
- No model packs or large weights committed to git. Browser tests use local mirrors/synthetic fixtures; real-weight/public-host validation remains tracked if not run automatically.

---

### Task 1: Pin and reconcile tinyasr Hugging Face catalog metadata

**Files:**
- Modify: `config/tinyasr-models.json`
- Modify: `crates/sap-tinyasr/src/catalog.rs`, `crates/sap-tinyasr/src/pack.rs` (model source fields + assertions)
- Update docs references in `docs/tinyasr-backend.md`

**Interfaces:**
- `source.model_repository` / `source.model_commit` pin `https://huggingface.co/TelegramMessenger/TinyASR` at `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`.
- All `shared[]`/`packs[]` URLs use `https://huggingface.co/TelegramMessenger/TinyASR/resolve/<commit>/models/<archive>`.
- Add shared `tinylid.bin` (`tinylid.bin.gz`) with verified compressed/uncompressed SHA-256/sizes and licence/attribution metadata; mark Silero VAD MIT while tinyasr packs/tinypar/tinylid remain Apache-2.0.
- Replace compressed SHA-256/size values with verified HF values; keep the verified unchanged runtime SHA-256/sizes.

### Task 2: Generate SDK catalog from JSON configs and remove handwritten metadata

**Files:**
- Create: `packages/sap-client-sdk/scripts/generate-model-catalog.mjs`
- Create: `packages/sap-client-sdk/src/model-catalog.ts`
- Create: `packages/sap-client-sdk/src/model-catalog.generated.ts`
- Modify: `packages/sap-client-sdk/src/local.ts`, `packages/sap-client-sdk/src/index.ts`, `packages/sap-client-sdk/package.json`

**Interfaces:**
- Generator reads both JSON configs, validates pinned URLs/hashes/sizes and no forbidden hosts, writes deterministic TS, supports `--check`.
- Catalog entries expose `id`, `name`, `version`, `license`, `attribution`, optional `licenseUrl`/`languages`/`detectsLanguage`, and `files[]` with pinned `url`, compressed `sha256`/`sizeBytes`, optional gzip `runtimeSha256`/`runtimeSizeBytes`, and per-file licence/attribution overrides.
- `PINNED_MODEL_FILES` and `builtInModels()` derive metadata from the generated catalog; only capabilities/loaders stay in `local.ts`.

### Task 3: Implement direct asset resolver

**Files:**
- Modify: `packages/sap-client-sdk/src/local.ts`

**Interfaces:**
- `createDirectAssetResolver(modelId, config?)` with `baseUrl` (string or list), `mirrors`, `fetch`, `cache`, `cacheName`, `persist`, `maxRetries`, `retryDelayMs`, `sleep`, and no credential/header options.
- `ModelAssetError` with codes/status for clear `not_found`, `rate_limited`, `offline`, `network`, `checksum_mismatch`, `size_mismatch`, `decompression_failed`, cancellation.
- Downloads use Cache Storage keyed by canonical pinned URL; cache hits succeed offline with no network; corrupt cache entries are removed.
- Gzip assets verify compressed SHA-256/size, unpack via `DecompressionStream("gzip")`, then verify runtime SHA-256/size.
- HTTP 429 retries politely with `Retry-After`/exponential backoff and abortable sleep; exposes mirror recommendation in the error.
- Opt-in `persist: true` calls `navigator.storage.persist()` once (exported helper too); quota/cache write failures remain non-fatal.
- `directAssetsResolver` uses the new direct resolver; proxy resolver unchanged and still sends credentials/headers only to the sap server.

### Task 4: Unit, drift, and browser tests

**Files:**
- Modify: `packages/sap-client-sdk/tests/local.test.ts` (or add focused test files)
- Create: `packages/sap-client-sdk/tests/browser/direct-assets.spec.ts`
- Modify: `packages/sap-client-sdk/tests/browser/mock-server.ts`, `packages/sap-client-sdk/playwright.config.ts`

**Coverage:**
- Unit: catalog drift check, licence/attribution reads, forbidden URL/pin validation, wrong hash (compressed + unpacked), 404, 429 retry/recovery/exhaustion, offline start error and offline cache hit, cancellation, cache hit no network, custom mirror URL for every catalog model/file, quota failure fallback, persistence opt-in, credential/header separation from proxy, no hand-written catalog drift.
- Browser (Chromium/Firefox/WebKit): direct cross-origin mirror downloads with and without COOP/COEP, cache/offline second load with no network, wrong hash/404/429/cancellation errors or recovery, custom mirror, and every built-in model catalog entry resolves via direct resolver; real-inference tests remain gated for real weights.

### Task 5: Docs, changeset, discovery, verification, review, PR

**Files:**
- Modify: `docs/model-loader-gaps.md`, `docs/sdk-gaps.md`, `docs/tinyasr-backend.md`
- Create: `docs/discoveries/2026-12-30-issue-187-direct-model-assets.md`
- Create: `.changeset/issue-187-direct-model-assets.md`

Run touched package typecheck, lint, unit tests, build, browser tests (available browsers), Python/Rust catalog tests, changeset validation; request independent review; fix findings; commit atomically; push `HEAD` to `origin/issue/187-direct-model-assets`; open non-draft PR base `issue/139-tinyasr`.
