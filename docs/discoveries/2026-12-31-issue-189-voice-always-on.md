# Voice session always-on, hooks, demo and instrumentation (#189, final stacked unit)

- **Privacy gate is a configuration boundary**: wake-gated always-on only
  accepts a detector that declares `local: true`. `createLocalVoiceTranscriber`
  sets it; `createServerVoiceTranscriber` sets `local: false`. If a wake phrase
  is configured with a non-local transcriber and no local `wakeDetector`, the
  core throws `VoiceSessionError("wake-detector-required", ...)` at
  construction (and `setMode("always-on")` throws before changing mode).
  Pre-wake utterances run only through the local detector; the main transcriber
  is never called, no transcript/turn events emit, and the pre-wake buffers are
  cleared on wake. The unit privacy test wraps a real
  `createServerVoiceTranscriber` fake client plus fetch/localStorage/
  sessionStorage/caches/indexedDB stubs and asserts zero calls before wake,
  then only post-wake audio reach the server path.
- **Pre-wake detection reuses conversation VAD without state changes**: an
  always-on wake check runs as a conversation-shaped turn with `wakeCheck: true`
  that stays in `listening`, skips live streaming (battery), ends on silence
  only (no EOU score without live streaming), transcribes through the local
  detector with `terms: [wakePhrase]`, and either wakes or discards silently.
  After wake the session uses normal conversation behavior and a quiet timer
  (`wakeQuietMs`, default 15 s; 0 disables) that starts at wake and resets when
  a user turn or a new agent reply starts; it is not refreshed during playback,
  so a reply still playing when it elapses is interrupted with
  `interrupted.reason: "wake-timeout"`, its turn signal is aborted, and a
  `wake` event with `reason: "quiet-timeout"` returns to waiting. Wake state is
  exposed in `getState().wake`, wake events, and `getState().listening`
  (derived from the wrapper's live track/capture/mute/suspension state) so apps
  can always show microphone/wake status.
- **Per-call wake terms reached tinyasr**: the wake phrase is passed through
  `VoiceTranscribeOptions.terms` to the local adapter and `LocalTranscribeOptions`,
  and tinyasr's active session now carries per-call terms (falling back to
  loader `options.terms`), so a wake phrase can be supplied after a
  `createLocalTranscriber` instance already exists.
- **Resource instrumentation**: core timers now go through tracked
  `schedule`/`clearTimer` wrappers (`pendingTimers`), live/full transcription
  counts (`activeTranscriptions`, `transcriberCalls`, `wakeDetectorCalls`),
  buffered PCM sample totals, bounded recent echo speech, and wrapper
  listener/device-listener/microphone/track counts feed `getMetrics()`. A
  bounded 24-cycle always-on wake/turn/reply/quiet simulation asserts timers,
  buffers, recent speech, listeners and active transcriptions stay bounded and
  cleanup returns to zero.
- **Demo build obstacle and fix**: importing the SDK workspace source into
  Next/Turbopack failed because Turbopack statically treats every
  `new URL(literal, import.meta.url)` as an asset import; tinyasr's runtime
  asset directory and `./tinyasr-worker.js` are emitted next to the browser
  bundle for package builds/Playwright but are not source files Next can
  resolve, and Next's chunk URL does not sit next to those assets. Resolving
  through a helper that constructs `new globalThis.URL(path, import.meta.url)`
  keeps the same runtime URLs for browser builds/tests while letting the demo
  build; the demo's local path additionally runs `worker: false` and supplies
  `loadRuntimeAsset` backed by `/api/voice-assets/[name]` (an allowlisted
  route over `packages/sap-client-sdk/assets/tinyasr`), so `/voice` actually
  resolves wasm at runtime without a SAP server or worker bundle. This was
  pre-existing for the source alias and was needed to run the touched demo
  build. Also added a workspace dependency/TS path for
  `@sam-audio/client-sdk-react` and `/local` so the `/voice` demo can use the
  hooks and local transcription entry.
- **Review hardening**: owned React sessions are created without constructor-side
  visibility subscriptions (the wrapper subscribes lazily on start/recover and
  unsubscribes on close), are closed by the exact instance created, and are
  recreated if StrictMode's setup->cleanup->setup replay left the owned session
  closed; `autoStart` skips closed sessions. The demo closes prepared sessions
  and any in-progress local transcribers on unmount, blocks concurrent prepare
  clicks, and serves local tinyasr wasm through its own allowlisted route.
  `getState().listening`/`microphoneActive` now reflect actual live
  track+capture+mute+suspension state; leaving/entering always-on emits a wake
  event; inactive always-on reports `awake: false`; closing clears wrapper
  listeners; quiet-timer semantics are documented as start/reset on wake, user
  turn, or new agent reply start (long replies can be stopped with
  `wake-timeout`).
- **Boundary**: `always-on` without a wake phrase works with the SAP server
  transcriber because the local RMS gate still transcribes only detected
  speech; the privacy invariant specifically protects pre-wake audio. A
  dedicated wake model remains deferred as allowed by #189; transcript matching
  is implemented first.
- **Remaining unverified/manual**: physical-device echo/microphones, real
  Chromium/Firefox/WebKit device behavior, multi-hour wake accuracy, idle
  battery and phone/laptop memory measurements are documented in
  `docs/voice-measurement-runbook.md` and remain pending manual validation on
  #189. No device measurements were run in this unit.
