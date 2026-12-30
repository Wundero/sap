# Discoveries — PR #181 terminal failure flush

- **Deferred local events now have a terminal failure path.** Local final transcript event
  and `transcript.ready` deferral checks that the remote track's current job is viable (not
  `failed`), not merely that a `session_jobs` row exists. If remote transcription (including
  assembly) or `track_echo` exhausts attempts, `fail_job_if_inactive` calls the flush helper
  before emitting the terminal status event. The flush reads the current final local
  transcript, filters it with `view(false)`, inserts one `transcript` recording event, and
  emits `transcript.ready` with the original transcript/job ids.
- **Flush is exactly-once and shared with successful echo apply.** A `transcript.ready` row
  keyed by the current transcript/job ids in `webhook_events` marks a flush as already done,
  and the transcript row is locked with `FOR UPDATE`. Successful `apply_track_echo` uses the
  same flush helper, so local event/ready emission has one filtered path. `apply_track_echo`
  now requires exactly one updated final transcript row rather than silently reading the
  first row of a multi-row update.
- **Tested failure cases:** local success + remote transcription terminal failure after
  retries flushes event/ready exactly once; `track_echo` exhausting attempts flushes once and
  filters a stored echo mark; a remote job already `failed` before local completion does not
  defer the local event/ready at all.
