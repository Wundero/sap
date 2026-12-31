# Client voice sessions: push-to-talk, conversation and always-on

`@sam-audio/client-sdk` exposes a neutral voice-session state machine
(`createVoiceSession`) with push-to-talk, conversation and always-on modes.
The React package (`@sam-audio/client-sdk-react`) provides hooks for the
session and its events, and the demo app's `/voice` page exercises all three
modes end to end. Sensor, battery and echo acceptance measurements on physical
devices are tracked separately in
[the voice measurement runbook](voice-measurement-runbook.md).

## Usage

```ts
import {
  createSpeechRegistry,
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

// Any SpeechSynthesizer works: local Phonon/Moonshine (via SpeechRegistry),
// sap-server `/v1/tts`, browser speechSynthesis, or a custom adapter.
const speaker = await createSpeechRegistry().load({ language: "en" });

const voice = createVoiceSession({
  mode: "conversation", // "push-to-talk", "conversation", or "always-on"
  transcriber,
  speaker,
  activation: "hold", // push-to-talk: "hold" or "toggle"
  // Always-on options:
  // wakePhrase: "hey sap", // optional; matched locally before server STT
  // wakeDetector: createLocalVoiceTranscriber(await createLocalTranscriber({ language: "en" })),
  // wakeQuietMs: 15_000, // return to waiting after this quiet period
  preRollMs: 300,
  silenceMs: 700,
  endOfTurnThreshold: 0.5,
  endOfTurnWaitMs: 800,
});

voice.on("state-change", ({ state, previous }) => renderState(state));
voice.on("wake", ({ waiting, awake, phrase, reason, text }) =>
  renderWake({ waiting, awake, phrase, reason, text }),
);
voice.on("transcript", ({ text, final }) => renderTranscript(text, final));
voice.on("turn", async ({ text, signal }) => {
  await voice.speak(agent.reply(text, { signal })); // a string or stream of text
});
voice.on("interrupted", ({ spokenText, heardText, reason }) =>
  agent.truncate(heardText),
);
voice.on("backchannel", ({ text, overAgent }) => showAcknowledgement(text));
voice.on("error", (error) => showError(error.code, error.message));

await voice.start();
renderMicrophone({ listening: voice.getState().listening, muted: voice.getState().muted, wake: voice.getState().wake });
// Measurement counters for the current session:
const metrics = voice.getMetrics();
// Manual wake evaluation feedback:
voice.recordWakeOutcome("miss"); // or "false-accept"

// Push-to-talk hold activation:
button.onpointerdown = () => voice.pressPushToTalk();
button.onpointerup = () => voice.releasePushToTalk();
// Toggle activation: press calls pressPushToTalk(), which toggles on the
// second press; releasePushToTalk() is ignored in toggle mode.
voice.cancel();

await voice.mute(); // stops the microphone track and active playback
await voice.unmute();
await voice.close();
```

`voice.speak(text, options?)` resolves with
`{ spokenText, heardText, interrupted }`; `options` accepts `voice`, `language`,
`cleanup`, and an optional cancellation `signal`. The session also exposes the
latest `heardText` and `spokenText` in `getState()`.

## Modes, states, and events

Modes: `push-to-talk`, `conversation`, and `always-on`. Switching modes with
`setMode()` keeps the current microphone stream and capture graph, so
permission is not requested again. Switching away from conversation or
always-on stops active playback with reason `mode-change` and aborts the active
turn reply signal. Switching into wake-gated always-on without a local
detector throws `wake-detector-required` and leaves the mode unchanged.
Push-to-talk invariants are unchanged: hold/toggle, pre-roll, release tail, tap
rejection, cancel, and full-pass transcription.

Shared states: `idle`, `listening`, `user-speaking`, `thinking`,
`agent-speaking`, `muted`, and `error`. Every transition emits `state-change`
with `{ state, previous, mode }`. `getState()` also exposes `listening` (true
while microphone capture is live, including always-on waiting for a wake
phrase) and `wake` `{ waiting, awake, phrase }` so an app can always show
whether the microphone is on, muted, and listening for a wake phrase.

Events:

- `transcript` `{ text, final, update? }` — live partial text as soon as a live
  update is available, then the final full-pass text.
- `turn` `{ text, final: true, result, signal }` — one completed user turn from
  the full-pass transcription. `signal` is aborted when the reply for that turn
  is interrupted, cancelled, muted, closed, or superseded by a mode change.
- `interrupted` `{ spokenText, heardText, reason }` — emitted when an active
  reply is stopped before it finishes. `reason` is `barge-in`, `cancelled`,
  `mode-change`, `muted`, `wake-timeout`, or `closed`. `heardText` contains
  completed sentences actually heard; `spokenText` contains text handed to
  playback (including a sentence still playing).
- `backchannel` `{ text, overAgent }` — emitted for short replies such as
  `mm-hm` that are deliberately not sent as turns or final transcript history.
- `wake` `{ waiting, awake, phrase, reason, text? }` — emitted for always-on
  wake gating: `start`, `phrase` (with the local detector transcript that
  matched), `quiet-timeout`, `mode-change`, `muted`, `stopped`, `error`, or
  `closed`.
- `error` — a `VoiceSessionError` with a stable `code`, message, and
  `recoverable` flag. The session also enters `error` state.

Typical conversation transitions:

- `listening -> user-speaking -> thinking -> agent-speaking -> listening`
  when a turn triggers `voice.speak()`.
- `user-speaking -> thinking -> listening` when a turn has no spoken reply.
- `agent-speaking -> user-speaking` on a confirmed barge-in, then
  `user-speaking -> thinking -> ...` for the new user turn.
- `agent-speaking -> user-speaking -> agent-speaking` for a false-alarm
  interruption, echo, or short backchannel, while playback resumes from the
  paused point.

## Always-on behavior

Always-on runs the local RMS speech gate continuously and only transcribes
during detected speech; it never starts the full transcriber while idle.

- **No wake phrase**: every speech utterance becomes a conversation turn (same
  pre-roll, silence/EOU ending, barge-in, backchannels and echo handling as
  conversation mode) until stopped. The wake status reports
  `{ waiting: false, awake: true, phrase: null }`.
- **Wake phrase**: while waiting, speech utterances are gathered locally and
  transcribed only by the local wake detector (full pass, no live streaming).
  The configured wake phrase is passed as a per-call transcription context term
  (`terms: [wakePhrase]`), including through `createLocalVoiceTranscriber` to
  tinyasr. Bounded pre-roll keeps first words when speech starts. If the
  normalized detector transcript contains the phrase, the session emits `wake`
  with `reason: "phrase"` and switches to conversation behavior using the main
  transcriber. Pre-wake audio and text are never emitted as `transcript`/`turn`
  events and are never sent to the main transcriber.
- **Quiet period**: after waking, conversation stays awake until `wakeQuietMs`
  (default `15_000`). The timer starts at wake and resets when a user turn
  starts or a new agent reply starts (`speak()`); it is not refreshed by
  playback progress, so an agent reply still playing when the period elapses is
  stopped with `interrupted.reason: "wake-timeout"` and its reply signal is
  aborted. In-flight turns are cancelled, and the session returns to waiting
  (`wake` event `reason: "quiet-timeout"`). Setting `wakeQuietMs: 0` disables
  the automatic sleep.
- **Privacy invariant**: before the wake phrase, audio and text must not leave
  the device or be saved. The local gate only holds bounded PCM in memory and
  calls the local wake detector. Wake-gated always-on therefore fails
  configuration explicitly with `VoiceSessionError` code
  `wake-detector-required` when neither `wakeDetector` nor `transcriber`
  declares `local: true`; `createServerVoiceTranscriber` declares `local:
  false`. To use a SAP server after the wake phrase, supply a local
  `wakeDetector` (for example the local tinyasr adapter) alongside the server
  `transcriber`; only post-wake utterances are uploaded. The session never
  silently streams pre-wake audio to a server.

```ts
const localTranscriber = createLocalVoiceTranscriber(
  await createLocalTranscriber({ language: "en" }),
);
const serverTranscriber = createServerVoiceTranscriber(recordings);
const voice = createVoiceSession({
  mode: "always-on",
  transcriber: serverTranscriber, // used only after wake
  wakeDetector: localTranscriber, // local, privacy-preserving gate
  wakePhrase: "hey sap",
  wakeQuietMs: 15_000,
});
```

### Microphone clarity, mute and resources

- `getState().state`, `getState().listening`, `getState().muted`,
  `getState().wake` and `state-change` / `wake` events let apps always display
  whether the microphone is on, muted, waiting for a wake phrase, awake, or
  unavailable. Muting stops the microphone track and PCM capture; unmuting
  reacquires a stream (browsers retain the permission grant, so there is not a
  fresh prompt in the common case). Mode changes reuse the stream without
  another `getUserMedia` call.
- Idle waiting does not run the main transcriber. Utterance/turn, pre-roll,
  pending-barge, recent-speech and live-stream buffers are bounded and cleared
  after every turn/wake cycle; timers and listeners are released on close and
  never accumulate per cycle. A bounded long-cycle unit test covers wake,
  turn, reply and quiet-timeout cycles for timers, listeners, buffers and
  recent-speech entries.

### Measurement and instrumentation

`voice.getMetrics()` returns a snapshot suitable for manual device runs:

- Wake counters: `wakeAttempts`, `wakeDetections`, `wakeFalseAccepts`,
  `wakeMisses` (record operator feedback with `voice.recordWakeOutcome(
  "false-accept" | "miss")`), `wakeDetectorCalls`, `lastWakeDetectionLatencyMs`.
- Turn/barge-in latency: `turnCount`, `bargeInCount`, `lastTurnLatencyMs`,
  `lastBargeInPauseLatencyMs`, `lastBargeInConfirmLatencyMs`.
- Text and calls: `transcriberCalls`, `transcriptEvents`, `heardText`,
  `spokenText` (also in `getState()` and `interrupted` events).
- Resource cleanup: `pendingTimers`, `activeTranscriptions`,
  `bufferedAudioSamples`, `recentSpeechEntries`, `listenerCount`,
  `mediaDeviceListenerCount`, `microphoneActive`, `activeTrackCount`.

Automated tests cover the counters structurally; real-device latency, battery,
memory and multi-hour wake accuracy measurements are manual and must be
reported only when actually run (see
[the voice measurement runbook](voice-measurement-runbook.md)).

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
  flight, stops active playback, discards the turn, emits no `turn`, and returns
  to `listening`. Cancelling before the release tail finishes sends nothing to
  the server.
- **Mute**: enters `muted`, stops active playback, cancels an active turn, and
  calls `stop()` on the microphone track (and stops PCM capture). `unmute()`
  acquires a fresh stream and returns to `listening`.
- **Close**: cancels timers/turns/speech, removes visibility/device/track
  listeners, stops tracks and capture, and closes the transcriber, player, and
  speaker.

## Conversation behavior

Conversation is local speech detection plus the same full-pass transcription
and injectable transcriber adapters as push-to-talk:

- **Speech starts a turn**: listening PCM frames go into the bounded pre-roll
  buffer. Frames with RMS energy at or above `speechThreshold` (default `0.02`)
  accumulate for `speechStartMs` (default 120 ms) before a turn starts, so the
  first words are not cut off (pre-roll + onset frames are included in the
  turn). A turn transitions to `user-speaking` and streams live updates when
  the transcriber supports streaming.
- **End of turn**: a turn ends after at least `silenceMs` (default 700 ms) of
  trailing silence **and** an end-of-turn score of at least
  `endOfTurnThreshold` (default 0.5) when the streaming model provides one
  (`endOfTurn`/`endOfTurnProbability`). If the model provides no score, or the
  score stays below threshold, the turn waits up to `endOfTurnWaitMs` (default
  800 ms) after silence and then ends anyway. Transcribers without end-of-turn
  scores (for example `createServerVoiceTranscriber`) end on silence alone.
  `maxTurnMs` (default 30 s) is the hard longest wait for a turn even while the
  user keeps talking.
- **Final accuracy**: on end of turn the live stream is stopped and the complete
  turn audio (pre-roll + speech + trailing silence) is transcribed with
  `transcriber.transcribe()`; the final `transcript` and `turn` are emitted
  after that full pass. Local tinyasr streams EOU scores through
  `createLocalVoiceTranscriber`; the server adapter enforces a 120 s poll
  timeout and deletes its temporary upload recording as before.
- **Speaking replies**: handle `turn` by calling `voice.speak(textOrStream)`.
  This plays through the shared `SpeechPlayer` with the session's
  `SpeechSynthesizer` (injected custom, local registry/Phonon/Moonshine,
  sap-server `/v1/tts`, or browser `speechSynthesis`). The turn signal is
  aborted on interruption/cancellation/new turn/mode change, so an app can pass
  it to its reply generator (`agent.reply(text, { signal })`); `speak()` is
  rejected while a user turn is active or muted/error, and playback also stops
  if the synthesizer stream ignores the signal. `speak()` resolves with
  spoken/heard text and whether it was interrupted; normal completion returns
  to `listening`. Browser/external synthesizers can implement the optional
  `pause()`/`resume()` hooks (used by `createBrowserSpeechSynthesizer`) and the
  optional `spokenText` getter so barge-in pauses browser speech and reports
  the sentence currently being spoken; `SpeechPlayer.pause()` also takes
  effect while audio is still in the `loading` state and defers scheduled
  chunks until resume.

### Interruptions and barge-in

- While `agent-speaking`, the first speech-like frame over `speechThreshold`
  pauses playback immediately (`SpeechPlayer.pause()`), so audio stops without
  waiting for transcript confirmation. No reply cancellation or `interrupted`
  event happens yet.
- Speech must stay voiced for `speechStartMs` to enter `user-speaking` and for
  `bargeInConfirmMs` (default 250 ms) with non-backchannel, non-echo transcript
  evidence before barge-in is confirmed. Only then is playback stopped
  (`SpeechPlayer.stop()`), the active reply's turn signal aborted, and
  `interrupted` emitted with sentence-accurate `heardText`/`spokenText`.
- Short coughs, typing clicks, and background noise do not meet the confirm
  window / speech thresholds. Playback calls `resume()` and continues from the
  paused point, without stopping the reply or emitting `turn`/`interrupted`.
- Live partials that match recent agent speech are treated as possible echo
  and held: they do not confirm barge-in, and if later words diverge the full
  utterance is evaluated again; if the whole utterance still matches, playback
  is resumed and no turn is emitted. Live partials that look like a
  backchannel/prefix are held the same way.
- For transcribers without live streaming (such as the sap-server adapter), the
  candidate audio is collected while playback is paused, transcribed at the
  candidate's end, and only then classified as echo, backchannel, false alarm,
  or genuine barge-in. Confirmed genuine speech stops the reply and emits its
  turn; echo/backchannel/false alarm resumes playback. External/browser speech
  is paused with its own `speechSynthesis.pause()`/`resume()` hooks and
  cancelled on confirmed barge-in.
- All thresholds (`speechThreshold`, `speechStartMs`, `bargeInConfirmMs`,
  `silenceMs`, `endOfTurnThreshold`, `endOfTurnWaitMs`, `maxTurnMs`,
  `backchannelMaxMs`, echo options) are configurable in `VoiceSessionOptions`.
  The unit tests measure the pause call latency on the barge-in speech frame
  and assert it stays under 5 ms (measured synchronously in Bun); the Chromium
  browser test measures the same pause latency with real Web Audio and asserts
  under 50 ms.

### Short replies and backchannels

Short replies such as `mm-hm`, `uh-huh`, `mm`, `yeah`, `okay`, `right`,
`got it`, and `i see` are handled separately, both over an agent reply and when
listening:

- When the utterance's speech duration is at most `backchannelMaxMs` (default
  1200 ms) and its normalized transcript matches a configured phrase
  (`backchannels`, default list above; pass `false` to disable), the session
  emits `backchannel` `{ text, overAgent }`.
- It does **not** emit `turn` or final `transcript`, so it does not become
  agent history. If it happened over a reply, playback resumes from the paused
  point instead of cancelling the answer. Live partials that are a backchannel
  or prefix of one are held rather than emitted; if speech continues into a
  longer genuine utterance it becomes a normal turn.
- The default list is English-focused and intentionally configurable for other
  languages/phrases.

### Echo suppression

Microphone acquisition keeps the explicit required constraints
(`echoCancellation`, `noiseSuppression`, and `autoGainControl` all true).
Browser echo cancellation varies by device and speaker, so conversation adds a
second transcript-based check:

- Recently spoken agent text (current `SpeechPlayer.spokenText`/speech input and
  completed replies within `echoSuppressionWindowMs`, default 5000 ms) is
  compared with incoming transcript text. Inputs with at least `echoMinWords`
  (default 2) words whose best same-length window similarity is at least
  `echoSimilarityThreshold` (default 0.8) are treated as agent echo: they are
  ignored as a user turn and do not confirm barge-in, and a paused reply resumes.
- This check is configurable (`echoSuppression: false`,
  `echoSuppressionWindowMs`, `echoSimilarityThreshold`, `echoMinWords`) and
  only applies while text is recent/active. Partial matches are held rather
  than immediately discarding the utterance, so a genuine reply that starts
  with the same words and then diverges still interrupts; full-pass final text
  decides when the utterance ends. Genuine new user speech without a close
  match is delivered normally; tests cover echo, partial-prefix divergence,
  and genuine interruption.
- This second check is not a substitute for real speaker/headphone testing.
  Physical-device speaker, headphone, and phone echo behavior across Chromium,
  Firefox, and WebKit remains pending manual validation tracked on #189, as
  does real-microphone local/server latency/accuracy.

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
- `page-suspended` — the page became hidden/frozen or fired `pagehide`. Active
  turns/speech are cancelled, capture is paused, and the session enters `error`.
  When the page is visible/resumed again, capture resumes (or a stopped track is
  reacquired) and the session returns to `listening`.
- `transcription-failed` — the adapter's full pass (or local wake detector)
  failed; the session enters `error` with the adapter message. `recover()` (or
  `start()`) retries after a transient failure.
- `speech-failed` — `voice.speak()` was called without a speaker, while muted,
  in an error state, during an active user turn, or while always-on is waiting
  for its wake phrase, or the synthesizer/player failed (the session enters
  `error`).
- `wake-detector-required` — wake-gated always-on was configured or switched
  to without a local detector (`local: true`). No audio was sent or saved.

Browsers suspend background tabs, especially on phones, and may suspend audio
contexts or `getUserMedia` tracks. Reliable background/always-on listening
requires a desktop or native app; this unit cancels active turns/speech and
reports `page-suspended` instead of pretending capture continued.

## Adapters

`VoiceTranscriber` is injected into the core so `voice-core.ts` has no local or
sap-server implementation imports:

```ts
interface VoiceTranscriber {
  readonly supportsStreaming?: boolean;
  readonly supportsEndOfTurn?: boolean;
  /** True when audio/text stays on-device; required for wake detection. */
  readonly local?: boolean;
  transcribe(audio, options?): Promise<{ text: string; ... }>;
  transcribeStream?(frames, options?): AsyncIterable<{ text: string; ... }>;
  close?(): Promise<void> | void;
}
```

`VoiceTranscribeOptions` accepts `terms?: readonly string[]` (used to pass the
wake phrase); `LocalTranscribeOptions` accepts per-call `terms` that tinyasr
applies to that call's session/file context.

- `createLocalVoiceTranscriber(localTranscriber)` (exported from the main entry
  and `/local`) wraps `LocalTranscriber` from #188: live partials and tinyasr
  end-of-turn scores via `transcribeStream`, final accuracy via the full
  `transcribe` pass, `supportsEndOfTurn: true`, `local: true`, and forwards
  per-call `terms`.
- `createServerVoiceTranscriber(client, options?)` (main entry only) encodes a
  16 kHz mono 16-bit PCM WAV full pass, creates an upload recording with an
  exact checksum/size, uploads/finalizes it, polls the final transcript (and
  emits provisional text if the server provides it), and deletes the temporary
  recording afterwards by default. It declares `local: false`, has no
  streaming/EOU score (`supportsEndOfTurn: false`), so conversation uses
  silence detection and transcribes the candidate before barge-in
  classification. It can be used in always-on only without a wake phrase, or
  with a separate local `wakeDetector`. Failed recording/part statuses reject
  promptly as `transcription-failed`; cancellation aborts uploader delivery
  without flushing pending chunks and deletes the recording.

For speech, `voice.speak()` accepts any `SpeechSynthesizer` in
`VoiceSessionOptions.speaker`; `SpeechPlayer` handles gapless Web Audio
playback, pause/resume (including loading-state pause and optional external
speaker pause/resume hooks), stop, and sentence-accurate
`heardText`/`spokenText`.
The `/local` bundle guard forbids `voice.ts`, `voice-core.ts`, and
`voice-server.ts`; speech modules import local types from `local-engine.ts` so
the `/local` build remains server-free. The combined `/local` bundle (local
transcription + local speech) is guarded at 256 KiB raw / 64 KiB gzipped.

## React hooks

`@sam-audio/client-sdk-react` adds:

- `useVoiceSession(optionsOrSession, handlers?, settings?)` — owns/closes a
  session created from `VoiceSessionOptions`, or binds to a supplied
  `VoiceSession` without closing it. Returns state, listening/wake status,
  transcript, bounded turns/interruptions/backchannels/wake-history, metrics,
  actions (`start`, `stop`, `mute`, `unmute`, `recover`, `cancel`, `setMode`,
  `speak`, push-to-talk press/release/toggle, `recordWakeOutcome`), and cleanup
  on unmount. `autoStart` is client-only.
- `useVoiceSessionState(session)`, `useVoiceTranscript(session)`,
  `useVoiceTurns(session)`, `useVoiceInterruptions(session)`,
  `useVoiceBackchannels(session)`, `useVoiceWake(session)`,
  `useVoiceMetrics(session, intervalMs?)`, and `useVoiceEvents(session,
  handlers)` for granular composition. All subscriptions unsubscribe on
  unmount, state/history updates are bounded, and hooks render SSR-safe initial
  snapshots without touching `window` or requesting a microphone.

## Demo app

The demo app's `/voice` page exercises push-to-talk, conversation and
always-on end to end:

- On-device transcription needs no SAP server; a configured SAP server source
  is also available. Server + wake phrase automatically loads a local detector
  (or configuration fails explicitly if none can be created).
- Mode buttons call `setMode()` on the same session so switching modes does
  not request microphone permission again; wake phrase/quiet settings are
  editable before preparing.
- Shows microphone/state/wake status, latest transcript, turns, interruptions,
  wake events, and live measurement counters with buttons to record manual
  false-accepts/misses.
- Browser speechSynthesis is optional for spoken replies and carries its
  network caveat.

## Automated checks

Unit tests (`tests/voice.test.ts`, `tests/voice-conversation.test.ts`,
`tests/voice-always-on.test.ts`, `tests/speech-player.test.ts`,
`tests/local-transcriber.test.ts`) cover push-to-talk behavior, conversation
start/pre-roll, silence-only and EOU-scored turn endings, fallback/max wait,
barge-in pause latency and cancellation, reply stream signal cancellation,
cough/typing/noise false alarms resuming playback, short backchannel semantics
(including disabling), sentence-boundary heard/spoken text, transcript-based
echo suppression and genuine speech retention, always-on speech gating with and
without a wake phrase, wake phrase terms, local vs server configuration
failure, quiet timeout cancelling output, microphone/wake status, mode
switching with stream reuse, a bounded long-cycle resource simulation, a
network/storage-intercepting privacy test that proves nothing leaves or is
stored before wake detection, and close/cleanup. Playwright
(`tests/browser/voice.spec.ts`, Chromium) exercises real browser voice
capture/upload for push-to-talk, a real Web Audio conversation turn with
barge-in interruption and latency measurement, and the React always-on hooks
(wake, turn, metrics, mode switches, unmount cleanup). React SSR tests cover
the voice hooks, and demo unit tests cover voice settings/metrics helpers.

### Unverified / manual validation still tracked on #189

Automated checks use synthetic frames, injected transcripts, fake audio
contexts, and fake streams except for the Chromium real-Web-Audio tests. The
following remain manual validation tracked on #189 and are detailed in
[the voice measurement runbook](voice-measurement-runbook.md):

- Physical-device speaker, headphone, laptop-speaker, and phone-speaker echo
  behavior across Chromium, Firefox, and WebKit, including the transcript echo
  check with real acoustic echo.
- Real microphone permission prompts, OS-level device unplug/switch behavior,
  and headset/hardware mute interactions on physical devices.
- Page suspension/background-tab behavior on phones and desktop browsers beyond
  injected visibility events, including browser AudioContext suspension during
  playback (mobile browsers suspend background tabs; reliable background
  listening needs desktop or native).
- Real local tinyasr/server conversation latency, EOU calibration, barge-in
  timing, and transcription accuracy with physical microphones and real server
  workers.
- Multi-hour wake accuracy, false accepts/misses on real ambient audio, idle
  battery drain, and hourly memory growth on desktop, laptop and mid-range
  phone hardware. No such device measurements are claimed by this unit.
