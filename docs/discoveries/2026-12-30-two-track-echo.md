# Discoveries — issue #178 two-track echo

- **Declared relationships live on the session, not the job policy.** Recording and session
  creation validate `track_relationships` (disjoint pairs, distinct tracks, max 8) and store
  them in `sessions.track_relationships` (migration 0036). Retry/retranscription policies can
  change without losing the caller's track declaration. All responses omit/never guess roles;
  omitted declarations leave single-track and stereo-room recordings unchanged.
- **Scheduling is tied to current jobs.** `complete_transcription_with_quota` schedules one
  `track_echo` job per relationship only when both tracks' current `session_jobs` point to
  succeeded jobs with final transcripts, and only when the session has a recording. This
  avoids racing a stale final during retranscription and keeps live/provisional processing
  untouched.
- **Echo work is not billed and does not revise history.** The `track_echo` job has no quota
  reservation, does not call processed-audio reserve/settle, preserves speaker fields, and
  updates the existing final transcript content in place. Recording status stays `processing`
  while echo work is pending/leased and emits `ready` when it completes. Meanwhile the
  recording snapshot and default transcript endpoints filter echo-marked utterances;
  `include_echo=true` exposes them with structured evidence and reason.
- **Conservative defaults measured on synthetic scenarios.** The processing test suite
  compares ground-truth echo markers: with default thresholds (`max_level_db = -10`,
  `max_residual_ratio = 0.25`, `min_text_similarity = 0.8`, `max_delay_ms = 500`,
  `text_window_ms = 1000`) it records `false_removed_words = 0` and `missed_echo_words = 5`
  (only the deliberately loud/ambiguous echo case), so the default favours keeping words.
  These weights are manual; no cloud calls or new datasets were used.
- **Local test database migration numbering mismatch.** The shared `sap_test` database in
  this environment had a different migration history (`VersionMismatch(28)`), so verification
  used a fresh `sap_test_issue178` database created from this branch's migrations. The
  committed migration itself is additive and only adds `sessions.track_relationships`.
- **Live echo remains deferred.** Only post-transcription recording finals run the echo pass;
  provisional/live streaming transcripts and live clients are unchanged.
