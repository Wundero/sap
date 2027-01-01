# Voice session measurement and acceptance runbook

This runbook covers manual measurements for issue #189 that automated tests
cannot prove: physical microphones/speakers, real acoustic echo, multi-hour
wake accuracy, idle battery drain, phone/laptop memory growth, and
Chromium/Firefox/WebKit behavior. **Report only measurements actually run on
the named hardware/browser/build; do not present synthetic test results as
device measurements.** A merge decision on #189 may defer these measurements;
deferred rows stay explicitly pending.

## Instrumentation available in the SDK and demo

`voice.getMetrics()` returns a snapshot; the demo `/voice` page shows it live
and polls it while mounted.

| Area | Fields / actions |
|---|---|
| Wake evaluation | `wakeAttempts`, `wakeDetections`, `voice.recordWakeOutcome("false-accept" \| "miss")`, `wakeFalseAccepts`, `wakeMisses`, `wakeDetectorCalls`, `lastWakeDetectionLatencyMs` |
| Latency | `turnCount`, `lastTurnLatencyMs`, `bargeInCount`, `lastBargeInPauseLatencyMs`, `lastBargeInConfirmLatencyMs` |
| Text | `transcriptEvents`, `heardText`, `spokenText`, `interrupted` events (`heardText`, `spokenText`, `reason`) |
| Calls / cleanup | `transcriberCalls`, `activeTranscriptions`, `pendingTimers`, `bufferedAudioSamples`, `recentSpeechEntries`, `listenerCount`, `mediaDeviceListenerCount`, `microphoneActive`, `activeTrackCount` |

`getMetrics()` counters are per session; start a fresh session per run. The
automated bounded-cycle test verifies the same fields do not grow across wake /
turn / reply / quiet-timeout cycles, but it uses synthetic frames and timers.

## Matrix to run

Record OS/browser version, CPU/RAM, microphone/speaker model, input/output
path, session build/commit, and whether the model ran locally or on which SAP
server. At minimum cover:

- **Desktop**: one Linux or Windows desktop-class machine, Chromium; run
  Firefox and WebKit where available.
- **Laptop**: one laptop on battery and on AC, Chromium plus Firefox (WebKit
  if macOS), measuring idle always-on drain and memory.
- **Mid-range phone**: one physically mid-range Android device (Chromium) and
  one iPhone (WebKit) if available; note mobile browsers suspend background
  tabs, so keep the page foreground and record foreground-only results.
- **Browsers**: Chromium, Firefox, WebKit. Automated Playwright Chromium covers
  real Web Audio capture/playback and the React hook path; Firefox/WebKit
  physical microphone results must be collected manually because CI's voice
  spec is Chromium-only.

## Physical-device functional checks

For each mode (push-to-talk, conversation, always-on with and without a wake
phrase) with both local transcription and a configured SAP server:

1. Start once; confirm the microphone indicator shows on and the browser asks
   for permission once. Switch modes with `setMode()`/demo mode buttons and
   confirm no new permission prompt and one live microphone track.
2. Push-to-talk: verify first/last words survive short holds and release tail;
   confirm cancel sends nothing to the server.
3. Conversation: verify first words are included, silence/EOU ends turns,
   speaking over a reply pauses immediately and only confirms barge-in for
   genuine sustained speech. Verify coughs, typing and background noise resume
   playback instead of cancelling.
4. Barge-in latency: record `lastBargeInPauseLatencyMs` and
   `lastBargeInConfirmLatencyMs` over several interruptions; also confirm
   `interrupted.heardText` matches what was actually audible.
5. Echo: test laptop speakers, phone speaker, and headphones. Verify the agent
   does not reply to itself; check `echoSuppression` with genuine new speech
   still interrupting.
6. Always-on privacy: use local detector + SAP server transcriber with a wake
   phrase; watch DevTools Network and storage. Before saying the wake phrase,
   confirm zero upload/recording/storage writes and no transcript/turn/wake
   phrase event; then wake and confirm only the post-wake utterance is
   uploaded. Try a server transcriber without a local detector and confirm
   configuration fails with `wake-detector-required`.
7. Mute: confirm the microphone track stops (`microphoneActive: false`,
   `activeTrackCount: 0`), wake shows inactive, and unmute/listening requires
   no surprise extra permission prompt.
8. Background/page suspension: hide/freeze the tab and confirm the session
   reports `page-suspended` and stops capture instead of pretending to listen.
   On mobile browsers, background tabs are routinely suspended/throttled and
   audio contexts may be interrupted; **reliable background listening needs a
   desktop or native app, not a mobile browser tab**. Record foreground-only
   mobile results and do not claim background reliability.

## Multi-hour wake evaluation

Run at least 2–4 hours per wake phrase per environment, with normal ambient
audio (not a looped silent file): speech not containing the phrase, TV/music,
typing/background noise, and scheduled positive phrase utterances separated by
minutes. Keep the page foreground on a laptop/desktop; phone foreground runs
are useful but shorter due to screen/tab suspension.

For each positive phrase the session wakes on, verify it is a true accept; for
each wake that was not addressed in the recorded audio, call
`recordWakeOutcome("false-accept")`. For each clearly spoken phrase that did not
wake, call `recordWakeOutcome("miss")`. At the end record:

- positive attempts spoken (total), `wakeDetections`, `wakeFalseAccepts`,
  `wakeMisses`, and derived false-accept rate and miss rate;
- `wakeDetectorCalls`, `lastWakeDetectionLatencyMs` and observed wake-to-awake
  latency distribution;
- ambient noise conditions and phrase distance/microphone;
- any phase where the page was suspended/throttled (exclude or mark clearly).

Document the wake phrase and `wakeQuietMs`; repeat at least once with a
different phrase or noise condition if tuning thresholds.

## Idle battery and resource measurement

Run an always-on waiting session (with a wake phrase) with local detector and no
periodic turns for at least 60 minutes:

- **Memory**: capture heap usage at start, every 10–15 minutes, and end using
  Chrome DevTools Memory/Performance monitor, Firefox `about:memory`, or Safari
  Web Inspector. Also snapshot metrics each interval: `pendingTimers` should
  settle at 0 while waiting (no quiet timer before wake),
  `activeTranscriptions` 0 while idle, `bufferedAudioSamples` bounded by
  pre-roll, `recentSpeechEntries` bounded, `listenerCount` constant, and
  `activeTrackCount` 1. After stop/close confirm microphone track stopped and
  listener/timer/track counts return to zero. Report absolute memory change and
  whether it plateaued; a single GC cycle is not proof of no leak.
- **Battery**: laptop on battery, record OS battery/power tool (for example
  `powermetrics`, Windows battery report, or a power meter) for a 60-minute
  idle always-on run and a matched idle baseline without the tab; phone use
  vendor battery stats/Battery Historian (Android) or Instruments energy log
  (iOS) for the foreground run, noting screen-on cost separately. Report
  device, OS, browser, duration, brightness/volume, and percentage drop or
  energy rate; do not extrapolate from a desktop CPU to a phone.
- Confirm the full transcriber is not called while waiting (`transcriberCalls`
  stays 0 until wake or speech) and the local detector only runs on detected
  speech, not continuous idle audio.

## Acceptance checklist (manual rows)

Track each row explicitly with result/PASS/FAIL/PENDING and hardware/browser:

- [ ] Desktop Chromium/Firefox/WebKit physical echo (speakers/headphones)
- [ ] Laptop speaker + headphones, foreground always-on multi-hour wake
- [ ] Mid-range phone speaker/headphones, Chromium and WebKit foreground
- [ ] Barge-in pause/confirm latency and heard-text accuracy
- [ ] Wake false accepts/misses over several hours of normal audio
- [ ] One-hour always-on memory plateau, timer/listener/track cleanup
- [ ] Laptop and phone battery measurement, foreground-only caveat recorded
- [ ] Background-tab suspension documented as unreliable on mobile browsers
