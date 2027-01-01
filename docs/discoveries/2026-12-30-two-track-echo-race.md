# Discoveries — PR #181 local/remote failure race

- **Session lock serializes failure flush with local completion.** Local transcription
  completion locks the session row before inserting its final transcript. Remote failure
  flush now takes the same session lock (`flush_deferred_for_failed_job_tx` and the shared
  flush helper), so under READ COMMITTED it either runs after local commit and sees the
  transcript, or runs before local completion commits its failed job status and local
  completion emits the event/ready directly.
- **Lock order stays session before transcript.** `apply_track_echo` also takes the session
  row lock before updating the transcript, matching completion/flush and avoiding lock-order
  deadlocks.
- **Graceful abnormal invariant handling.** Failure flush logs and skips (returning `Ok(false)`)
  when the expected single final transcript row is missing or duplicated, rather than aborting
  the job-failure transaction. Malformed stored relationship JSON in deferral/failure paths
  logs and degrades instead of aborting transcription/failure handling. Successful
  `apply_track_echo` still requires at least one updated transcript, logs if multiple rows
  matched, and only errors when no transcript row was found.
- **Race regression test.** A store test holds the session lock with an uncommitted local
  transcript insert, starts remote terminal failure, asserts the failure flush blocks until
  the local transaction commits, then commits and verifies exactly one filtered local
  transcript event and one `transcript.ready` webhook, with no echo job scheduled.
