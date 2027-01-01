# Privacy, export, and deletion

App credentials can manage data tied to their own app user reference. The same
reference in another app is a different user and is never touched by these
endpoints. Send the reference in `Sap-User-Reference`; credentials need the
`privacy:manage` scope. Tenant credentials cannot call these app-scoped routes;
tenants call each app separately with that app's credential.

## Export

`POST /v1/privacy/exports` starts an asynchronous export for the current
`Sap-User-Reference` and returns `202` with a job id. `Idempotency-Key` replays
the same job response. Poll `GET /v1/privacy/jobs/{job_id}`; a completed job
exposes `download_url` (`GET /v1/privacy/exports/{job_id}/download`), which
streams a JSON archive containing:

- recordings with metadata, durable events, available transcripts (final and
  provisional), and audio entries;
- conversation configs and turns;
- speech request ids and status;
- speakers with candidate names, sample embeddings, and sample audio entries.

Audio entries include a short-lived `/v1/privacy/audio/{token}` URL (15 minutes)
only when the object is still available. Archived data never includes usage
records, cost records, prices, markup, or billing fields. Jobs and downloads are
scoped to the owning tenant and app; another app receives 404.

## Deletion

`POST /v1/privacy/deletions` starts an asynchronous deletion for the current
`Sap-User-Reference` and returns `202` with a job id. A repeated request while a
deletion is active returns the active job; a failed job can be retried with
`POST /v1/privacy/jobs/{job_id}/retry`, and repeating the original request after
completion is safe.

The deletion job:

1. blocks new work for that reference and cancels queued/running jobs, open
   sessions, active speech requests, grants, and live tickets;
2. removes recording, session, audio, transcript, conversation, speech request,
   speaker/sample, and related rows plus their storage bytes; objects already
   deleted externally keep their actual deletion time and source;
3. removes the app's user mapping, grants, per-user quota rows, and any export
   archives for that reference.

Usage and cost rows remain with the internal user id so billing reconciles, and
model/admin audit rows remain under audit retention, but audit records contain no
user reference or content. The same reference used later resolves to a new
internal user id. Content retention does not defer privacy deletion, while usage
and audit retention still apply. Missing or externally lifecycle-deleted audio is
marked unavailable/deleted instead of causing integrity errors, and storage
metering keeps the actual lifetime for costing.

## Multi-endpoint isolation and async safety

Every job is bound to the tenant/app from the app credential that created it;
jobs cannot be read, downloaded, or retried across apps or tenants. Jobs use
Postgres leases and attempt counts: a process crash leaves the job reclaimable
after the lease expires, and an expired job that exhausted attempts becomes a
retryable failure. Export archives are cleared by content retention and links
expire automatically.
