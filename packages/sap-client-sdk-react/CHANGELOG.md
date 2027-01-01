## 0.1.1 (2027-01-01)

### Features

#### Add the client-only `@sam-audio/client-sdk/local` export with

`createLocalTranscriber`, `prefetchModels`, and shared registry/loader APIs
backed by a tinyasr Web Worker (relaxed-SIMD and single-thread builds plus
optional isolated threading). tinyasr is now the default local model where it
covers the language, with `language: "auto"` via tinylid, `expectedLanguages`,
validated explicit model/language selection, word times, end-of-turn events,
full/live/live-then-full modes, opt-in audio retention, and cleanup. Add a
matching `useLocalTranscriber` React hook, ship the tinyasr WebAssembly assets,
and add `/local` import/bundle guards with a checked size budget.

#### Add always-on voice mode with optional local wake-phrase gating: continuous

local speech detection with transcription only during speech, wake phrase
matching by a local-only detector with the phrase passed as a per-call
transcription term, explicit `wake-detector-required` configuration failure
when a non-local transcriber would receive pre-wake audio, conversation after
wake with a configurable quiet timeout that stops active output, clear
listening/muted/wake state and `wake` events, and mute/mode-switch behavior
preserved. Expose `getMetrics()` counters and `recordWakeOutcome()` for wake
attempts/detections/false accepts/misses, turn and barge-in latency, heard
text, timers, listeners, buffers and microphone resources.

Add React voice hooks (`useVoiceSession` and granular state/transcript/turn/
interruption/backchannel/wake/metrics/events hooks) with bounded history,
cleanup and SSR-safe initial rendering, plus a demo `/voice` page exercising all
three modes locally and against a configured SAP server with wake/quiet
settings, microphone indicator, transcript/turn display and measurement
readout. Add the voice measurement runbook and update voice-session docs.
