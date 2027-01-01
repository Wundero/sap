# Storage, object-request, network, and shared-overhead metering (#108)

- **Storage lifetime is separate from content rows.** Migration `0044` adds
  `storage_objects`, backfilled from existing audio objects and staged session
  chunks. Triggers mirror `audio_objects`/`session_chunks` inserts, size updates,
  and deletes into it; deleting content marks the metering row deleted but keeps
  its object id and attribution for billing. `settle_storage_usage` writes
  byte-hours through the usage ledger using deterministic interval keys
  (`storage:<id>:<start>:<end>:byte_hours`), so retries and rollup rebuilds stay
  idempotent. A deletion before the last settled time appends a signed correction
  record rather than editing history.
- **External lifecycle deletions are detected by a periodic HEAD sweep.** Active
  storage records are checked against their configured destinations. A missing
  object is marked `external_lifecycle`; its effective deletion time is the
  configured expected lifecycle expiry when that has passed, otherwise the last
  time the object was observed present, and any already-accrued byte-hours past
  that time are reversed by a ledger correction. `[audio.destinations.*]` accepts
  `lifecycle_days` for the expected external rule.
- **Abandoned multipart uploads are metered separately.** S3 multipart writes
  record a `storage_multipart_uploads` row and each part's bytes/request. The row
  stays active (and `storage_multipart` byte-hours accrue) until the upload
  completes, aborts, or the periodic sweep aborts uploads idle for an hour; bytes
  stop accruing at the abort/completion timestamp.
- **Object requests and storage transfers go through a wrapper seam.** The
  existing `AudioStore` trait stays usable; `MeteredAudioStore` wraps configured
  destinations and reports write/read/list requests plus remote transfer bytes
  and multipart lifecycle. New upload paths pre-register their destination key so
  writes made before metadata insertion are attributed correctly; local
  destinations record requests but no network bytes.
- **Network classification is pure and configurable.** `NetworkClassifier`
  classifies loopback/private/internal hosts and configured same-region hosts as
  `same_region`, AWS-style regional hosts against `[network].region` (or
  `SAP_NETWORK_REGION`) as `same_region`/`other_region`, and everything else as
  `internet`; client uploads/downloads default to `internet` with
  `SAP_CLIENT_NETWORK_CLASS` override. Network ledger rows carry category in
  `stage`, direction, class, and destination, and rollups preserve those fields.
  Uploads, downloads, WebSocket frames, webhooks, external HTTP model calls, and
  speaker sources (HTTP and Postgres) write rows. Worker/live/TTS/LLM model
  payloads that are derived from request/response sizes rather than exact wire
  counts are marked `estimated`.
- **Temporary audio and shared storage are separated.** Live session spool files
  record `temporary_disk` byte-hours attributed to the tenant/session. Database
  size and the model cache directory are sampled into `shared_storage` rows under
  the reserved nil tenant with `billable = false` and
  `overhead_cause = 'shared_service'`, so they never appear as tenant usage.
- **Known gap: signed URL downloads bypassing the server are not counted.**
  Presigned GET URL generation is local and does not make a provider request.
  The worker's `transcribe_source` path hands a presigned URL to an external
  model service, so the destination GET request and bytes fetched directly by
  that service are not observed by SAP; only server-proxied recording downloads
  and server-side object reads are counted. Any future browser presigned-download
  endpoint would have the same gap unless it is routed through a counting proxy
  or provider access logs are imported.
- **Other limits.** WebSocket counts measure decoded message payload lengths, not
  TLS/TCP framing. External Postgres speaker-source bytes measure returned audio
  values, not protocol overhead. Shared database/model-cache sampling is a
  periodic size snapshot, not continuous allocation accounting.
