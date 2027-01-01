# Voice session core and push-to-talk (#189, first stacked unit)

- **Entry boundaries**: `src/voice-types.ts` holds the neutral transcriber and
  event types; `src/voice-core.ts` is the pure state machine/PTT turn logic
  (imports only those types, no local/server implementation); `src/voice.ts`
  owns browser microphone/capture/visibility lifecycle and re-exports
  `createVoiceSession`. `src/voice-local.ts` wraps #188 `LocalTranscriber`
  (exported from main and `/local`); `src/voice-server.ts` depends on
  `RecordingsClient` and is exported from main only. The `/local` bundle guard
  now forbids `voice.ts`, `voice-core.ts`, and `voice-server.ts` and expects the
  local adapter export.
- **Server adapter uses the recordings pipeline**: the sap server has no
  standalone short-audio STT endpoint, so `createServerVoiceTranscriber` encodes
  the full-pass PCM as 16 kHz mono 16-bit WAV, creates a checksummed upload
  recording, uploads/finalizes via `RecordingUploader`, polls `client.get()` for
  a final part transcript (forwarding `snapshot.provisional` text if present),
  and deletes the temporary recording by default; failed snapshot/part statuses
  reject immediately as `transcription-failed`. Cancellation passes an
  `AbortSignal` through uploader/polling and deletes the recording on failure.
  Making that privacy-safe required an abort path in `RecordingUploader` and
  `DeliveryManager`: abort is checked before staging/delivery, `abort()` drops
  queued chunks without `stop()`'s flush/drain wait, and `dispose()` now aborts
  and clears the local durable session instead of flushing pending chunks.
  Local PTT uses `LocalTranscriber.transcribeStream` for live partials during
  the hold and `transcribe()` for the full pass on release.
- **Pre-roll and tap rejection**: while `listening`, the core only keeps a
  bounded local pre-roll ring buffer; no frames reach a transcriber or server.
  Live streaming starts only after `minPressMs`, so an accidental tap never
  starts live streaming nor a full pass/upload. On release, frames keep
  appending for `releaseTailMs`; the full-pass audio contains pre-roll + hold +
  release tail, and the live stream is aborted before the full pass so a slow
  live pass cannot delay the final transcript.
- **Microphone lifecycle**: `getUserMedia` is requested once with explicit
  `echoCancellation`, `noiseSuppression`, and `autoGainControl: true`; mode
  switches and live `devicechange` events keep the current live stream.
  Muting stops tracks (and capture) immediately; unmuting reacquires. An ended
  track reports `device-unplugged`; a later `devicechange` or `recover()`
  reacquires. Async microphone operations carry an operation epoch and are
  re-checked after every `await`; mute/stop/close during a pending permission
  prompt, concurrent `start()` calls, and hidden unmute all discard stale
  streams instead of leaking a live track. Hidden/frozen/pagehide cancels an
  active turn without sending, pauses capture, and reports `page-suspended`;
  visible/pageshow resumes or reacquires (initial hidden/unmute does not acquire
  a microphone until visible). Browser background-tab suspension remains a
  platform limitation documented in `docs/voice-session.md`.
- **Test seams**: `createVoiceSession` accepts injected `mediaDevices`,
  `createCapture`, `visibility`, and `scheduler`. Unit tests exercise the whole
  browser wrapper without a real mic or AudioContext; Playwright's
  `voice.spec.ts` (Chromium) uses the harness fake oscillator stream, patches
  `getUserMedia` to capture constraints, and injects a final transcript into the
  mock server via `/__recordings/{id}/transcript` for the server-adapter PTT
  flow.
- **Remaining unverified**: physical-device permission prompts, hardware
  unplug/device switching, real phone/desktop background suspension, and real
  local/server microphone latency/accuracy remain tracked on #189; automated
  checks use injected events and synthetic fake streams. Conversation,
  interruptions, always-on/wake phrase, TTS, React hooks, and the demo app are
  intentionally not in this unit.
