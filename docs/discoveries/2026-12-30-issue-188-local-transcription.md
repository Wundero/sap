# Client-only `/local` transcription and tinyasr WebAssembly (#188)

- **Stacked entry boundary**: `local-entry.ts` is a separate entry from `local.ts`
  because `local.ts` intentionally keeps the server-proxy resolver and
  recording-gated `LocalTranscriptionSession`. The local-only engine lives in
  `local-engine.ts` (re-exported by `local.ts` for backwards compatibility), and
  `local-entry.ts` exports only the local engine/catalog/direct downloader,
  tinyasr loader, `createLocalTranscriber`/`prefetchModels`, and types.
  `scripts/check-local-bundle.mjs` walks the import graph, scans the built
  bundle for server/recording/service-worker markers, checks the 160 KiB raw /
  40 KiB gzip budgets, and verifies each shipped tinyasr wasm asset is under
  1 MiB. It runs in the SDK CI job and unit tests.
- **tinyasr wasm provenance**: upstream `dkaraush/tinyasr` at commit
  `c2e03f2` (the WebAssembly build referenced by #188) publishes four wasm
  builds (plain/relaxed-SIMD, single-threaded/threaded) under `web/`, each
  under 1 MiB. They are not on Hugging Face, so they are shipped in
  `packages/sap-client-sdk/assets/tinyasr/` with pinned SHA-256s in
  `NOTICE.md`, `tests/tinyasr-wasm.test.ts`, and the bundle guard. The model
  packs still come from the #187 generated catalog (extended with pack/alias
  metadata, not duplicated); the direct resolver downloads/verifies/decompresses
  them and Cache Storage keys verified archives by canonical pinned URL.
- **Shared WASM path**: `tinyasr-engine.ts` binds the C API directly and works
  in both a Web Worker and Bun/headless tests. `tinyasr-worker.ts` wraps it with
  the upstream thread helper pool (used only when `threads > 1` and
  `crossOriginIsolated`); a single thread is the default and relaxed-SIMD is
  selected by `WebAssembly.validate` with plain fallback. The loader's
  `createBackend`/`tinyAsrBackend` seams let deterministic tests exercise the
  full event/mode/auto/cancel matrix; browser tests also instantiate the real
  shipped wasm in a Worker and assert invalid model bytes are reported with no
  api requests.
- **File selection reuse**: tinyasr explicit language downloads
  `silero_vad.onnx` + one pack (`en` always maps to `en-ru-uk.tzf`); auto loads
  `silero_vad.onnx` + `tinylid.bin` and downloads only the detected pack at
  runtime (or skips tinylid when a single `expectedLanguage` is supplied, so
  English-only apps never touch it). `prefetchModels` uses the same
  `planTinyAsrFiles` helper; for auto prefetch it also downloads packs for
  explicit `expectedLanguages`, while runtime auto still fetches only the
  chosen pack if not already cached.
- **Language/model validation**: `LocalModelRegistry.select` now defaults to
  tinyasr where its packs cover the language, treats `auto`/missing language as
  a detection request, validates explicit model/language pairs (and rejects
  non-detecting models for `auto`), and selects fallbacks by declared
  capabilities rather than hard-coded Whistle/Moonshine ids. Explicit models no
  longer silently fall back on load/runtime failure in
  `LocalTranscriptionSession`; automatic selection still falls back once,
  excluding already-attempted models.
- **Remaining unverified**: real tinyasr pack inference/accuracy, desktop /
  laptop / mid-range phone load time, speed, memory, and cross-device accuracy
  in Chromium/Firefox/WebKit, real WebGPU Parakeet execution, and manual
  browser/device validation remain tracked on #188; automated checks use
  synthetic/injected events plus real wasm validation and Worker instantiation.
