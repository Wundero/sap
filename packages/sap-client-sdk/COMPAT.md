# SAP Client SDK — Browser Compatibility Matrix

Compatibility of the `@sam-audio/client-sdk` delivery/capture features across the
three major browser engines. The matrix below documents *capability*, not what
this repository's CI actually executes — see [CI coverage](#ci-coverage).

## Capability matrix

| Feature | Chrome | Firefox | Safari | Notes |
|---|---|---|---|---|
| OPFS SyncAccessHandle | ✅ 102+ | ❌ | ❌ | Falls back to IndexedDB in Firefox/Safari |
| Background Sync | ✅ | ❌ | ❌ | Falls back to message-based flush (`sap-flush`) on `load`/`online`/`visibilitychange` |
| MediaRecorder | ✅ | ✅ | ✅ | Codec availability varies by platform (see [Codecs](#codec-caveats)) |
| WebSocket | ✅ | ✅ | ✅ | Primary delivery path |
| `fetch` | ✅ | ✅ | ✅ | Fallback delivery path |
| Service Worker | ✅ | ✅ | ✅ | Background Sync is the gated feature, not SW itself |
| `navigator.storage.persist()` | ✅ | ✅ | ✅ | Called by the OPFS worker during `init()` |
| Offline durability | Sync durable | Restart durable | Restart durable | Tab-crash durability is Chromium-only; all browsers survive browser restart |

## Backend selection

`createStorage()` probes available APIs and returns the best backend:

1. **Chromium** (`FileSystemSyncAccessHandle` + `Worker`): a dedicated worker
   backed by OPFS `SyncAccessHandle` writes. Chunks survive tab crashes.
2. **Firefox / Safari** (IndexedDB): an IndexedDB-backed store. Survives
   browser restarts, but is *not* tab-crash durable.
3. **Everything else** (bun/node test runtimes): an in-memory store.

The `OPFSStore` interface is identical across all backends; only the durability
guarantee differs.

## Playwright test suites

`tests/browser/recordings.spec.ts` is the end-to-end recordings suite and runs
on **Chromium, Firefox, and WebKit**. It exercises the real browser SDK against
an in-memory recordings mock server:

- checksummed uploads through the browser's durable store and audio retrieval;
- HTTP fallback when the WebSocket endpoint is unreachable;
- interrupted-upload resume after a page reload;
- durable chunk-store persistence across reload;
- observation of provisional, final, and replaced transcript events;
- draft revision upsert and stale-revision rejection;
- local provider committed-audio gating and same-origin model proxy assets.

Legacy capture/delivery specs (`capture.spec.ts`, `delivery.spec.ts`),
`opfs.spec.ts`, the live controller suite (`live.spec.ts`, which needs
`MediaRecorder` plus host audio), and the voice suite (`voice.spec.ts`, which
exercises real browser PCM capture with a fake `AudioContext` oscillator stream
for push-to-talk, real Web Audio conversation/barge-in interruption, and the
React always-on voice hooks) run on Chromium only. The live controller
tests cover PCM capture, committed local draft submission, lag/error fallback,
finalization, and successful local cleanup. The voice suite covers microphone
constraints, local-adapter partials/full pass, the sap-server adapter
upload/finalize/transcript/delete flow against the mock server, a conversation
turn with real Web Audio playback, pause latency measurement, and barge-in
interruption, and the React always-on voice hook path (wake, turn, metrics,
mode switches and unmount cleanup). Unit tests cover always-on privacy and
configuration failure. Physical-device Chromium/Firefox/WebKit voice behavior
is manual validation (see `docs/voice-measurement-runbook.md`). Chromium
headless has no real microphone, so the harness captures audio through a fake
`AudioContext` oscillator stream. WebKit headless lacks `MediaRecorder`, and
Safari's `navigator.storage.persist` is not exposed in the same way in headless
CI, so those legacy specs are not meaningful there.

Background tabs are suspended by browsers (especially on phones); see
`docs/voice-session.md` for the client voice-session microphone and
page-suspension behavior. Reliable background listening needs a desktop or
native app rather than a browser tab.

```bash
cd packages/sap-client-sdk
bun run test:browser                    # all configured browser projects
bunx playwright test --project=chromium # Chromium-only
```

## CI coverage

CI installs Chromium, Firefox, and WebKit and runs the recordings suite on all
three. The legacy capture/delivery matrix remains Chromium-only through the
project `testMatch` configuration.

## Client-only `/local` suite

`tests/browser/local.spec.ts` runs on Chromium, Firefox, and WebKit and covers
the client-only `/local` bundle: prefetch then offline Cache Storage reuse with
no sap server requests, responsive loading/transcription, cleanup, and loading
the shipped tinyasr WebAssembly in a real Web Worker (invalid model bytes are
reported without a server request).

## Codec caveats

- The SDK requests `audio/webm;codecs=opus` (default `codec: "opus"`) or
  `audio/webm;codecs=pcm` (`codec: "pcm"`). `MediaRecorder.isTypeSupported`
  is consulted at capture time; when the requested codec is unsupported the
  browser default is used (`AudioCapture` falls back silently).
- Chrome and Firefox support WebM/Opus `MediaRecorder` capture.
- Safari supports `audio/mp4` (`aac`) and (on newer macOS) `audio/webm;codecs=opus`,
  but **not** `audio/webm;codecs=pcm`. A `pcm`-codec recording on Safari will
  fall back to the browser default container/codec rather than error.
- Server-side reordering is sequence-index based, so the exact codec/container
  does not affect durability or delivery correctness.
