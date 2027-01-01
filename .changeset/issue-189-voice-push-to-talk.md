---
"@sam-audio/client-sdk": minor
---

Add the shared voice-session core and push-to-talk mode: `createVoiceSession`
with explicit `state-change`, `transcript`, `turn`, and `error` events; shared
modes/states; single microphone acquisition with explicit echo cancellation,
noise suppression, and auto-gain constraints; stream reuse across mode changes;
device unplug/change and page-suspension errors with recovery; hold/toggle push
to talk with pre-roll, release tail, tap rejection, cancellation, and full-pass
transcription on release; mute stopping microphone tracks; and injectable
transcriber adapters for local transcription (`createLocalVoiceTranscriber`)
and sap-server transcription (`createServerVoiceTranscriber`).
