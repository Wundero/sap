# Privacy export/deletion and configurable retention (#122 slice 20)

- **Privacy jobs are leased Postgres rows, not process memory.** Export archives are
  stored in `privacy_jobs.result` and downloaded through the app-scoped job route;
  deletion jobs run idempotent begin/delete/finish phases. Handler-spawned jobs make
  API integration tests deterministic, while the periodic privacy worker reclaims
  pending jobs or jobs whose lease expired. Failed jobs are retried explicitly with
  `POST /v1/privacy/jobs/{id}/retry`; an active deletion job is reused if the caller
  repeats the request.
- **Deletion clears the mapping but keeps internal IDs for billing.** Removing the
  app user principal row makes a later same reference resolve to a new UUID, while
  `usage_records`/`cost_records` keep the old `app_user_id`. Storage metering rows
  drop `user_ref` (so later settlement is unattributed) while keeping recording and
  session attribution; existing storage deletion time/source wins over privacy
  deletion when external lifecycle already recorded it.
- **Speaker and speech rows now carry app-user attribution.** Migration 0056 adds
  `user_ref` to `speakers` and `tts_requests`; speaker sample audio inherits the
  speaker's reference, and TTS requests created by conversations pass the session's
  user reference so exports and deletions cover them.
- **Retention is per data class with tenant overrides for content/usage.** Audit
  retention remains deployment-wide because the model audit hash chain spans
  tenants; `prune_audit_records` also prunes `admin_audit` rows using the same
  interval. Retention skips open sessions, queued/running jobs, active conversations,
  and unexpired rows, and treats missing storage objects via the storage metering
  external-deletion path.
- **Short-lived export audio links are server-proxied token rows.** Tokens are stored
  hashed with a 15-minute expiry so local and S3 destinations behave the same; missing
  objects are marked via storage metering before returning unavailable/not found.
