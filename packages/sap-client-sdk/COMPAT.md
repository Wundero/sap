# SAP Client SDK — Browser Compatibility Matrix

Compatibility of the `@sap/client-sdk` delivery/capture features across the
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

## Capture approach (Playwright suite)

Chromium headless has no real microphone. The Playwright suite (`tests/browser/`)
captures audio through a **fake stream** built from an `AudioContext` oscillator
routed into a `MediaStreamAudioDestinationNode` (`fixtures/harness.js`). This is
deterministic — it needs no device enumeration and no permission prompt, and it
produces real (non-silent) audio that `MediaRecorder` records.

The recorder lifecycle tests stub `navigator.mediaDevices.getUserMedia` to
return the same fake stream, so `ReliableAudioRecorder.start()` runs
permission-free. The Chromium project also declares
`--use-fake-device-for-media-stream` / `--use-fake-ui-for-media-stream` launch
flags and grants the `microphone` permission, so a real
`getUserMedia({ audio: true })` would succeed if a future test needs it.

## CI coverage

Only **Chromium** actually runs in this repository's CI: it is the only engine
with installed browser binaries. The `firefox` and `webkit` Playwright projects
are declared in `playwright.config.ts` and the matrix above documents their
expected behaviour, but they are **not executed here** — Firefox/WebKit browser
downloads are intentionally skipped (air-gapped environment).

```bash
# What CI runs:
cd packages/sap-client-sdk
bun run build
bunx playwright test --project=chromium
```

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
