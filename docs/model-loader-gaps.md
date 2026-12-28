# On-device model loaders

Status: **built-in loaders pinned and implemented; real-inference coverage is Chromium-only and performance on older phones is still unmeasured.**

The SDK has capture-to-draft wiring, committed-range gating, automatic server fallback, a high-level live recording controller, server-proxied model assets, and three built-in runtime adapters pinned to published browser packages. The shipped manifest is `config/on-device-models.json`.

## Pinned packages and runtime APIs

- **Cactus Whistle** (`loadCactusWhistle`, `cactus-needle@0.3.0`)
  - Uses `createWhistle({ model, modelSha256, cache, abortSignal })` from `cactus-needle/browser`; model bytes are downloaded and verified by the SDK before being handed to the worker.
  - Calls `Whistle.transcribe(samples, { language })` in non-overlapping 25-second windows (the engine accepts at most 30 seconds per call).
  - Maps only supported languages (`en de fr es it nl pl`) and omits `language` for others so Whistle detects it.
  - `close()` releases the worker and model memory via `Whistle.close()`.
  - `cactus-needle` is an independent Apache-2.0 wrapper around Cactus Compute's pinned `needle3` WASM and `whistle` weights; the browser bundle and wasm must be served by the application or its bundler.

- **Moonshine** (`loadMoonshineModel`, `@moonshine-ai/moonshine-wasm@0.1.6`)
  - Uses `Transcriber.load({ files, modelArch: ModelArch.TinyStreaming | ModelArch.SmallStreaming })` (numeric enum values `2` and `4`) with the canonical streaming file map: `adapter.ort`, `cross_kv.ort`, `decoder_kv.ort`, `encoder.ort`, `frontend.ort`, `streaming_config.json`, `tokenizer.bin`.
  - Uses `Transcriber.createStream({ updateInterval: 0.5 })`, `Stream.addAudio`, and `Stream.transcribe`; line updates reuse the Moonshine line id as the draft id and replace text by revision.
  - `close()` closes the stream and transcriber, releasing WASM linear memory.
  - Version `0.1.6` publishes streaming assets only for English (`tiny-streaming-en`, `small-streaming-en`), so Spanish now falls through to Cactus Whistle. Confirmed via the package's own `sttDependencies` C ABI helper.
  - The default WASM build uses SIMD + multithreading and needs `Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Embedder-Policy: require-corp` for `SharedArrayBuffer`. A single-threaded build requires rebuilding the package with `-DMOONSHINE_WASM_SINGLE_THREAD=ON`.

- **Parakeet** (`loadParakeetModel`, `parakeet.js@1.4.4`)
  - Uses `fromUrls({ encoderUrl, decoderUrl, tokenizerUrl, preprocessorBackend: "js", backend })`.
  - Pins the `efederici/parakeet-tdt-0.6b-v3-onnx-int4@9828da0021d81df726b3d5ddb2d6d04354942749` hybrid artifacts: `encoder-model.int4.onnx`, `decoder_joint-model.int8.onnx`, and `vocab.txt`.
  - Detects WebGPU with `navigator.gpu.requestAdapter()`; if the WebGPU session fails to compile, it retries `fromUrls` with `backend: "wasm"`.
  - Downloads model bytes through the asset resolver, serves them to ONNX Runtime Web as object URLs, and transcribes 25-second windows with `transcribeLongAudio` and absolute `timeOffset`/timestamps.
  - `parakeet.js` exposes no public `close()`; `close()` revokes the blob URLs, clears mel/incremental caches, and releases the encoder/joiner/decoder ONNX sessions when present.

## Pinned model manifests

`config/on-device-models.json` is a ready-to-use `SAP_MODEL_MANIFEST` containing Cactus Whistle, Moonshine Tiny/Small Streaming, and Parakeet v3. Every file uses an immutable pinned URL, declared byte size, and SHA-256 digest; every model declares `license`, `attribution`, and a pinned `version`.

Manifest schema:

```json
{
  "models": [{
    "id": "cactus-whistle",
    "name": "Cactus Whistle",
    "version": "Cactus-Compute/whistle@b358ddadd89b7a713b5aa131f23032d3cca1b251",
    "languages": ["en", "fr", "es", "de", "it", "nl", "pl"],
    "detects_language": true,
    "memory_bytes": null,
    "license": "Apache-2.0",
    "attribution": "Cactus Whistle by Cactus Compute; browser runtime cactus-needle 0.3.0 (Apache-2.0).",
    "files": [{
      "name": "whistle.cact",
      "url": "https://huggingface.co/Cactus-Compute/whistle/resolve/b358ddadd89b7a713b5aa131f23032d3cca1b251/whistle.cact",
      "sha256": "b6e02f048568ac5d01a2042556c658061e699acbc0aa2a1439f52f3d461dffeb",
      "media_type": "application/octet-stream",
      "size_bytes": 16919407
    }]
  }]
}
```

Start the server with `SAP_MODEL_MANIFEST=config/on-device-models.json SAP_MODEL_CACHE_DIR=/var/cache/sap-models`. The manifest is data-only, so updating a model revision does not require an SDK change; update the matching `PINNED_MODEL_FILES` entries in `packages/sap-client-sdk/src/local.ts` when the client should verify new hashes/byte counts. The server downloads each upstream file once, verifies SHA-256 and size, caches it, and serves range requests with ETags.

## Download, cache, and load UX

- `createProxyAssetResolver` streams response bodies and reports per-file progress; `downloadModelAssets` aggregates progress across all files as `ModelDownloadProgress` (`fraction`, `bytesLoaded`, `bytesTotal`, `filesLoaded`, `filesTotal`).
- `AbortSignal` passed via `LocalProviderOptions.signal` or loader options cancels in-flight downloads and checks aborts between chunks/files.
- Verified model files are stored in Cache Storage (`sap-models-v1` by default, override with `cacheName` or disable with `cache: false`). Cached entries are re-verified against expected SHA-256/size before reuse; corrupt entries are evicted and refetched.
- Client-side checksum/size verification runs before bytes are passed to any built-in runtime in addition to the server proxy's verification.
- Cache Storage failures, quota rejection, and unavailable Cache Storage are non-fatal: loading continues over the network. Explicit cache eviction/usage UI is not implemented; browsers manage quota.

## Language and model selection

- Unknown languages stay on Cactus Whistle, which detects language across its seven languages.
- English fast selects Moonshine Tiny Streaming; high profile on non-WebGPU devices selects Moonshine Small Streaming.
- High profile with WebGPU selects Parakeet v3 for its 25 European languages. Arabic was removed from the registry because NVIDIA Parakeet v3 does not support it.
- Moonshine Tiny/Small only declare English because its published streaming assets are English-only; Spanish stays on Whistle until multilingual streaming assets are published.
- Detected language is carried on `LocalTranscriptUpdate.language` when a runtime reports it; surfacing it into recording/session UI is still caller work.

## Real-inference tests and verification

Unit tests cover loader API wiring and model file lists with injected runtimes, windowing and replacing draft updates, progress/cancel/checksum/cache behavior, memory/close calls, and registry selection.

`packages/sap-client-sdk/tests/browser/on-device.spec.ts` adds Chromium browser tests for:

- real Cactus Whistle inference through the model proxy with pinned checksum verification, `onDownloadProgress` reaching 100%, cached download, and plausible transcript text for a short WAV fixture;
- a real built-in loader failure falling back to server live transcription.

The real-inference test is gated on a downloaded pinned model to keep CI light:

```bash
curl -fSL -o /tmp/whistle.cact \
  https://huggingface.co/Cactus-Compute/whistle/resolve/b358ddadd89b7a713b5aa131f23032d3cca1b251/whistle.cact
cd packages/sap-client-sdk
SAP_WHISTLE_MODEL_PATH=/tmp/whistle.cact bun run test:browser
```

## Remaining unverified work

- **Older phones and browser matrix**: load time, real-time factor, and peak memory have not been measured on mobile Chromium, Firefox, WebKit, or Galaxy S10-class hardware. The current browser real-inference test only runs Chromium.
- **Moonshine and Parakeet real inference**: unit tests exercise their published APIs with fake runtimes, but tests do not download their ~50–410 MB model files. End-to-end inference against real weights and capture remains unverified.
- **Per-browser capture/runtime tuning**: lag-based fallback thresholds may need adjustment once real mobile load/inference timings are available.
