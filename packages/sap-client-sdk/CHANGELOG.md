## 0.1.1 (2027-01-01)

### Features

- Add caller-language speech segments with pause-preferred chunk cuts.
- Derive review confidence and flags from model capabilities.
- Add word-level timing contracts to processing, the API, and SDK schemas.
- Add validated expected-language policy handling, transcript evidence and review flags, and regenerated API SDKs.
- Add a second speech check over audio uncovered by the initial loudness windows.
- Detect and filter invented streaming transcript text and report audit removal counts.
- Add caller-declared local/remote track relationships and conservative post-transcription echo detection that hides marked utterances by default while exposing them with `include_echo=true`.
- Add a catalog-driven direct model asset resolver for pinned public hosts (with gzip verification, custom mirrors/fallback, Cache Storage/offline reuse, opt-in persistence, 429 retry, clear errors, and licence/attribution metadata), generate the SDK catalog from the JSON configs with drift tests, and pin tinyasr model downloads to Hugging Face commit 0b8ad96 including tinylid.
- Add on-device and swappable speech synthesis: neutral `SpeechSynthesizer`/`SpeechChunk`/`VoiceInfo` contracts, a lazy `SpeechRegistry` with language selection, explicit-model priority, licence gating, custom engines, `prefetchVoices`, and a server-free `/local` export; pinned Phonon 31M English as the provisional default via `phonon-tts@0.10.2` in a Web Worker with SHA-256-verified #187 assets, Cache Storage offline prefetch, opt-in WebGPU, and streamed sentence text; configurable Markdown/code/link/emoji cleanup and abbreviation/decimal-safe sentence chunking; a gapless Web Audio `SpeechPlayer` with pause/fade/immediate stop, autoplay-blocked state, and sentence-accurate heard text; plus root-only SAP server `/v1/tts` and clearly caveated browser `speechSynthesis` adapters. Extend the generated model catalog from `config/tts-models.json` with per-voice licence/attribution metadata.
- Add the named `moonshine` multilingual local TTS model (`@moonshine-ai/moonshine-wasm@0.1.6`) with Moonshine/Kokoro French, Spanish, Italian, and Brazilian Portuguese voices, selected automatically for those languages while Phonon stays the English default. Pin every Kokoro model/voice/pronunciation asset (including the audited MIT/Apache-2.0 pronunciation dictionaries and SIWIS CC BY 4.0 credit for the French `ff_siwis` voice) in the generated catalog with licence/attribution/source metadata, SHA-256 verification, offline prefetch/cache, lazy runtime loading, cancellation, and cleanup. Extend catalog configs with asset roles/languages/sources and fail generation on missing TTS licence metadata; document that English (CMUdict BSD-2-Clause + unclear OOV model licence), Japanese, Mandarin, and Hindi are not offered. All Moonshine candidate defaults are provisional pending listening approval.
- Add app-scoped privacy export/deletion and configurable retention policies.
- Add browser recording capabilities with bearer HTTP upload/download, first-message single-use WebSocket authentication, hashed rotating reconnect tokens, and scoped revocation/suspension/session-closure handling.
- Validate Moonshine and Parakeet real-weight browser inference, use Parakeet's `webgpu-hybrid` backend for WebGPU, and allow self-hosted ONNX Runtime Web WASM paths.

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

#### Add conversation mode to `createVoiceSession`: local speech detection with

pre-roll starts turns, and turns end on configurable silence plus streaming
end-of-turn scores with a fallback wait and hard longest wait (silence-only for
server/non-EOU transcribers). `voice.speak()` integrates any
`SpeechSynthesizer` with the shared `SpeechPlayer`, propagates cancellation
through per-turn `AbortSignal`s, reports sentence-accurate `heardText` and
`spokenText`, and emits `interrupted` with spoken/heard text.

Add barge-in that pauses playback immediately on speech and only stops/cancels
the reply once speech is sustained and not echo/backchannel, resuming from the
paused point for false alarms; configurable short-reply/backchannel handling
that emits `backchannel` without cancelling replies or becoming turns; and a
configurable transcript-based echo check alongside the required echo-cancellation
constraints. Extend `SpeechPlayer` with `spokenText` and include fully played
sentence groups in heard text when stopped across sentence boundaries; support
pause while loading and optional external synthesizer `pause`/`resume`/
`spokenText` hooks (implemented by the browser speechSynthesis adapter).

#### Add the shared voice-session core and push-to-talk mode: `createVoiceSession`

with explicit `state-change`, `transcript`, `turn`, and `error` events; shared
modes/states; single microphone acquisition with explicit echo cancellation,
noise suppression, and auto-gain constraints; stream reuse across mode changes;
device unplug/change and page-suspension errors with recovery; hold/toggle push
to talk with pre-roll, release tail, tap rejection, cancellation, and full-pass
transcription on release; mute stopping microphone tracks; and injectable
transcriber adapters for local transcription (`createLocalVoiceTranscriber`)
and sap-server transcription (`createServerVoiceTranscriber`).

#### Add per-tenant budget alert defaults, active/inactive thresholds, once-per-period

coalesced email and webhook alerts, limit-reached notices, alert history, public and
admin APIs, OpenAPI/SDK clients, and webhook events.
