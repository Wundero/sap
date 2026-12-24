# On-device model loader gaps

Status: **SDK integration complete; real runtime/model adapters need a follow-up pass.**

The SDK now has capture-to-draft wiring, committed-range gating, automatic server fallback, a high-level live recording controller, and server-proxied model asset resolution. The remaining work is validating and completing the three built-in model runtime adapters against the actual browser packages and model artifacts.

## What already works

- `LocalModelRegistry` selects Cactus Whistle by default, Moonshine Tiny/Small for known English/Spanish, and Parakeet v3 for high-quality capable profiles.
- Custom providers (`fromSegmentFunction`, `fromStreamFunction`, `fromPcmStream`) and explicit providers work without any model package.
- `PcmAudioCapture` captures microphone audio into timed 16 kHz mono PCM frames.
- `LiveRecordingController` lazily drives local transcription, submits drafts after server audio acknowledgement, and falls back to server live transcription on provider error or lag.
- `createProxyAssetResolver` constructs same-origin proxy URLs for model files and can fetch asset bytes.
- Server model proxy verifies SHA-256 downloads, caches files, and serves range requests.

## Remaining loader work

### 1. Pin real package entry points and APIs

The built-in loaders in `packages/sap-client-sdk/src/local.ts` are deliberately thin dynamic-import shims. Each needs verification against the selected package version:

- **Cactus Whistle** (`loadCactusWhistle`)
  - Determine the supported browser distribution (`@cactus-compute/cactus`, `cactus-needle/browser`, or the official C/WASM target).
  - Replace the conventional `transcribe`/`Whistle.transcribe` lookup with the actual load/init/transcribe/close API.
  - Confirm how model bytes/URLs are supplied and whether the engine must run in a worker.
  - Confirm streaming/window semantics and how partial updates are surfaced.

- **Moonshine** (`loadMoonshineModel`)
  - Pin a compatible `@moonshine-ai/moonshine-wasm` version and verify the current `Transcriber.loadFromUrls`/model-arch API.
  - Confirm the exact file list for each language/model and how streaming models consume PCM frames versus whole utterances.
  - Document COOP/COEP requirements for the multithreaded WASM build and verify the single-thread fallback.
  - Verify model disposal releases memory and does not leak across repeated recordings.

- **Parakeet** (`loadParakeetModel`)
  - Pin `parakeet.js` and the exact int4/int8 ONNX file names/precisions.
  - Implement real windowing for audio longer than the encoder's position-embedding limit and merge/replace text updates against absolute timestamps.
  - Verify WebGPU capability detection and the fallback when an adapter cannot compile the encoder.
  - Confirm memory release after `close`/dispose.

### 2. Ship pinned model manifests

The server proxy requires a manifest with upstream URLs, file sizes, and SHA-256 digests. A follow-up should provide:

- Manifests for Cactus Whistle, Moonshine Tiny/Small, and Parakeet v3, including every runtime/model/tokenizer/preprocessor file.
- A documented schema and example `SAP_MODEL_MANIFEST` file.
- Pinned revisions or immutable URLs, not moving `latest` links.
- Licence/attribution metadata matching the runtime's distribution requirements.
- A way to update manifests without changing SDK code.

Do not add unverified hashes or model files just to make the default path appear configured.

### 3. Language and model asset selection

- Map language codes to exact model asset sets (especially Moonshine Tiny vs Small and Parakeet's multilingual set).
- Surface detected language from the local provider into recording/session state and UI.
- Confirm unknown-language recordings stay on Whistle as designed.
- Define behaviour when a language is added to the registry but its assets are absent from the proxy.

### 4. Download, cache, and load UX

- Add model download progress/cancel/resume handling in the SDK.
- Define client-side caching (Cache Storage/OPFS) and eviction limits for model files.
- Detect quota, offline, CORS/CSP, and partial-download failures with actionable error categories.
- Decide whether the SDK verifies model hashes client-side in addition to the server proxy check.

### 5. Performance and capability checks

- Measure real-time factor, memory, and load time on desktop/mobile Chromium, Firefox, and WebKit.
- Define device capability tiers (WebGPU, WASM threads, memory, CPU) and use them to choose Whistle vs Moonshine vs Parakeet.
- Confirm the current lag-based fallback thresholds are appropriate for real model load times and avoid falling back during a normal first model download.
- Decide whether model workers are required to keep capture/UI responsive.

### 6. Real-inference tests

Add browser tests that load a small real model fixture (or a pinned test asset) and verify:

- manifest → proxy → verified download → runtime load;
- transcription produces plausible text and timestamps for a short known PCM clip;
- streaming/window updates replace rather than append;
- language detection updates session state;
- memory and resources are released on close;
- server fallback still works after a real loader failure.

Until these are complete, the custom-provider path and automatic server fallback are the dependable paths; built-in loaders should be treated as integration points rather than proven runtime implementations.
