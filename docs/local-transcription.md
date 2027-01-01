# Client-only transcription (`@sam-audio/client-sdk/local`)

`@sam-audio/client-sdk/local` transcribes audio entirely on the user's device:
no sap server, no recording/upload client, no service worker, and no
credentials. Only text leaves the device. Explicit model downloads come from
the pinned public-host catalog (or mirrors the caller configures); the tinyasr
WebAssembly runtime ships inside the npm package.

**Quality is lower than the server's.** Client-only models are smaller and run
on the device's CPU/GPU; the sap server's models are larger, can use richer
context/language handling, and are the right choice when accuracy matters most.
Use local transcription when speech must not leave the device, when the app has
no sap deployment, or for offline/zero-server voice input.

## Usage

```ts
import { createLocalTranscriber, prefetchModels } from "@sam-audio/client-sdk/local";

await prefetchModels({ language: "en", onProgress });             // tinyasr en-ru-uk pack
await prefetchModels([{ language: "fr", model: "parakeet-v3" }]); // choose both

const stt = await createLocalTranscriber({
  language: "en",
  model: "tinyasr",   // the default where tinyasr covers the language
  terms: ["Samantha"],
});

const { text, words } = await stt.transcribe(audio);
await stt.close(); // frees the worker, wasm memory, and retained audio
```

`audio` is a 16 kHz mono `Float32Array` (or `{ samples, sampleRate: 16000 }`).
For streaming microphone PCM, pass `LocalPcmFrame` iterables to
`transcribeStream(frames, { onUpdate })` or use `transcribe(audio, { onUpdate })`;
updates are delivered immediately without waiting for any server confirmation.

### Models

| Model | Languages | Download | Notes |
|---|---|---:|---|
| **tinyasr** (default) | 75 languages / 94 catalog codes (98 with aliases), in 38 packs | 30–40 MB per pack + ~2 MB Silero VAD (+4 MB tinylid for `auto`) | Word timings, end-of-turn events, `terms` context, live/full modes; English uses `en-ru-uk` |
| Cactus Whistle | 7; detects language | 17 MB | Smallest; language detection across its 7 languages |
| Moonshine Tiny / Small | English | 51 / 165 MB | English-only streaming |
| Parakeet v3 | 25 European languages | 409 MB | Best with WebGPU; large download |

tinyasr is the default whenever its pinned packs cover the requested language.
When it does not, the registry falls back to another model that does. An explicit
`model` choice is validated against the requested language and fails rather than
silently switching; it also does not auto-fallback on runtime failure.

tinyasr measurements from the issue (WebAssembly build `c2e03f2`, one thread on a
2-core cloud machine, 66 short synthetic English clips): ~0.4 s load after
download, 89 MB memory, ~0.3 s full pass after speech on a 2.3 s clip with 4.5%
word errors, live `low_cpu` 3× real time, and 37/48 names/jargon right (47/48
with a word list, one word wrongly added). Real microphones and physical devices
will do worse; see [Unverified](#unverified).

### Language selection and `auto`

- `language: "en"` (or any supported code/alias) selects one pack and never
  downloads `tinylid.bin`. English always uses `en-ru-uk.tzf`.
- `language: "auto"` loads Silero VAD + tinylid and, once speech is available,
  downloads **only the chosen pack** before recognizing. Pass
  `expectedLanguages: ["en", "fr"]` to restrict tinylid's candidates. With a
  single expected language (for example `expectedLanguages: ["en"]`), tinylid is
  skipped entirely, so English-only apps never download it.
- `prefetchModels` accepts a language, a model, or both, and one or several
  selections. Progress (`onProgress`) is aggregated per model and `signal`
  cancels in-flight downloads. Explicit language selections (and a single
  expected language) choose exactly the same files for prefetch and creation,
  so a prefetch is reused by Cache Storage (including offline).
- `prefetchModels({ language: "auto", expectedLanguages: [...] })` downloads the
  detector plus the listed languages' packs, so auto transcription works
  offline for those languages. `prefetchModels({ language: "auto" })` without
  `expectedLanguages` downloads only the detector; runtime auto then downloads
  only the detected pack when speech arrives.

### Modes, terms, words, and retention

`mode` is caller-selected:

- `"full"` (default): buffers audio and runs the full-context pass when speech
  ends (more accurate, no partial text while speaking).
- `"live"`: pushes audio through tinyasr's live session and emits partial text,
  committed text, and end-of-turn events immediately.
- `"live-then-full"`: emits live text immediately, then runs a full pass over the
  same audio and emits a replacing final update.

tinyasr updates carry `words` with `startMs`/`endMs` and `join` (for languages
whose words join without spaces), plus `endOfTurn`/`endOfTurnProbability` events.
`terms` are passed as tinyasr context biasing. Models without these capabilities
still satisfy the same `LocalTranscriber` API.

Audio is used and dropped after each call unless `retainAudio: true`; then
`getAudio()` returns the last call's audio until the next call or `close()`.
`close()` terminates the tinyasr worker (or disposes the direct engine), frees
model/session memory, and clears retained audio.

### tinyasr Web Worker and shipped WebAssembly

The loader runs tinyasr in a Web Worker by default, off the page thread. It loads
the relaxed-SIMD build when `WebAssembly.validate` accepts it and falls back to
the plain build otherwise. It uses one thread by default; set `threads > 1` to
opt into the threaded build only when the page is cross-origin isolated
(`crossOriginIsolated` + `SharedArrayBuffer`). If the threaded runtime or helper
startup fails, it falls back to one thread.

The four WebAssembly files (`tinyasr.wasm`, `tinyasr-relaxed.wasm`,
`tinyasr-mt.wasm`, `tinyasr-mt-relaxed.wasm`) ship in
`packages/sap-client-sdk/assets/tinyasr/`, each under 1 MiB, from
`dkaraush/tinyasr@c2e03f2` (Apache-2.0; see `assets/tinyasr/NOTICE.md`). They are
not on Hugging Face. Serve them at `assets/tinyasr/` relative to the package's
`dist/` (or pass `wasmBaseUrl` / `loadRuntimeAsset`). The core engine
(`src/tinyasr-engine.ts`) is separate from the worker and microphone/browser
code, so the same WebAssembly path runs under Bun/headless tests.

### React hook

```tsx
import { useLocalTranscriber } from "@sam-audio/client-sdk-react";

const { transcriber, loading, progress, error, transcribe, close } =
  useLocalTranscriber({ language: "en", terms: ["Samantha"] });
```

The hook creates the client-only transcriber on mount, surfaces download
progress/errors, exposes `transcribe`, and closes the transcriber on unmount.
It makes no sap server requests.

### `/local` boundary and size guard

`@sam-audio/client-sdk/local` is a separate bundle entry (`src/local-entry.ts`)
that imports only the local engine, model catalog, direct downloader, tinyasr
loader/worker protocol, and local API. It has no sap server client, recording or
upload code, service worker, server URL, or credentials. `bun run check:bundle`
(also run in CI) recursively checks the import graph, verifies each shipped
WebAssembly asset is under 1 MiB, checks the bundle contains no server markers,
and enforces a size budget (160 KiB raw / 40 KiB gzipped).

## Automated verification

Unit tests cover registry default/validation/fallback, tinyasr pack resolution
(English `en-ru-uk`, aliases, base tags), prefetch selections/progress/cancel,
prefetch/load file alignment, offline cache reuse with zero network requests,
full/live/live-then-full events and word times, terms context, auto/tinylid
pack selection, English-only never downloading tinylid, wrong-language failure,
audio retention/cleanup, all four built-in models through the same API, shipped
WebAssembly hashes/sizes and the same wasm path under Bun, and the `/local`
import/bundle guard.

Playwright tests cover the `/local` bundle in Chromium, Firefox, and WebKit:
no sap server requests, prefetch then offline cache reuse, responsive
loading/transcription, cleanup, and loading the shipped tinyasr WebAssembly in a
real Worker (invalid model bytes are reported without a server request). The
React hook is covered by SSR and browser tests.

### Unverified

- Load time, speed, memory, and accuracy on a desktop, a laptop, and a mid-range
  phone, in Chromium, Firefox, and WebKit, with real microphones and real
  tinyasr packs. The synthetic measurements above are from the issue, not
  re-measured here.
- Cross-device accuracy (including names/jargon and noisy microphone input) and
  real WebGPU Parakeet execution.
- Full-size public-host tinyasr pack downloads and real tinyasr inference in CI
  (tests use injected backends for deterministic events; a real WebWorker
  instantiation and invalid-model error path are exercised in all three
  browsers).
- Manual browser validation on physical devices and browsers.
