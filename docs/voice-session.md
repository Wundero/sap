# Client voice sessions: push-to-talk and conversation

`@sam-audio/client-sdk` exposes a neutral voice-session state machine
(`createVoiceSession`) with push-to-talk and conversation modes. Always-on
listening and wake phrases, React hooks, and the demo app remain later stacked
units; the shared modes, states, events, transcriber adapters, and speech
integration are in place.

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
  mode: "conversation", // or "push-to-talk"
  transcriber,
  speaker,
  activation: "hold", // push-to-talk: "hold" or "toggle"
  preRollMs: 300,
  silenceMs: 700,
  endOfTurnThreshold: 0.5,
  endOfTurnWaitMs: 800,
});

voice.on("state-change", ({ state, previous }) => renderState(state));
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

Modes: `push-to-talk` and `conversation` (implemented), plus `always-on`
(reserved for a later unit). Switching modes with `setMode()` keeps the current
microphone stream and capture graph, so permission is not requested again.
Switching away from conversation stops active playback with reason
`mode-change` and aborts the active turn reply signal. Push-to-talk invariants
are unchanged: hold/toggle, pre-roll, release tail, tap rejection, cancel, and
full-pass transcription.

Shared states: `idle`, `listening`, `user-speaking`, `thinking`,
`agent-speaking`, `muted`, and `error`. Every transition emits `state-change`
with `{ state, previous, mode }`.

Events:

- `transcript` `{ text, final, update? }` — live partial text as soon as a live
  update is available, then the final full-pass text.
- `turn` `{ text, final: true, result, signal }` — one completed user turn from
  the full-pass transcription. `signal` is aborted when the reply for that turn
  is interrupted, cancelled, muted, closed, or superseded by a mode change.
- `interrupted` `{ spokenText, heardText, reason }` — emitted when an active
  reply is stopped before it finishes. `reason` is `barge-in`, `cancelled`,
  `mode-change`, `muted`, or `closed`. `heardText` contains completed sentences
  actually heard; `spokenText` contains text handed to playback (including a
  sentence still playing).
- `backchannel` `{ text, overAgent }` — emitted for short replies such as
  `mm-hm` that are deliberately not sent as turns or final transcript history.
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
- `transcription-failed` — the adapter's full pass failed; the session enters
  `error` with the adapter message. `recover()` (or `start()`) retries after a
  transient failure.
- `speech-failed` — `voice.speak()` was called without a speaker, while muted,
  in an error state, or during an active user turn, or the synthesizer/player
  failed (the session enters `error`).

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
  transcribe(audio, options?): Promise<{ text: string; ... }>;
  transcribeStream?(frames, options?): AsyncIterable<{ text: string; ... }>;
  close?(): Promise<void> | void;
}
```

- `createLocalVoiceTranscriber(localTranscriber)` (exported from the main entry
  and `/local`) wraps `LocalTranscriber` from #188: live partials and tinyasr
  end-of-turn scores via `transcribeStream`, final accuracy via the full
  `transcribe` pass, `supportsEndOfTurn: true`.
- `createServerVoiceTranscriber(client, options?)` (main entry only) encodes a
  16 kHz mono 16-bit PCM WAV full pass, creates an upload recording with an
  exact checksum/size, uploads/finalizes it, polls the final transcript (and
  emits provisional text if the server provides it), and deletes the temporary
  recording afterwards by default. It has no streaming/EOU score
  (`supportsEndOfTurn: false`), so conversation uses silence detection and
  transcribes the candidate before barge-in classification. Failed
  recording/part statuses reject promptly as `transcription-failed`;
  cancellation aborts uploader delivery without flushing pending chunks and
  deletes the recording.

For speech, `voice.speak()` accepts any `SpeechSynthesizer` in
`VoiceSessionOptions.speaker`; `SpeechPlayer` handles gapless Web Audio
playback, pause/resume (including loading-state pause and optional external
speaker pause/resume hooks), stop, and sentence-accurate
`heardText`/`spokenText`.
The `/local` bundle guard forbids `voice.ts`, `voice-core.ts`, and
`voice-server.ts`; speech modules import local types from `local-engine.ts` so
the `/local` build remains server-free. The combined `/local` bundle (local
transcription + local speech) is guarded at 256 KiB raw / 64 KiB gzipped.

## Automated checks

Unit tests (`tests/voice.test.ts`, `tests/voice-conversation.test.ts`,
`tests/speech-player.test.ts`) cover push-to-talk behavior, conversation
start/pre-roll, silence-only and EOU-scored turn endings, fallback/max wait,
barge-in pause latency and cancellation, reply stream signal cancellation,
cough/typing/noise false alarms resuming playback, short backchannel semantics
(including disabling), sentence-boundary heard/spoken text, transcript-based
echo suppression and genuine speech retention, local/server transcribers,
custom/local-registry/server/browser speakers, mode switching with stream
reuse, and close/cleanup. Playwright (`tests/browser/voice.spec.ts`, Chromium)
exercises real browser voice capture/upload for push-to-talk and a real Web
Audio conversation turn with barge-in interruption and latency measurement.

### Unverified / manual validation still tracked on #189

- Physical-device speaker, headphone, laptop-speaker, and phone-speaker echo
  behavior across Chromium, Firefox, and WebKit, including the transcript echo
  check with real acoustic echo; automated tests use synthetic frames and
  injected text.
- Real microphone permission prompts, OS-level device unplug/switch behavior,
  and headset/hardware mute interactions on physical devices.
- Page suspension/background-tab behavior on phones and desktop browsers beyond
  injected visibility events, including browser AudioContext suspension during
  playback.
- Real local tinyasr/server conversation latency, EOU calibration, barge-in
  timing, and transcription accuracy with physical microphones and real server
  workers.
- Always-on/wake phrase privacy tests and battery/memory measurements, React
  hooks, and the demo app (later stacked units).
