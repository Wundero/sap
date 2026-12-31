# Voice session conversation mode and barge-in (#189, second stacked unit)

- **Integration base**: `integration/189-conversation-base` merges the TTS
  multilingual head (#196/#190) into the push-to-talk head (#197/#189). The only
  textual conflicts were `package.json` (duplicate `./local` export and build
  entry), `local-entry.ts` (combined explicit transcription exports with speech/
  phonon/moonshine/local-speech exports), and `mock-server.ts` (kept both
  `tinyasr-mirror` and `tts-mirror` routes). `bun.lock` merged cleanly. The
  combined `/local` bundle is ~226 KB raw / ~45 KB gzip, so the local bundle
  guard budget was raised from 160/40 KiB to 256/64 KiB. Speech modules now
  import local types from `local-engine.ts` rather than the server-aware
  `local.ts`, keeping `/local` server-free after the #188 split.
- **Conversation detection and EOU**: the neutral `VoiceCore` runs an RMS
  energy gate over PCM frames with frame-duration accounting (deterministic in
  tests and matching real capture cadence). Speech must persist `speechStartMs`
  before a turn starts, and the whole bounded pre-roll buffer plus onset frames
  enters the turn. A turn ends only after `silenceMs` trailing silence; when a
  streaming model reports `endOfTurnProbability`, a score at/above the
  threshold ends immediately, otherwise the gate waits up to `endOfTurnWaitMs`
  (with a scheduler timer fallback for stopped frames) and then falls back.
  Non-streaming/server transcribers and `supportsEndOfTurn: false` skip the
  wait and end on silence alone. `maxTurnMs` is enforced by both frame time and
  a wall-clock timer. Final text still comes from the full-pass `transcribe()`
  after the live stream is stopped, preserving PTT's accuracy behavior.
- **Barge-in and false alarms**: while `agent-speaking`, the first voiced frame
  pauses the shared `SpeechPlayer` synchronously (before transcript confirm);
  speech must reach `speechStartMs` to enter `user-speaking` and
  `bargeInConfirmMs` plus non-echo/non-backchannel transcript evidence to stop
  playback, abort the previous turn's reply signal, and emit `interrupted`.
  Short energy attacks (clicks/coughs) either abort the pending candidate or
  finish as an unconfirmed barge-in whose voiced duration is below the confirm
  threshold, resuming playback instead of cancelling. Non-streaming server
  transcribers cannot classify until the candidate ends; the candidate audio is
  uploaded/finalized while paused, then classified as echo/backchannel/false
  alarm/genuine. Tests assert the pause call happens on the barge-in frame
  within 5 ms in Bun and under 50 ms in Chromium with real Web Audio.
- **Backchannels**: short utterances at/below `backchannelMaxMs` whose
  normalized text matches configured `backchannels` (default English set,
  `false` disables) emit only `backchannel` `{ text, overAgent }`; they never
  emit `turn`/final `transcript` and do not cancel playback. Live partials that
  are backchannels or prefixes of one are held until speech diverges or ends,
  so `mm` can grow into `mm-hm` or a real sentence without history pollution.
- **Echo suppression and heard text**: the required `echoCancellation`,
  `noiseSuppression`, and `autoGainControl` constraints remain unchanged. The
  second check compares normalized incoming transcript tokens against active
  `SpeechPlayer.spokenText`/input and recently completed speech within
  `echoSuppressionWindowMs` using sliding-window word edit similarity
  (`echoSimilarityThreshold`, `echoMinWords`, configurable off). Genuine new
  speech does not match and still barges in. `SpeechPlayer` now tracks
  `spokenText` separately from sentence-accurate `heardText`, and `stop()`
  counts already-played sentence groups even when the synthesizer stream has
  not finalized them; this fixes interruptions between sentences and exposes
  both texts in `speak()` results and `interrupted` events.
- **Review hardening**: turn signals abort on `cancel()` and when a new
  conversation/PTT turn starts (and speaking is rejected during an active user
  turn); conversation turns reset transcript dedup state so repeated identical
  finals emit; `SpeechPlayer.pause()` works while loading and keeps new chunks
  paused; browser `speechSynthesis` implements optional `pause`/`resume`/
  `spokenText` hooks so external playback pauses/resumes and reports the
  sentence currently being spoken instead of over-reporting the whole input;
  echo-matching live partials are held rather than cancelling the utterance so
  a diverging genuine reply still interrupts; `stopActiveSpeech` clears stale
  pending barge candidates and pre-roll. A second review pass fixed browser
  speech after cancel (cancel+resume so engines do not stay paused), cleared
  browser spoken text synchronously when a new stream begins, stopped active
  speech in `beginListening`/`resumeListening` (recover/device reacquire), and
  deferred aborting the previous turn signal / resetting transcript until a
  turn is confirmed genuine (so backchannels, echo, and rejected PTT taps do
  not cancel or wipe a prior reply).
- **Adapters/cleanup**: `createLocalVoiceTranscriber` advertises
  `supportsEndOfTurn: true`; `createServerVoiceTranscriber` advertises `false`.
  `voice.speak()` works with injected/custom, local `SpeechRegistry`,
  sap-server, and browser `speechSynthesis` synthesizers; browser external
  playback uses the tracked input as echo-text fallback until utterances finish.
  Turn signals abort on barge-in/cancel/mute/mode switch/close; closing stops
  playback, clears turn/EOU/max timers, aborts live/full passes, closes the
  owned player, and closes the speaker alongside the transcriber. Mode switches
  keep the same microphone stream and capture graph, so permission is not
  requested again.
- **Remaining unverified**: real speaker/headphone/phone acoustic echo and
  Chromium/Firefox/WebKit physical-device behavior, real microphone local/server
  conversation latency and EOU calibration, background/suspended-tab playback,
  and physical-device barge-in timing remain tracked on #189; tests use
  synthetic frames, injected transcripts, and fake audio contexts except for
  the Chromium real-Web-Audio conversation test.
