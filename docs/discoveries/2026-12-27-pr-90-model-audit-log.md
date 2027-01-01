# Discoveries — PR #90: feat(audit): add hash-chained model audit log and export sinks

## Model audit log and export sinks (issue #36)

- **Audit records are written in the resource transaction**: session, recording,
  conversation and job creation writes the planned model records and outbox rows in
  the same transaction, including the non-idempotent job path, so an audit failure
  rolls back the job, session closure, `session_jobs`, quota reservation and
  `job.created` webhook event. Live previews and transcription workers call
  `ensure_model_audit`, which compares the latest event for the session/job with the
  active model snapshot and appends a new event only when models, compliance
  requirements, override details or effective parameters change; this covers
  mid-session manifest reloads without per-chunk duplicate rows.
- **Legacy embedder is audited even with a validated pipeline**: `embedding_url` is
  configured independently of `[pipeline]` and still handles speaker matching and
  snippet embeddings, so pipeline audit plans append a legacy embedder record with
  purpose `embeddings`.
- **Hash chain is global with a retention anchor**: `model_audit_records` uses a
  single locked chain head and a database trigger that rejects all UPDATEs and any
  DELETE unless the transaction sets `sap.audit_prune = 'on'`. Retention pruning
  deletes old rows and advances `anchor_seq`/`anchor_hash` (or clears the anchor
  hash when all rows are pruned) so verification can still validate the retained
  chain while detecting missing or forged links. The chain hash uses HMAC-SHA256
  with a database-stored random key (or `SAP_AUDIT_HASH_KEY`) and includes every
  stored field plus a canonical `clock_timestamp()` string. Verification reads the
  chain head, records and key in one repeatable-read transaction so concurrent
  appends/pruning cannot produce false tamper reports; read/query paths fail with a
  configuration error if no key is available instead of generating one.
- **Sensitive values are keyed-hashed before insert**: caller/patient references,
  override reasons, and sensitive parameter keys (`hints`, `speaker_ids`, etc.) are
  replaced with `hmac-sha256:<digest>` strings before persisting; lookups by raw
  override reason hash the input with the same key.
- **CloudTrail Lake and generic webhook share one outbox table**: each record/sink
  pair gets an `audit_outbox` row in the audit transaction. CloudTrail Lake sinks
  require a non-empty `external_id`, `https://` endpoint, region and CloudTrail
  channel ARN at config load. The dispatcher claims with `FOR UPDATE SKIP LOCKED`,
  signs CloudTrail `PutAuditEvents` requests with SigV4 (service
  `cloudtrail-data`, credentials from config or AWS_* env), posts webhook payloads,
  and retries with backoff up to ten attempts.
- **Shadow models extend the validated pipeline**: `[pipeline].shadow` uses the
  same manifest validation and ASR backend compatibility checks as primary slots,
  is filtered by compliance requirements, participates in weight preparation, and
  is audited with purpose `shadow`. No shadow runtime invocation path existed yet,
  so the pipeline validates/configures them and records their inclusion; executing
  shadow evaluations in parallel remains follow-up work.
- **Base merge notes**: the migration is numbered `0033_model_audit.sql`; main has
  `0028_processing_stage_results.sql`, `0029_rolling_correction.sql`,
  `0030_live_provisional_tracks.sql`, and `0032_speaker_sources.sql`, leaving
  `0033` free for the audit table. The audit log docs live in this folder and base
  discovery files plus `archive.md` stay intact.
