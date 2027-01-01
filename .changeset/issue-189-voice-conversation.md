---
"@sam-audio/client-sdk": minor
---

Add conversation mode to `createVoiceSession`: local speech detection with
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
