# Discoveries — PR #181 echo review fixes

- **Deferred final local transcript events and `transcript.ready`.** When a session declares
  a local/remote pair and the remote track exists, the local transcription completion no
  longer emits its final `transcript` recording event or `transcript.ready` webhook
  immediately. `apply_track_echo` updates the final transcript in place, emits one filtered
  default transcript event, and emits `transcript.ready` with the original transcript/job ids
  once. Remote-track events are unchanged because echo never modifies remote transcripts.
- **Snapshot/list status must include active echo work.** Status events already counted
  pending/leased `track_echo` work; the REST snapshot path did not, so polling/list clients
  saw `ready` early. `snapshot_with_echo` now queries active `track_echo` work just like
  `emit_recording_status_event`.
- **Audio gate needed stronger residual evidence.** Frames are now normalized to dBFS
  correctly, alignments under 100 ms or truncated by decoded audio are kept, and echo requires
  a centered log-envelope correlation of at least `0.7` in addition to the gain-residual and
  level gates. The synthetic quiet-independent-same-words test overrides level/text to prove
  the audio residual/correlation gate rejects it. Delay search still only fits offsets inside
  the utterance window, documented as a `t = 0` limitation.
- **Retry wording and job details.** Active non-echo processing keeps the existing
  "active transcription" conflict; only an active echo pass reports
  `recording echo post-processing is still running`. Echo `job.created` webhooks carry the
  stored local-track `audio_id`, and `GET /v1/jobs/{id}` filters echo-marked utterances from
  returned transcript results. `CreatedSession` responses and SDK types now carry
  `track_relationships`, and the server SDK manual types no longer accept `null` for it.
