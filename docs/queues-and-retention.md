# Queues, priorities, cancellation, and retention

## Queue partitions and priority

Postgres work items carry a `queue` name and priority `0` (normal), `1` (high), or
`2` (urgent). Workers claim from configured queues:

```toml
[worker]
queues = ["default", "premium"]
```

`SAP_WORKER_QUEUES=default,premium` overrides this. Within a worker's queue set, claim order
is priority descending, then `available_at`, then creation time. Workers assigned only to
`premium` leave `default` work for other workers, enabling dedicated capacity and paid
line-skipping.

`POST /v1/jobs` accepts optional `queue` and `priority`:

```json
{"audio_id":"...","queue":"premium","priority":2}
```

Session jobs derive queue/priority from session policy fields of the same names. Successor
transcription work inherits its job's queue and priority.

## Postgres wakeups versus polling

The durable source of truth remains the work table with `FOR UPDATE SKIP LOCKED` claims.
`LISTEN`/`NOTIFY` can wake idle workers sooner, but notifications are not durable and must
never replace polling. A practical pattern is a worker that waits on a Postgres listener
with a short timeout, then runs the normal claim query; correctness stays in the table.

TTS cancellation already uses this pattern: cancellation updates the row and emits
`pg_notify('tts_cancel', id)`. A per-process listener fans notifications into memory and
each stream selects on its broadcast channel, avoiding a database query per audio chunk.

## Retention

- Retention is configured per data class globally and optionally overridden per tenant
  through admin tenant settings (no named compliance presets). Classes are recordings
  and transcripts/audio (`retention.seconds` / `SAP_RETENTION_SECONDS`), stopped
  conversations (`retention.conversations_seconds`), speech request rows
  (`retention.speech_requests_seconds`), speaker samples and empty speakers
  (`retention.speaker_samples_seconds`), usage detail and rollups
  (`retention.usage_detail_seconds` / `retention.usage_rollup_seconds`), and model/admin
  audit (`audit.retention_seconds`). Zero keeps that class indefinitely.
- Finished jobs and their transcripts/audio metadata are pruned after the recording
  retention interval. Saved intermediate stage results are deleted with their job. Jobs
  belonging to a recording are pruned atomically with the recording and its session once
  every job in that session is eligible, so recordings never remain stale or dangling.
  Recordings with no jobs are also eligible after their retention interval when their
  session is closed. Queued/running jobs, open sessions (with or without chunks), and
  active conversations are skipped until work finishes.
- Conversation retention deletes only stopped conversations with no active jobs,
  including their turns and session content. Speech request retention cancels active
  streams before removing rows. Speaker retention removes expired samples and their
  audio before removing empty old speakers.
- After a session stream is assembled, its chunk metadata and chunk objects are deleted
  because the assembled audio object now contains the complete audio.
- Final assembled audio remains an ordinary audio object. Deployments may set external
  bucket/object lifecycle rules (`lifecycle_days` records the expected expiry). Periodic
  storage metering detects external deletions first and preserves the actual lifetime for
  costing; retention, export, and privacy deletion treat missing bytes as unavailable or
  deleted instead of failing with integrity errors.
- Active sessions, active work, and unreferenced blobs not yet cleaned after a crash may
  require a periodic orphan scan. App-scoped user deletion cancels active work, removes
  content across storage and Postgres, and removes the app user mapping while keeping
  usage, cost, and audit rows under an internal user id.
