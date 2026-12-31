# Client voice sessions: state machine and push-to-talk

`@sam-audio/client-sdk` exposes a neutral voice-session state machine
(`createVoiceSession`) with push-to-talk as the first mode. Conversation,
always-on/wake phrase, TTS, and the demo app stack on later units; the shared
modes, states, events, and transcriber adapter interfaces are already in place.

## Usage

```ts
import {
  createLocalVoiceTranscriber,
  createServerVoiceTranscriber,
  createVoiceSession,
  RecordingsClient,
  SdkTransport,
} from "@sam-audio/client-sdk";
import { createLocalTranscriber } from "@sam-audio/client-sdk/local";

// Local transcription (from #188); no audio or text leaves the device.
const local = await createLocalTranscriber({ language: "en" });
const transcriber = createLocalVoiceTranscriber(local);

// Or sap-server transcription (full pass via a temporary upload recording).
// const transcriber = createServerVoiceTranscriber(
//   new RecordingsClient(new SdkTransport({ baseUrl: "https://sap.example.com" })),
// );

const voice = createVoiceSession({
  mode: "push-to-talk",
  transcriber,
  activation: "hold", // or "toggle"
  preRollMs: 300,
  releaseTailMs: 250,
  minPressMs: 150,
});

voice.on("state-change", ({ state, previous }) => renderState(state));
voice.on("transcript", ({ text, final }) => renderTranscript(text, final));
voice.on("turn", ({ text }) => handleTurn(text));
voice.on("error", (error) => showError(error.code, error.message));

await voice.start();

// Hold activation:
button.onpointerdown = () => voice.pressPushToTalk();
button.onpointerup = () => voice.releasePushToTalk();
// Toggle activation: press (or click) calls pressPushToTalk(), which toggles
// on the second press; releasePushToTalk() is ignored in toggle mode.
// Ignore the next accidental tap or cancel an active turn:
voice.cancel();

// Mute stops the microphone track immediately; unmute reacquires it.
await voice.mute();
await voice.unmute();

await voice.close(); // stops tracks/capture, clears timers/listeners, closes adapter
```

`activation: "toggle"` makes `pressPushToTalk()` toggle on/off; `togglePushToTalk()`
always toggles explicitly. `releasePushToTalk()` only ends hold-mode turns.

## Modes, states, and events

Modes: `push-to-talk` (implemented), `conversation`, and `always-on` (reserved
for later units). Switching modes with `setMode()` keeps the current microphone
stream and capture graph, so permission is not requested again.

Shared states: `idle`, `listening`, `user-speaking`, `thinking`,
`agent-speaking`, `muted`, and `error`. Every transition emits `state-change`
with `{ state, previous, mode }`. Other events:

- `transcript` `{ text, final, update? }` — live partial text as soon as a live
  update is available, then the final full-pass text.
- `turn` `{ text, final: true, result }` — one completed push-to-talk turn from
  the full-pass transcription.
- `error` — a `VoiceSessionError` with a stable `code`, message, and
  `recoverable` flag. The session also enters `error` state.

`agent-speaking` is part of the shared state model for later conversation/TTS
work; push-to-talk does not enter it.

## Push-to-talk behavior

- **Pre-roll**: while `listening`, PCM frames are kept in a bounded local ring
  buffer (`preRollMs`, default 300 ms). Nothing is sent to a transcriber or
  server before the user starts a push-to-talk interaction.
- **Tap rejection**: presses shorter than `minPressMs` (default 150 ms) are
  ignored before live transcription starts, so accidental taps produce no
  streaming and no full pass.
- **Live text**: after `minPressMs`, frames are streamed to
  `transcriber.transcribeStream()` when the adapter supports it; text is emitted
  immediately as `transcript` events.
- **Release tail**: after release the microphone keeps appending frames for
  `releaseTailMs` (default 250 ms), so the last word is not cut off. The live
  stream is then stopped and the complete turn audio (pre-roll + press + tail)
  is transcribed with `transcriber.transcribe()` for final accuracy.
- **Cancel**: `cancel()` aborts the live stream and any full-pass/upload in
  flight, discards the turn, emits no `turn`, and returns to `listening`.
  Cancelling before the release tail finishes sends nothing to the server.
- **Mute**: enters `muted`, cancels an active turn, and calls `stop()` on the
  microphone track (and stops PCM capture). `unmute()` acquires a fresh stream
  and returns to `listening`.
- **Close**: cancels timers/turns, removes visibility/device/track listeners,
  stops tracks and capture, and calls `transcriber.close?.()`.

## Microphone lifecycle and errors

`start()` requests `getUserMedia` once with explicit constraints:

```ts
{
  video: false,
  audio: {
    echoCancellation: true,
    noiseSuppression: true,
    autoGainControl: true,
  },
}
```

The stream is preserved across `setMode()` calls. Error codes and recovery:

- `permission-denied` — the user/browser denied microphone access. Allow access
  and call `start()` or `recover()` again.
- `no-microphone` — no audio input device/track was found. Connect a microphone
  and retry.
- `microphone-unavailable` / `microphone-unsupported` — the device is
  busy/unreadable or the browser has no `getUserMedia`.
- `device-unplugged` — an active track ended. On a `devicechange` event (or via
  `recover()`), the session acquires a replacement stream and resumes
  `listening`; an active live stream is preserved while its track remains live.
- `page-suspended` — the page became hidden/frozen or fired `pagehide`. The
  active turn is cancelled without sending, capture is paused, and the session
  enters `error`. When the page is visible/resumed again, capture resumes (or a
  stopped track is reacquired) and the session returns to `listening`.
- `transcription-failed` — the adapter's full pass failed; the session enters
  `error` with the adapter message. `recover()` (or `start()`) retries after a
  transient failure.

Browsers suspend background tabs, especially on phones, and may suspend audio
contexts or `getUserMedia` tracks. Reliable background/always-on listening
requires a desktop or native app; this unit cancels active turns and reports
`page-suspended` instead of pretending capture continued.

## Adapters

`VoiceTranscriber` is injected into the core so `voice-core.ts` has no local or
sap-server implementation imports:

```ts
interface VoiceTranscriber {
  readonly supportsStreaming?: boolean;
  transcribe(audio, options?): Promise<{ text: string; ... }>;
  transcribeStream?(frames, options?): AsyncIterable<{ text: string; ... }>;
  close?(): Promise<void> | void;
}
```

- `createLocalVoiceTranscriber(localTranscriber)` (exported from the main entry
  and `/local`) wraps `LocalTranscriber` from #188: live partials via
  `transcribeStream`, final accuracy via the full `transcribe` pass.
- `createServerVoiceTranscriber(client, options?)` (main entry only) encodes a
  16-bit mono PCM WAV full pass, creates an upload recording with an exact
  checksum/size, uploads/finalizes it, polls the final transcript (and emits
  provisional text if the server provides it), and deletes the temporary
  recording afterwards by default (`deleteAfterTranscription: false` keeps it).
  Failed recording/part statuses reject promptly as `transcription-failed`;
  cancellation aborts uploader delivery without flushing pending chunks and
  deletes the recording. The sap server has no standalone short-audio STT
  endpoint today, so push-to-talk full passes use the existing recordings
  pipeline.

The `/local` bundle guard forbids `voice.ts`, `voice-core.ts`, and
`voice-server.ts`; the local adapter imports only types and local transcription.

## Automated checks

Unit tests (`tests/voice.test.ts`) cover state transitions and explicit events,
hold/toggle activation, pre-roll and release-tail audio in the full pass, tap
rejection, stream reuse across mode changes, permission/no-microphone/unplug/
devicechange/page-suspension errors and recovery, no sends before activation,
cancel without upload, muting stopping tracks, local and server adapter PTT, and
cleanup on close. Playwright (`tests/browser/voice.spec.ts`, Chromium) exercises
real browser PCM capture with the local adapter and the sap-server adapter
against the mock server, including constraints, upload/finalize, final text,
deletion, and track cleanup.

### Unverified / manual validation still tracked on #189

- Real microphone permission prompts, OS-level device unplug/switch behavior,
  and headset/hardware mute interactions on physical devices.
- Page suspension/background-tab behavior on phones and desktop browsers beyond
  injected visibility events, including browser AudioContext suspension.
- Real local tinyasr full-pass/live latency and accuracy with push-to-talk on
  physical microphones, and real sap-server worker latency/quality for PTT.
- Conversation, interruption/barge-in, always-on/wake phrase, TTS, React hooks,
  and the demo app (later stacked units).
