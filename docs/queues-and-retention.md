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

- Finished jobs and their transcripts/audio metadata are prunable after configured
  `SAP_RETENTION_SECONDS`. Saved intermediate stage results are deleted with their job.
  Jobs belonging to a recording are pruned atomically with the
  recording and its session once every job in that session is eligible, so recordings
  never remain as stale or dangling resources.
- After a session stream is assembled, its chunk metadata and chunk objects are deleted
  because the assembled audio object now contains the complete audio.
- Final assembled audio remains an ordinary audio object. Deployments that want storage
  lifecycle expiry can set bucket/object policies on the destination; missing objects are
  handled as normal storage failures.
- Active sessions, active work, and unreferenced blobs not yet cleaned after a crash may
  require a periodic orphan scan.
