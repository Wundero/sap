# On-device model loaders

Status: **built-in loaders pinned and implemented; direct public-host downloads are catalog-driven; real inference is tested in Chromium and measured across Chromium, Firefox, and WebKit, including a CPU-throttled older-phone proxy. Physical mobile hardware is still unmeasured.**

The SDK has capture-to-draft wiring, committed-range gating, automatic server fallback, a high-level live recording controller, direct public-host and server-proxied model assets, and three built-in transcription runtime adapters pinned to published browser packages. On-device speech synthesis adds two pinned runtimes (`phonon-tts@0.10.2` and `@moonshine-ai/moonshine-wasm@0.1.6`, the latter also used for transcription). The shipped manifests are `config/on-device-models.json`, `config/tinyasr-models.json`, and `config/tts-models.json` (speech synthesis; see [local-tts.md](local-tts.md)).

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

- **Moonshine/Kokoro TTS** (`loadMoonshineSynthesizer`, `@moonshine-ai/moonshine-wasm@0.1.6`)
  - Uses `new TextToSpeech().language(code).voice(id).assets(map)` with the canonical asset keys from the runtime's `ttsDependencies` manifest (`kokoro/prosody.model.ort`, `kokoro/prosody.weights.ort`, `kokoro/decoder.model.ort`, `kokoro/decoder.weights.ort`, `kokoro/config.json`, language pronunciation files, and `kokoro/voices/<voice>.kokorovoice`).
  - Supplying `assets(Map)` bypasses the runtime's CDN downloader entirely; bytes come from the #187 verified resolver cache and are filtered to the selected language/voice.
  - `load()` starts the runtime (its module worker in browsers); `synthesize()` per cleaned sentence returns PCM chunks and `close()` disposes the handle (and worker).
  - The runtime's `load()` creates a browser worker host; when present the SDK calls that pinned host's `synthesize()` off the main thread, falling back to main-thread `synthesize()` where no worker host exists (Node). `close()` terminates the worker. Synthetic sentences still stream before the full reply arrives, with cancellation between files/sentences.
  - Only audited Apache-2.0/MIT languages and pronunciation assets for French, Spanish, Italian, and Brazilian Portuguese are pinned; see [local-tts.md](local-tts.md).

- **Parakeet** (`loadParakeetModel`, `parakeet.js@1.4.4`)
  - Uses `fromUrls({ encoderUrl, decoderUrl, tokenizerUrl, preprocessorBackend: "js", backend })`.
  - Pins the `efederici/parakeet-tdt-0.6b-v3-onnx-int4@9828da0021d81df726b3d5ddb2d6d04354942749` hybrid artifacts: `encoder-model.int4.onnx`, `decoder_joint-model.int8.onnx`, and `vocab.txt`.
  - Detects WebGPU with `navigator.gpu.requestAdapter()`; requests `webgpu-hybrid` because `parakeet.js` only enables the WebGPU execution provider for that (or strict) mode. If the WebGPU session fails to compile, it retries `fromUrls` with `backend: "wasm"`.
  - Accepts an optional `wasmPaths` directory so applications can self-host ONNX Runtime Web WASM assets instead of relying on the package's CDN default.
  - Downloads model bytes through the asset resolver, serves them to ONNX Runtime Web as object URLs, and transcribes 25-second windows with `transcribeLongAudio` and absolute `timeOffset`/timestamps.
  - `parakeet.js` exposes no public `close()`; `close()` revokes the blob URLs, clears mel/incremental caches, and releases the encoder/joiner/decoder ONNX sessions when present.

## Pinned model manifests

`config/on-device-models.json` is a ready-to-use `SAP_MODEL_MANIFEST` containing Cactus Whistle, Moonshine Tiny/Small Streaming, and Parakeet v3. Every file uses an immutable pinned URL, declared byte size, and SHA-256 digest; every model declares `license`, `attribution`, and a pinned `version`. `config/tts-models.json` uses the same file pinning plus per-model speech `voices`, `default_voice`, `provisional`, `source`, and per-asset `role`/`language`/`license`/`attribution`/`source` metadata; the SDK catalog generator merges it into `MODEL_CATALOG` (not the server ASR manifest) and fails if any TTS licence/attribution/source is missing or a Moonshine asset is not Apache-2.0/MIT.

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

Start the server with `SAP_MODEL_MANIFEST=config/on-device-models.json SAP_MODEL_CACHE_DIR=/var/cache/sap-models`. The manifest is data-only, so updating a model revision does not require a server code change. The server downloads each upstream file once, verifies SHA-256 and size, caches it, and serves range requests with ETags.

The SDK model catalog is generated from all three JSON configs into `packages/sap-client-sdk/src/model-catalog.generated.ts`; do not edit it by hand. After changing any config, run `bun run generate:models` in `packages/sap-client-sdk`. `PINNED_MODEL_FILES` and built-in model metadata in `local.ts` are derived from that generated catalog, and the unit tests fail if the generated file or metadata drifts from the JSON configs. The tinyasr catalog pins Hugging Face commit `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`, includes `tinylid.bin`, and records both compressed archive and unpacked runtime SHA-256/sizes. Hugging Face's gzip bytes differ from GitHub's for 16 of the older tinyasr archives; both sides' runtime hashes were verified equal and the catalog stores the verified HF download values.

## Download, cache, and load UX

- `createProxyAssetResolver` streams response bodies from a sap server, authenticates with the configured credentials/headers, and reports per-file progress; `downloadModelAssets` aggregates progress across all files as `ModelDownloadProgress` (`fraction`, `bytesLoaded`, `bytesTotal`, `filesLoaded`, `filesTotal`).
- `createDirectAssetResolver(modelId, options)` downloads the same pinned catalog files straight from public hosts without a sap server. It sends no sap credentials or custom headers (`credentials: "omit"`), supports `baseUrl` (a string or ordered base URLs) and fallback `mirrors` (with an optional `{file}` placeholder), and defaults to the generated catalog. Custom mirror base URLs receive `<base>/<url-encoded file>` where the file is the gzip archive name for compressed assets.
- Gzip tinyasr assets verify the downloaded archive's SHA-256 and size, unpack it with `DecompressionStream("gzip")`, then verify the unpacked runtime SHA-256 and size before returning the unpacked bytes. `.bytes()` accepts either the runtime or archive filename; `.url()` returns the pinned archive URL or mirror URL.
- HTTP 429 responses retry politely (respecting `Retry-After` or capped exponential backoff, three retries by default) and the final error suggests configuring a mirror. Clear `ModelAssetError` codes cover 404, checksum/size mismatch, offline start, rate limiting, network failures, decompression failures, and unknown assets; cancellation rejects with `AbortError`.
- `AbortSignal` passed via `LocalProviderOptions.signal` or loader options cancels in-flight downloads, retry sleeps, and checks aborts between chunks/files.
- Verified model files are stored in Cache Storage (`sap-models-v1` by default, override with `cacheName` or disable with `cache: false`). Direct downloads key the cache by the canonical pinned URL so switching mirrors still reuses verified bytes; cached entries are re-verified against expected SHA-256/size before reuse, and corrupt entries are evicted and refetched. A cached file works offline with no network requests.
- Cache Storage failures, quota rejection, and unavailable Cache Storage are non-fatal: loading continues over the network (or uses the downloaded bytes for the current call). Calling `requestPersistentModelStorage()` or passing `persist: true` to a resolver opts in to `navigator.storage.persist()`; it is not called by default. Explicit cache eviction/usage UI is not implemented; browsers manage quota.
- Client-side checksum/size verification runs before bytes are passed to any built-in runtime in addition to the server proxy's verification.
- Licence and attribution text is readable from the catalog via `MODEL_CATALOG`, `catalogModel(id)`, `catalogAsset(modelId, path)`, and `catalogAssetLicense(model, asset)`. tinyasr packs, `tinylid`, and `tinypar` are Apache-2.0; per-file overrides record Silero VAD as MIT. The catalog is intentionally generic (`files`, compression/runtime metadata, licence/attribution) so later audio/TTS models can reuse it.

### Host visibility, CORS, and Content Security Policy

Direct downloads fetch from `huggingface.co` (which redirects large files to `*.hf.co` CDN/Xet hosts) and `download.moonshine.ai`, or from custom mirrors. **Those model hosts can see the user's IP address and request metadata** (file name, timing, user agent). Use `createProxyAssetResolver` or a self-hosted mirror if that is not acceptable.

For pages using a Content Security Policy, allow the download hosts in `connect-src`, for example:

```text
connect-src 'self' https://huggingface.co https://*.hf.co https://download.moonshine.ai https://mirror.example
```

Include any custom mirror origin and both the HF origin and redirect CDN origin (`*.hf.co`). The model runtime packages (for example Moonshine/Parakeet) may also need their own script/WASM/worker allowances; CSP does not need to allow the hosts that `createProxyAssetResolver` serves from if only the proxy is used.

Public hosts and mirrors must serve CORS headers (`Access-Control-Allow-Origin: *` or the page origin) and expose `Content-Length`; exposing `Retry-After` lets browsers honor rate-limit hints. Direct fetch uses CORS mode, so it works on pages both with and without `Cross-Origin-Opener-Policy` / `Cross-Origin-Embedder-Policy` isolation headers; the browser test suite covers both modes in Chromium, Firefox, and WebKit.

## Language and model selection

- tinyasr is the default local model wherever its pinned packs cover the requested language (or for `language: "auto"`); see [local-transcription.md](local-transcription.md). Explicit `model` choices are validated against the language and fail rather than silently switching or falling back.
- When tinyasr is unavailable or does not cover a language, the registry falls back to another supporting model by declared capability/profile (no hard-coded Whistle/Moonshine preferences). Cactus Whistle still detects language across its seven languages; Moonshine Tiny/Small only declare English; Parakeet v3 covers 25 European languages and prefers WebGPU for `high`.
- Moonshine Tiny/Small only declare English because its published streaming assets are English-only.
- Detected language is carried on `LocalTranscriptUpdate.language` when a runtime reports it; tinyasr also reports word times and end-of-turn events. Surfacing them into recording/session UI is still caller work.
- The client-only `/local` export provides `createLocalTranscriber` and `prefetchModels` behind the same registry/loader API, with prefetch/cache reuse, auto/tinylid, modes, and React hook documented in [local-transcription.md](local-transcription.md).

## Real-inference tests and verification

Unit tests cover loader API wiring and model file lists with injected runtimes, windowing and replacing draft updates, progress/cancel/checksum/cache behavior, memory/close calls, and registry selection.

`packages/sap-client-sdk/tests/browser/on-device.spec.ts` adds Chromium browser tests for:

- real Cactus Whistle inference through the model proxy with pinned checksum verification, `onDownloadProgress` reaching 100%, cached download, and plausible transcript text for a short WAV fixture;
- real Moonshine Tiny and Small inference with pinned weights and expected transcript text;
- real Parakeet v3 inference with pinned weights and expected transcript text;
- a real built-in loader failure falling back to server live transcription.

`packages/sap-client-sdk/tests/browser/direct-assets.spec.ts` runs in Chromium, Firefox, and WebKit and covers direct cross-origin downloads with and without COOP/COEP, gzip unpacking, cache/offline reuse with no network, custom mirrors for every catalog model, wrong-hash/404/429/cancellation errors, and licence metadata. Set `SAP_TEST_PUBLIC_MODELS=1` to also download real pinned files from Hugging Face and `download.moonshine.ai` directly (small Moonshine config, Parakeet vocab, and gzipped tinyasr Silero VAD).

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
- **Full-size public-host downloads**: the gated public-host browser test downloads small pinned files from both hosts in all three browsers, but full Cactus Whistle/Moonshine/Parakeet/tinyasr-pack downloads from the public CDN and real inference through the direct resolver remain manual/device validation items; automated real-inference tests still use local pinned files through the mock server.
- **WebGPU Parakeet**: real Parakeet inference was exercised with the WASM backend only; WebGPU execution has not been validated against real weights.
- **Per-browser capture/runtime tuning**: lag-based fallback thresholds may need adjustment once real mobile load/inference timings are available.
- **Client-only `/local` on real devices**: real desktop/laptop/phone load time, speed, memory, and cross-device accuracy for real tinyasr packs across Chromium, Firefox, and WebKit, plus manual browser validation, remain tracked on issue #188; automated checks use deterministic injected backends plus a real Worker/WebAssembly instantiation test.
