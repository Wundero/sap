# Authentication, authorization, and quotas — design notes

Status: not implemented. The client SDK now has a credential-provider seam (`getAccessToken`, `getHeaders`, `refresh`) and WebSocket token query support, but server enforcement is still a future pass. This document defines a concrete model to implement later without changing the platform's core storage, job, session, or audio contracts.

## Goals

- Authenticate every HTTP and WebSocket caller.
- Authorize each operation against a caller, tenant, and scope.
- Keep durable quota accounting authoritative in Postgres, including across multiple API
  and worker hosts.
- Allow sysadmins to manage credentials and limits without an admin web application.
- Keep speaker consent and external speaker identities the responsibility of the calling
  system.

## Principals and tenancy

A **principal** is an authenticated caller. Support two credential kinds initially:

1. **API key** — long-lived credential created by a sysadmin. Stored hashed; shown once at
   creation. Carries a tenant id, role, optional scopes, and optional expiry.
2. **Service/OIDC token** — signed bearer token validated against configured issuer,
   audience, and JWKS. Its subject maps to a principal and tenant claim.

Every durable resource gets an owning `tenant_id`:

- audio objects, jobs, work items, transcripts, sessions, drafts, speakers, samples,
  conversations, turns, and TTS requests.

The migration path is to add nullable `tenant_id`, backfill it to a default tenant, then
make it non-null and include it in every repository query. Composite indexes should lead
with `tenant_id` where lists are queried. Cross-tenant references must be rejected in
application code and, where practical, by composite foreign keys.

Roles:

- `sysadmin` — manage tenants, credentials, destination visibility, model configuration,
  and quota policies.
- `member` — use speech APIs within the tenant.
- `viewer` — read jobs/transcripts/conversations but not create work or upload audio.

Scopes refine member access: `audio:write`, `jobs:read`, `live:use`, `snippets:write`,
`tts:use`, `conversation:use`, `metrics:read`. Role checks and scope checks are separate;
both must pass.

Speaker `external_id` remains caller-owned. Inside the platform it is unique within a
tenant, not globally.

## HTTP authentication

- `Authorization: Bearer <token>` is required on every `/v1/*` endpoint except `/health`.
- Missing/invalid credentials return `401` with `WWW-Authenticate: Bearer`.
- Valid credentials without permission return `403`.
- Do not accept credentials in URLs for ordinary HTTP endpoints.
- Log request id, principal id, tenant id, route, status, and quota decision; never log
  keys or bearer tokens.

### WebSocket authentication

Browsers cannot set an Authorization header on the WebSocket handshake. Do not put a
long-lived API key in the query string. Instead:

1. Client authenticates over HTTPS and calls `POST /v1/live-tickets` with the requested
   session/conversation and origin/expiry.
2. Server returns a short-lived (60–120 second), single-use ticket bound to principal,
   tenant, resource id, and operation.
3. Client opens `wss://.../stream?ticket=...` or uses the WebSocket subprotocol header.
4. Server consumes the ticket transactionally, creates a scoped connection identity, and
   expires it with the connection.

Authenticated session creation should mint the ticket; a reconnect needs a fresh ticket.
Tickets are hashed at rest like API keys.

## Resource authorization

- Job/session/conversation/transcript reads require same tenant and ownership where
  applicable.
- Upload destination selection is checked against a tenant destination allow-list. A
  destination name being globally configured does not make it callable by every tenant.
- Workers are trusted internal processes: they claim work with a worker service
  credential and operate on the work item's tenant, but still never accept arbitrary
  tenant ids from job payloads.
- Internal model services require a service token or network policy; do not expose them
  publicly.
- Object keys include a random id, never a tenant-supplied path. Authorization checks
  occur before key resolution or streaming.

## Quotas

Quota limits are policy rows, not hardcoded constants. A policy applies to a tenant and
may be overridden per principal. Support an unlimited sentinel for self-hosted deployments.

Initial quota dimensions:

- concurrent active jobs
- concurrent live sessions/conversations
- uploaded bytes per request and per month
- processed audio seconds per month
- LLM input/output tokens per month
- TTS characters per month
- stored audio bytes (sum of retained objects)
- WebSocket connections per tenant
- request rate (requests per minute) as a separate token bucket/rate limit

### Durable accounting

Create:

- `quota_policies(tenant_id, principal_id nullable, dimension, limit_value, window)`
- `quota_usage(tenant_id, principal_id nullable, dimension, window_start, used, reserved)`
- `quota_reservations(id, tenant_id, principal_id, dimension, amount, state, expires_at,
  job_id/session_id/request_id)`
- `usage_events(id, tenant_id, principal_id, dimension, amount, source_id, occurred_at)`

`usage_events` is the audit ledger; counters are derived/maintained transactionally for
fast checks and can be rebuilt. Use UTC fixed windows (calendar month, or rolling 30-day
only if explicitly required). Window boundaries must be documented and tested.

Enforcement pattern:

1. Reject unauthenticated/unauthorized callers before reserving anything.
2. Estimate cost (duration from decoded audio, TTS character count, token estimate).
3. In one transaction lock/create the usage window row, check
   `used + reserved + estimate <= limit`, insert a reservation, and create the job/session.
4. On success, convert reservation to usage; on failure/cancel/expiry, release it.
5. Active concurrency is counted from active reservations/work/session rows, not only
   from finished usage totals.
6. Reservations expire so crashed API/worker processes cannot leak capacity forever.
   A periodic reconciliation releases expired reservations and recomputes counters from
   the ledger.

Use `SELECT ... FOR UPDATE` on the single usage row per tenant/dimension/window; contention
is bounded and correctness is more important than sharding counters initially. If rate
becomes an issue, partition by principal+dimension and use atomic upsert increments with a
conditional `WHERE used + reserved + amount <= limit`.

### Enforcement points

- API: upload size, create job estimate, create live session, conversation turn estimate,
  TTS request character count, WebSocket connection.
- Worker: before expensive model calls verify the reservation still covers the actual
  audio duration; extend or fail with a quota failure rather than starting unbounded work.
- Storage: record logical bytes on upload, finalization, snippet creation, and deletion.
  Object lifecycle expiry should emit deletion usage accounting.
- Retry/requeue must not double-charge: a work attempt references the same reservation and
  only commits usage once at successful completion.

Return `429 Too Many Requests` with a stable JSON error `{"error":"quota_exceeded",
"dimension":"...","retry_at":"..."}` and `Retry-After` for time-window limits. Use `403`
for a hard policy denial where retry cannot help.

## Configuration and bootstrap

- `SAP_AUTH_MODE=disabled|api_key|oidc` (`disabled` only for local development and must
  be explicit).
- Bootstrap sysadmin key through a one-time command or environment secret, stored hashed.
- OIDC config: issuer, audience, JWKS cache TTL, expected tenant claim.
- Never trust client-supplied tenant headers; tenant comes from the credential/token
  claim unless a sysadmin-only impersonation endpoint explicitly allows it.
- Graceful key rotation: accept old and new keys during a configured overlap; keys carry
  `created_at`, `last_used_at`, `revoked_at`, optional `expires_at`.

## Security requirements

- Hash keys/tickets with a slow password hash or HMAC with a server secret; never store
  raw credentials.
- Constant-time comparisons for tokens.
- Limit request bodies before buffering; enforce upload limits while streaming.
- Rate-limit failed auth attempts.
- Sanitize and bound `external_id`, display names, wake phrases, and prompts.
- Do not expose provider credentials or raw object keys in API responses.
- Audit sysadmin changes to credentials, policies, destinations, and quota overrides.

## Test plan for implementation

- Credential hashing/verification and revocation.
- HTTP 401/403 matrix per route and scope.
- WebSocket ticket single-use, expiry, resource binding, and reconnect behavior.
- Cross-tenant read/write attempts rejected.
- Quota reservation/commit/release including concurrent requests at the boundary.
- Crash/expiry reconciliation does not leak reserved capacity.
- Retry does not double-charge.
- OIDC issuer/audience/expiry validation and JWKS rotation.
- Storage byte accounting on upload/delete/retention.

## Rate limits

Quotas cap aggregate consumption; rate limits cap request velocity. Implement both.

- Limits are configured per tenant, with optional principal overrides, for dimensions such
  as HTTP requests/minute, job submissions/minute, TTS requests/minute, conversation turns
  per minute, WebSocket connects/minute, and failed auth attempts per IP/credential.
- API enforcement uses a Postgres-backed fixed/sliding window table for correctness across
  API instances. A local in-memory token bucket may front it for cheap rejection, but the
  database check remains authoritative.
- WebSocket message rate limits apply to audio chunks, draft messages, and control frames;
  violating sustained limits closes the connection with a policy close code.
- Return `429` with `Retry-After` and a stable `rate_limited` error body. Do not reveal
  another tenant's usage or limits.
- Authentication failures are rate-limited by source and credential id, with exponential
  backoff, to slow brute force attempts.

## Model-level circuit breakers

Each model service call (primary/secondary/tertiary ASR, diarization, embeddings, TTS
primary/fallback, LLM) has a logical breaker keyed by `(service, endpoint, model)`.

States:

- `closed` — normal calls flow; track rolling failures and latency.
- `open` — after a configured failure threshold/window, fail fast without calling the
  upstream until a cooldown expires.
- `half_open` — allow a small number of probe requests; close on success, reopen on
  failure.

Behavior:

- Open breakers return a retryable model-unavailable error; HTTP APIs may return `503`
  and workers schedule a retry with backoff rather than burning all attempts immediately.
- For ROVER multi-ASR, an open model breaker omits that model for the attempt; if all
  models are open/failing, the transcription attempt fails retryably.
- TTS primary breaker failure triggers fallback immediately; fallback open returns `503`.
- LLM breaker prevents conversation turns from blocking indefinitely and returns a clear
  retryable error to the stream.
- Breaker state can be process-local for fast decisions, with health/metrics shared through
  Postgres only if consistent multi-host state is required. Correctness does not depend on
  breaker state; it only prevents wasted calls.
- Expose counters for requests, failures, rejected calls, state transitions, and latency;
  alert on sustained open states.
- Avoid charging quota for calls rejected by an open breaker.
