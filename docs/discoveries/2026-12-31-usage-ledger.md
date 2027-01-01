# Durable usage ledger (#106)

- **`usage_records` is a flat append-only table keyed by `(idempotency_key, dimension)`.**
  Each metered operation/resource writes one row with tenant, app, resolved internal app
  user id, optional OAuth client seam, resource/job/stage/attempt, machine/model/version,
  amount, measured/estimated quality, and billing class. Corrections are new rows with
  `entry_kind = 'correction'`, optional `corrects_id`, signed amount, and a reason.
- **Internal sap user ids reuse `principals` kind `user`.** `resolve_app_user` upserts by
  `(app_id, external_ref)` and returns the principal id; the ledger stores only that UUID,
  never the raw reference. App-key requests carry the optional `Sap-User-Reference`
  header (also forwarded into app-principal live tickets); delegated grants keep their
  own binding and ignore the header. The header is validated as 1..512 characters and is
  never logged.
- **`usage_events` is removed.** Migration `0042` drops the table and quota settlement no
  longer writes audit rows per quota scope; quota reservations/`quota_usage` remain the
  enforcement path, and operation code writes exactly one ledger record (for example the
  worker transcription completion transaction settles quota and appends the audio-seconds
  record atomically with the transcript).
- **Rollups are hourly/daily aggregates with `NULLS NOT DISTINCT` keys.** Every insert
  updates both rollups in the same transaction; `rebuild_usage_rollups` deletes and
  recomputes them from detail. Detail and rollup retention are independent config values
  (`[usage] detail_retention_seconds` / `rollup_retention_seconds`, with
  `SAP_USAGE_DETAIL_RETENTION_SECONDS` / `SAP_USAGE_ROLLUP_RETENTION_SECONDS`).
- **Overhead is always non-billable and carries a cause.** Worker handler failures record
  one `attempts` overhead record per failed attempt in the same transaction as `fail`;
  shadow evaluation, re-embedding, evaluation, email and shared-service causes are in the
  schema and catalog. Failed attempts do not charge tenant quota, and successful retries
  still record tenant usage once via the work/job idempotency key.
- **Live previews use the existing provisional-transcript transaction.** The API path
  writes `transcribe_live` usage alongside the provisional track row, keyed by session,
  track and sample range, so reconnects/retries cannot double count and no extra round trip
  is added to the live path.
- **Measurement seam:** ledger rows accept any catalog dimension, including the
  GPU/CPU/RAM/byte-hour/object-request/network/external dimensions listed in
  `sap_domain::usage`, so #107/#108 can append measured values without schema changes.
  Current code records measured values only where available (bytes, PCM/audio durations,
  text characters) and marks estimates explicitly (LLM tokens, speaker matching, sample
  embeddings, shadow/re-embedding).
- **Generated OpenAPI/SDK artifacts were not regenerated.** The new header parameter is
  documented in the in-code public OpenAPI document; the integrator should regenerate the
  checked-in SDK OpenAPI files during integration.
