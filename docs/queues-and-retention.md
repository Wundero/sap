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

Live work never uses the work queue: live provisional text runs in the `live` role with
its own session limit, and only the final pass is queued. Uploaded recordings default to
queue `recordings` priority `0`; the final pass after a live session defaults to queue
`live-final` priority `2` (urgent) so someone waiting for a finished session does not sit
behind uploads. Both use the same session assembly and transcription handler. Explicit
session/job policy fields `queue` and `priority` still override these defaults. Successor
transcription work inherits its job's queue and priority.

Rolling correction does not enter the work queue. It has its own role pool and table;
new windows are skipped when the same tenant+app already has too many pending/active
windows, and late windows (age over `SAP_CORRECTION_MAX_AGE_MS`, or a final transcript
already exists) are skipped before calling the model. Expired leases that exhausted
`max_attempts` are marked `failed` and excluded from pending/running counts before the
next claim, so they cannot poison capacity or scaling. Recording backlog therefore cannot
make corrections wait in the same queue. Recordings workers claim fresh `live-final`
work before fresh `recordings` work, but claim order lets aging dominate the entire
priority range: the score is `priority*2000 + wait_ms*(3-priority)`, so lower-priority
work ages faster, priority-0 catches a waiting priority-2 job after about 2 seconds, and
a sustained aged priority-2 backlog cannot starve priority-0. Queue names are restricted
to letters, digits, `.`, `_`, and `-`, and metric labels are escaped.

Scheduling metrics are exposed on `/metrics` for API, live, correction, and recordings
roles: `sap_work_waiting_seconds_{sum,count}{class}`, `sap_work_running{class}`,
`sap_work_run_seconds_{sum,count}{class}`, `sap_work_skipped_total{class}`,
`sap_work_skipped_reason_total{class,reason}`, `sap_live_active_sessions`,
`sap_work_pending{queue}`, `sap_work_outstanding{queue}`, `sap_correction_pending`, and
`sap_correction_running`. `sap_work_outstanding` counts pending and leased work and is the
safe scale-to-zero signal for recordings.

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
