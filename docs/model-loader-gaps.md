# On-device model loaders

Status: **built-in loaders pinned and implemented; real inference is tested in Chromium and measured across Chromium, Firefox, and WebKit, including a CPU-throttled older-phone proxy. Physical mobile hardware is still unmeasured.**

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
  - Detects WebGPU with `navigator.gpu.requestAdapter()`; requests `webgpu-hybrid` because `parakeet.js` only enables the WebGPU execution provider for that (or strict) mode. If the WebGPU session fails to compile, it retries `fromUrls` with `backend: "wasm"`.
  - Accepts an optional `wasmPaths` directory so applications can self-host ONNX Runtime Web WASM assets instead of relying on the package's CDN default.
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
- real Moonshine Tiny and Small inference with pinned weights and expected transcript text;
- real Parakeet v3 inference with pinned weights and expected transcript text;
- a real built-in loader failure falling back to server live transcription.

The real-inference tests are gated on downloaded pinned model files to keep CI light.
Download the pinned files from `config/on-device-models.json` into directories, then
pass them to the mock server:

```bash
# whistle.cact from Cactus-Compute/whistle@b358ddadd89b7a713b5aa131f23032d3cca1b251
cd packages/sap-client-sdk
SAP_WHISTLE_MODEL_PATH=/tmp/whistle.cact \
SAP_MOONSHINE_TINY_DIR=/tmp/on-device-models/moonshine-tiny \
SAP_MOONSHINE_SMALL_DIR=/tmp/on-device-models/moonshine-small \
SAP_PARAKEET_DIR=/tmp/on-device-models/parakeet-v3 \
  bun run test:browser
```

The mock server serves the pinned files with `Cross-Origin-Opener-Policy: same-origin`
and `Cross-Origin-Embedder-Policy: require-corp` because Moonshine's default WASM build
needs `SharedArrayBuffer`, and it serves the local `onnxruntime-web` module and WASM
assets for Parakeet.

### Measured browser performance

Measured on a 32-core AMD Ryzen 9 9950X3D desktop (93 GiB RAM) with the checked-in
`tests/browser/fixtures/speech.wav` (2.124 s, 16 kHz mono), headless Chromium 161,
Firefox 162, and WebKit 27.2. Load time includes fetching/verifying the model from the
local mock proxy (no Cache Storage warm entry); inference is full batch transcription
through `LocalTranscriptionSession`. Memory is Chromium `usedJSHeapSize` after load and
excludes the runtime's WASM linear memory.

| Model | Browser | Load (ms) | Inference (ms) | RTF | Chromium JS heap (MiB) |
|---|---|---:|---:|---:|---:|
| Moonshine Tiny (51 MB) | Chromium | 856 | 342 | 0.16 | 52 |
| Moonshine Tiny (51 MB) | Firefox | 1168 | 253 | 0.12 | — |
| Moonshine Tiny (51 MB) | WebKit | 771 | 241 | 0.11 | — |
| Moonshine Small (158 MB) | Chromium | 1863 | 485 | 0.23 | 161 |
| Moonshine Small (158 MB) | Firefox | 2251 | 405 | 0.19 | — |
| Moonshine Small (158 MB) | WebKit | 1779 | 415 | 0.20 | — |
| Parakeet v3 (391 MB) | Chromium | 5862 | 3272 | 1.54 | 380 |
| Parakeet v3 (391 MB) | Firefox | 6474 | 2207 | 1.04 | — |
| Parakeet v3 (391 MB) | WebKit | 7008 | 1757 | 0.83 | — |

Parakeet used the WASM backend in these measurements (headless browsers have no
usable WebGPU adapter). All three browsers produced plausible transcripts. As a coarse
older-phone proxy, Chromium with CDP 4x CPU throttling measured: Moonshine Tiny
2503 ms load / 1134 ms inference, Moonshine Small 5598 / 1562 ms, Parakeet v3 19617 /
5614 ms (RTF 2.64). This is not a physical Galaxy S10-class measurement; real-device
load time, speed, and memory remain unmeasured, and the 4x throttle does not model
mobile memory bandwidth or GPU availability.

## Remaining unverified work

- **Physical older phones**: load time, real-time factor, and peak memory have not been measured on a Galaxy S10-class device or mobile Chromium/Firefox/WebKit. Desktop browsers and a 4x CPU-throttled Chromium proxy are measured above; real-device memory bandwidth, thermals, and WebGPU availability are not modelled.
- **WebGPU Parakeet**: real Parakeet inference was exercised with the WASM backend only; WebGPU execution has not been validated against real weights.
- **Per-browser capture/runtime tuning**: lag-based fallback thresholds may need adjustment once real mobile load/inference timings are available.
