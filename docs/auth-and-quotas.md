# Authentication, authorization, and quotas

Status: **implemented foundation.** Server enforcement is active for API keys, OIDC bearer
tokens, delegated resource grants, single-use WebSocket tickets, app ownership, request
rate limits, failed-auth throttling, and durable quota reservations. The sections below
describe the implemented contract and list the remaining deferred items explicitly.

## Principals and tenancy

A **principal** is an authenticated caller:

1. **API key** — long-lived random 256-bit credential created by a sysadmin, stored only as
   a SHA-256 hash with a `sapk_` prefix. Random API keys do not need a slow password hash;
   the hash is lookup-only and the raw value is shown once. Keys carry a tenant, app,
   role (`sysadmin`, `tenant_admin`, `member`, `viewer`, or `worker`), scopes, optional
   expiry, and revocation timestamp. Tenant keys belong to a `tenant_admin` principal with
   a tenant and no app.
2. **OIDC token** — signed bearer token validated against the configured issuer, audience,
   JWKS URL, and JWKS cache TTL. Subjects must already map to a stored app principal;
   token claims never create tenants or app membership.
3. **OAuth access token** — opaque `sapa_` bearer token issued by sap-server
   through `POST /oauth/token` for the client-credentials grant, valid for 15
   minutes and checked in Postgres on every request. OAuth clients use an app's
   scopes bounded by their registered allowed scopes and can never use admin
   routes. See [oauth-client-credentials.md](oauth-client-credentials.md).
4. **Delegated resource grant** — opaque `sapg_` credential issued by an app for one
   recording, conversation, TTS request, or speaker. Grants carry an app-local `user_ref`,
   role, scopes, expiry, and revocation. Normal handlers reject grants; only explicit
   resource handlers opt in through `require_resource` (plus model reads and
   grant-aware live-ticket issuance).
5. **Recording capability ticket** — short-lived `sapt_` credential minted with
   `POST /v1/live-tickets` by either an app credential or a matching grant. Tickets are
   stored hashed, bound to principal/tenant/app/user/reference/role/scopes/resource,
   one operation (`stream`, `events`, `upload`, or `download`), expiry, and the request
   `Origin` when one was supplied. HTTP uploads/downloads use `Authorization: Bearer` and
   are not consumed on each request. WebSocket tickets are single-use per socket.
   Download/playback always needs a separate `download` capability and cannot be obtained
   from an upload or live connection credential.

Every durable resource is scoped by `tenant_id` and `app_id`. Cross-app resource IDs behave
as missing, while missing action scopes return `403`.

Roles:

- `sysadmin` — manage tenants, apps, credentials, destination visibility, quota policies,
  and other platform configuration.
- `tenant_admin` — tenant-level credential with a tenant and no app. It is intended to
  manage that tenant's apps, clients, usage and limits, cannot read recordings or
  transcripts, and cannot use app or admin routes.
- `member` — use speech APIs within the tenant, constrained by scopes.
- `viewer` — read jobs/transcripts/conversations/recordings/transcripts and model metadata,
  but not create work, stream uploads, or manage grants.

App scopes are `audio:write`, `jobs:read`, `live:use`, `snippets:write`, `tts:use`,
`conversation:use`, `webhooks:manage`, `metrics:read`, `grants:manage`,
`compliance:override`, and `privacy:manage`. Tenant-level scopes are `apps:manage`, `clients:manage`,
`usage:read`, and `limits:manage`. Role checks and scope checks are separate; both must pass.
Revoking a grant requires `grants:manage`; loosening a session above the deployment default
compliance level requires `compliance:override`. Tenant reporting routes require
`metrics:read` for app credentials or `usage:read` (or `metrics:read`) for a
`tenant_admin` credential; app callers are bounded to their app and tenant admins
to their tenant. Delegated grants are rejected on reporting routes. See
[tenant-reporting.md](tenant-reporting.md). App-scoped `privacy:manage` allows an app
credential to export or delete data for its own `Sap-User-Reference`; tenant credentials
cannot use these routes and use each app's own credential separately. See
[privacy.md](privacy.md) and [queues-and-retention.md](queues-and-retention.md).

## Tenants and lifecycle

Tenants move through `pending`, `active`, `suspended`, and `deleting` states. Valid
transitions are `pending → active|deleting`, `active → suspended|deleting`,
`suspended → active|deleting`, and no-op repeats of the current state. A tenant must be
`active` for its tenant, app, OIDC, grant, or live-ticket credentials to authenticate.
Suspension blocks new work, prevents workers from claiming that tenant's work, invalidates
its live tickets, and closes active WebSockets cleanly without deleting stored data.
Deleting removes tenant apps, credentials, recordings, transcripts, audio objects and
chunks, speakers and samples, conversations, TTS requests, webhooks and idempotency rows.
It preserves the tenant row in `deleting` state along with audit, usage, quota-reservation,
and billing records. Storage bytes are removed before the database rows; a failure leaves
the tenant in `deleting` and the delete request can be retried safely.

The sysadmin API manages lifecycle and tenant credentials with
`GET /v1/admin/tenants`, `POST /v1/admin/tenants`, `GET|PATCH|DELETE
/v1/admin/tenants/{tenant_id}` (plus `POST .../suspend` and `POST .../activate`),
`GET|POST /v1/admin/tenants/{tenant_id}/keys`, and `POST /v1/admin/keys/{key_id}/rotate`
(plus the existing revoke route). Rotation issues a
new key while keeping the old key valid for the requested overlap (`0` revokes it
immediately).

Every new tenant receives the deployment default limits from `tenant_default_limits`.
Finite defaults are installed by migration; an operator can override them from
`[tenants.default_limits]` or `SAP_TENANT_DEFAULT_LIMITS` (comma-separated
`dimension=value`). Unlimited (`-1`) must be chosen explicitly. Defaults snapshot onto the
new tenant's tenant-scoped `quota_policies`; changing defaults never changes existing
tenants. For a single-tenant deployment, `sap bootstrap-tenant [name]` creates the first
tenant through the same creation path (the existing `bootstrap-sysadmin` command remains
for the deployment sysadmin credential).

A `tenant_admin` credential manages its tenant through the public API (never admin
routes). Tenant routes require the `tenant_admin` role, a tenant with no app, and the
listed scope; app keys, OAuth tokens, and resource grants receive `403`.

- **Apps** (`apps:manage`): `GET|POST /v1/apps`, `GET|PATCH|DELETE /v1/apps/{app_id}`,
  and `GET /v1/apps/{app_id}/deletion-impact`. Creates accept `Idempotency-Key`,
  lists use `limit`/`cursor`, and `PATCH` requires the current `expected_version`
  (stale versions return `409`). `DELETE` requires a JSON body whose `confirm` equals
  the app id; the impact endpoint and error explain the audio objects, recordings,
  transcripts, sessions, speakers, conversations, keys, OAuth clients, destinations,
  speaker sources, grants, webhooks, and quota policies that are removed. Storage
  objects are deleted before rows, like tenant deletion.
- **App API keys** (`apps:manage`): `GET|POST /v1/apps/{app_id}/keys`,
  `GET|DELETE /v1/apps/{app_id}/keys/{key_id}`, and
  `POST /v1/apps/{app_id}/keys/{key_id}/rotate`. Keys and rotations show the raw
  `sapk_` secret once; reads/lists return metadata only and idempotent responses are
  encrypted at rest. Scopes must be app scopes present on the calling tenant credential;
  viewer keys carry no scopes.
- **OAuth clients** (`clients:manage`): `GET|POST /v1/apps/{app_id}/oauth-clients`,
  `GET|DELETE /v1/apps/{app_id}/oauth-clients/{client_id}`, and
  `POST /v1/apps/{app_id}/oauth-clients/{client_id}/rotate`. These use the same
  client model, rotation semantics, and validation as `/v1/admin/oauth-clients`.
  `allowed_scopes` must be app scopes present on the calling tenant credential, so a
  tenant cannot grant `compliance:override` or other scopes it was not given.
- **Limits** (`usage:read` for reads, `limits:manage` for writes):
  `GET /v1/limits?app_id=&user_ref=` returns tenant limits and current use plus the
  selected app/user override and use. `PUT /v1/apps/{app_id}/limits` lowers an app or
  user limit; values above the tenant limit/deployment bound are rejected and
  `-1` (unlimited) is rejected when the tenant bound is finite. `expected_limit_value`
  detects concurrent changes with `409`.
- **Granted storage/speakers** (`apps:manage`): `GET /v1/apps/{app_id}/destinations`
  and `GET /v1/apps/{app_id}/speaker-sources` are read-only; only sysadmins grant them.
- **Management history** (`usage:read`): `GET /v1/management-history` lists the
  tenant's own audit events with `limit`/`cursor`. Every tenant management change is
  recorded in `admin_audit` with its tenant id, including actions performed by sysadmins
  on that tenant's apps, keys, clients, limits, and lifecycle.

Speaker `external_id` is caller-owned and unique within an app.

## Admin credentials, scopes, and audit

Tenant-level credentials use the `tenant_admin` role with `apps:manage`,
`clients:manage`, `usage:read`, `limits:manage`, `contacts:manage`, and `messages:send`.
App keys, delegated grants, and OAuth client tokens are rejected on tenant-admin routes.
See [email.md](email.md) for email contacts and the restricted panel messaging endpoint.

Existing sysadmin credentials with no scopes keep full access. New deployment/panel
credentials are created with `POST /v1/admin/credentials` and carry at least one scope:

| Scope | Allows |
|---|---|
| `read_only` | All admin GET/list/read endpoints for tenants, apps, keys, quotas, settings, audit, jobs, queues, workers, models, cluster state, evaluations and shadow results |
| `billing` | Admin and model audit reads; future billing/reporting endpoints |
| `tenants` | Tenant lifecycle/state/limits, apps, API keys, and quota policies (read and write) |
| `settings` | Destinations, speaker sources, identity mappings, worker keys, runtime settings, tenant overrides, and model evaluation/promotion/rollback (read and write, except dangerous settings changes) |
| `full` | Every admin operation, including admin credential management and dangerous settings changes (loosening compliance or shortening audit retention with a reason) |

Only `full` access can create, update, rotate, or revoke admin credentials, or widen an
existing credential. Credentials can be rotated through an overlap window with
`POST /v1/admin/credentials/{key_id}/rotate` or `POST /v1/admin/keys/{key_id}/rotate`
(`overlap_seconds: 0` revokes the old key immediately) and revoked with `DELETE
/v1/admin/credentials/{key_id}` or `DELETE /v1/admin/keys/{key_id}`. Secrets are returned
only in create/rotate responses and never in list, read, or audit responses.

The trusted admin panel may send a signed-in person's identifier in `X-Sap-Actor` on any
admin request. sap validates it as a 1..=512 character opaque string, records both the API
key id and reported actor on each audit entry, and never uses the reported actor for
authorization.

Admin resources support list/read/create/update/delete with id cursor pagination and
conflict errors for duplicate names/mappings: tenants (including name and lifecycle),
apps, API keys, quota policies, app destinations, app speaker sources, OIDC identity
mappings, and worker keys. App names, OIDC subjects, user references, secrets, prompts,
keyterms, replacement rules, webhook URLs, and contact addresses are omitted from admin
responses. `apps/{app_id}` delete removes credentials/configuration and rejects an app that
still has content with `409`. `GET /v1/admin/audit` and `GET /v1/admin/model-audit` read
records across tenants with action/target/actor/tenant/model/session filters, time bounds,
cursor pagination, and sanitized before/after values. `GET /v1/admin/audit` and model audit
parameters only expose allowlisted fields; the admin OpenAPI document and the separate
`packages/sap-admin-sdk` typed client stay in sync with the routes.

Admin operations reads under `settings` (and `read_only`) expose metadata without tenant
content: `GET /v1/admin/jobs` and `GET /v1/admin/jobs/{job_id}` return IDs, queue/status
counts, timestamps, safe error codes and models used, never policy prompts, hints,
keyterms, user references, transcripts, results, or raw job errors. `GET /v1/admin/queues`
summarizes per-queue counts, `GET /v1/admin/workers` lists lease owners with active work,
`GET /v1/admin/models` and `GET /v1/admin/models/{model_id}/versions` list configured and
stored versions, and `GET /v1/admin/cluster` reports cluster nodes, hardware, load, loaded
models, placement and per-model metrics. `GET /v1/admin/model-evaluations` and
`GET /v1/admin/model-shadows` read stored gate reports and shadow summaries.

Model lifecycle writes require `settings` (or `full`):
`POST /v1/admin/model-evaluations` records a sanitized gate report,
`POST /v1/admin/models/{model_id}/promote` accepts an inline manifest TOML only after the
latest evaluation for that exact model id, version and checksum passed and after manifest,
licence and pipeline compliance validation succeed, and
`POST /v1/admin/models/{model_id}/rollback` restores the most recently retired version.
Promotion/rollback rewrite the active manifest file atomically, record before/after audit
entries with the reported actor, and reject immutable version conflicts or missing retired
versions with `409`.

Set `SAP_ADMIN_BIND` (or `[server] admin_bind`) to serve admin routes and `/admin/docs` on
a separate private listener; the main API listener then omits them. Without it, the
existing same-listener behavior is unchanged.

## HTTP authentication

- `Authorization: Bearer <token>` is required on every `/v1/*` endpoint except `/health`.
- Missing/invalid credentials return `401` with `WWW-Authenticate: Bearer`.
- Valid credentials without permission return `403`.
- Credential values are never accepted in ordinary HTTP query strings.
- API keys, OAuth secrets, OAuth access tokens, grant tokens, and tickets are
  hashed at rest. Logs never include raw credentials.
- OAuth token and authorization-server metadata endpoints are
  `POST /oauth/token` and `GET /.well-known/oauth-authorization-server`; see
  [oauth-client-credentials.md](oauth-client-credentials.md) for all client
  types, rotation, rate limits, SSRF-safe key fetching, and examples.

### HTTP recording credentials

1. The tenant app authorizes its user and calls `POST /v1/live-tickets` with its app
   credential (or a matching grant), `resource_kind`, `resource_id`, `operation`, and the
   app user reference in the body or `Sap-User-Reference` header.
2. Recording operations are `upload` (HTTP chunk/finalize), `stream` (WebSocket input),
   `events` (recording event stream), and `download` (audio playback). Capabilities are
   short-lived (90 seconds) and bound to tenant, app, user, recording, and operation.
3. Browser HTTP uploads and downloads send `Authorization: Bearer sapt_...`. The token is
   not consumed per chunk/request; it expires and becomes unusable on revocation,
   suspension, or session closure. An upload/stream/events credential is rejected for
   download, and a download credential is rejected for upload/finalize.

### WebSocket authentication

Browsers cannot set an Authorization header on the WebSocket handshake:

1. The app mints a per-socket single-use ticket with `POST /v1/live-tickets` for the exact
   recording/conversation operation (`stream` or `events`).
2. The client opens `/v1/recordings/{id}/stream`, `/v1/recordings/{id}/events/stream`, or
   `/v1/conversations/{id}/stream` with no ticket in the URL.
3. The connection stays pending until its first JSON message:
   `{"type":"authenticate","ticket":"sapt_..."}`. The first frame must arrive within a
   short deadline (3 seconds), is size-limited (2 KiB), and must be the only accepted frame
   before authentication. No session resources or `ws_connections` reservation are
   allocated before it succeeds, and the handshake counts against `requests_per_minute`
   after authentication.
4. The ticket is consumed transactionally on first authentication; replay fails. Tickets
   are never accepted from URLs, cookies, query strings, or `Sec-WebSocket-Protocol`
   headers and such attempts are rejected with `401`. Query credentials are also throttled
   by the existing failed-auth counters.
5. After authentication the server returns `{"type":"authenticated", ...,
   "reconnect_token":"sapr_...", "resume":...}`. Reconnect tokens are stored hashed, bound
   to the exact recording session and operation, rotate on every successful reconnect, and
   expire 15 minutes after the last refresh. They are refreshed while the connection is
   active. Reusing a consumed token closes the session's connections.
6. Reconnection authenticates with `{"type":"authenticate","reconnect_token":"sapr_..."}`
   on the same endpoint. Uploads resume from the acknowledged server position and
   retransmitted frames are idempotent.
7. Grant-backed connection lifetimes end when the grant expires. App key revocation, grant
   revocation, tenant suspension, session finalization/stop, and recording deletion
   invalidate all related tickets and reconnect tokens and close affected connections with
   a fatal `error` frame before closing.

Non-browser clients may send a bearer credential in the WebSocket `Authorization` header.
Pending/handshake rate limits cap unauthenticated handshakes per source per minute and cap
concurrent pending sockets per source. The SDK `RecordingObserver` mints an events ticket
per connection and reuses/rotates its reconnect token; `RecordingUploader` sends the
first-message ticket authentication and reconnect token through the same seam.

## Resource authorization

- App routes require the caller's app ownership and action scopes. Grants are limited to
  their bound resource and role/scopes.
- Upload/model/recording/session/TTS/conversation operations check destination allow-lists
  and app ownership before touching storage.
- Model metadata and file reads are available to valid delegated grants with `ModelsRead`
  permission as well as app credentials.
- Worker credentials are trusted internal credentials bound to claimed work rows; workers
  never accept arbitrary tenant ids from job payloads.
- Internal model services require `SAP_INTERNAL_TOKEN` (shared bearer) on a trusted network;
  `/health` remains open for probes.
- Object keys include random identifiers and are never tenant-supplied paths.

## Quotas

Quota limits are durable policy rows in `quota_policies` for `tenant`, `app`, or `user`
scopes (`user` scope ids are `app_id:user_ref`) and support `limit_value: -1` for unlimited.
A reservation checks every configured scope independently, so a tighter app or user limit
cannot raise a tenant/app limit.

Supported dimensions:

- `concurrent_jobs`
- `concurrent_live_sessions`
- `uploaded_bytes_month`
- `processed_audio_seconds_month`
- `llm_tokens_month`
- `tts_characters_month`
- `stored_bytes`
- `ws_connections`
- `requests_per_minute` (fixed UTC-minute counter table, not a quota reservation)

### Durable accounting and enforcement points

- `quota_reservations` and `quota_reservation_items` hold active reservations for a bounded
  TTL. `quota_usage` tracks `used` and `reserved` per scope/dimension/window; the window is
  the current UTC calendar month for `*_month` dimensions and fixed/current windows
  otherwise. The durable `usage_records` ledger is authoritative for usage attribution and
  rollups; quota reservations settle `quota_usage` without writing duplicate ledger rows.
  Reservations settle actual usage or release on failure/cancel; a periodic reconciler
  releases expired reservations.
- `uploaded_bytes_month` is reserved before `/v1/audio` storage, recording chunk storage, and
  speaker sample storage; `/v1/audio` settles against the actual stored size rather than the
  declared `Content-Length`. Failed uploads clean up blobs, sessions, and recordings.
- `stored_bytes` is enforced transactionally by database triggers over both `audio_objects`
  and staged `session_chunks`, including tenant, app, and user scopes derived from the
  session/grant `user_ref`. Assembly consumes chunk rows and inserts the assembled audio
  object in the same transaction, so chunk bytes are released without double counting.
  Deletion, retention, and sample cleanup release the same gauge.
- `concurrent_jobs` is reserved when jobs are created, including internal assembly and
  transcription retry jobs; reservations are tied to job rows and released on terminal job
  paths. Reservations are created inside the same transaction as the work they cover.
- `concurrent_live_sessions` is reserved by `/v1/sessions`, live recording creation, and
  conversation creation, including user scope from an inline grant. Stopping a conversation
  closes its session and releases the reservation; failed creation/grant validation cleans
  up without leaking rows or reservations.
- `ws_connections` is held for the lifetime of recording, session, and conversation
  WebSockets and released on every disconnect path.
- `tts_characters_month` is reserved before synthesis on `/v1/tts/stream`,
  `/v1/tts/requests/{id}/stream`, conversation turn audio, and conversation socket sentence
  synthesis.
- `llm_tokens_month` reserves an input-based token estimate before calling the provider,
  then settles actual input+output estimate (currently four characters per token because
  providers do not expose usage counts).
- `processed_audio_seconds_month` is reserved before worker decode/model work, then settled
  inside the successful `complete_transcription` transaction. Failed attempts release their
  reservation and retries create a fresh one, so a job is charged once on success.
- `requests_per_minute` applies to authenticated HTTP requests and authenticated
  WebSocket handshakes. Pending unauthenticated WebSockets have a separate per-source
  handshake limit and pending-connection cap.

Quota errors return `429 Too Many Requests` with
`{"error":"quota_exceeded","dimension":"...","retry_at":"..."}` and `Retry-After` for
time-window limits; hard zero-limit denials return `403`. Rate limits return `429` with
`{"error":"rate_limited"}`.

## Failed-auth throttling and rate limits

Failed authentication attempts are counted per fixed UTC minute in
`auth_failure_counters` for both an independent source-IP bucket and the presented
credential/ticket hash bucket. Exceeding 20 attempts blocks further attempts from that
source or credential with `429 rate_limited`. WebSocket first-message ticket/reconnect
failures use the same buckets, and query/cookie/subprotocol credential attempts are
rejected and counted. Successful authenticated WebSocket handshakes consume
`requests_per_minute`; unauthenticated handshakes use the durable
`ws_handshake_counters` per-source limit plus the in-process pending-connection cap. The
normal binary serves with connect-info so the source is the socket address; test servers
without connect-info share the `unknown` source key.

## Configuration and bootstrap

- `SAP_AUTH_MODE=disabled|api_key|oidc` (`disabled` only for explicit loopback local
  development with `SAP_ALLOW_INSECURE_LOCAL=1` and a loopback bind).
- Bootstrap the first sysadmin key once with `SAP_BOOTSTRAP_CONFIRM=1 DATABASE_URL=...
  sap bootstrap-sysadmin`; it prints the key once and stores only its hash.
- API keys/OIDC/worker keys are stored in Postgres, not in the configuration file.
  `SAP_WORKER_KEY` is the worker credential used by worker model calls/internal auth.
- OIDC config: `SAP_OIDC_ISSUER`, `SAP_OIDC_AUDIENCE`, `SAP_OIDC_JWKS_URL`, and
  `SAP_OIDC_JWKS_TTL_SECONDS`.
- OAuth authorization server issuer: `SAP_OAUTH_ISSUER` (default
  `https://sap.local`; set it to the public server origin).
- AWS role workload verification uses the regional STS endpoint derived from the
  role partition and credential region; `SAP_AWS_STS_ENDPOINT` optionally
  overrides it with an `https` origin. See
  [oauth-client-credentials.md](oauth-client-credentials.md#4-aws-iam-role-aws_role).
- Dynamic OAuth client registration: `SAP_OAUTH_CLIENT_METADATA_ENABLED` (default
  `false`), `SAP_OAUTH_MAX_CLIENTS_PER_APP` (default 100),
  `SAP_OAUTH_REGISTRATIONS_PER_MINUTE` (default 10), and
  `SAP_OAUTH_UNUSED_CLIENT_TTL_SECONDS` (default 30 days; `0` disables expiry).
- Sysadmin changes are recorded in `admin_audit`.
- External secret-manager references for configuration secrets are future work; protect
  process environment/config file permissions where secrets are supplied before startup.

## Remaining deferred items

These are intentionally not implemented yet and are documented so behavior is explicit:

- OIDC identity binding supports existing app principals only. Admin credential creation
  does not have request idempotency keys; callers should resolve a conflict before retrying.
- Dynamic client registration is implemented with tenant registration tokens, RFC
  7591/7592, and opt-in client ID metadata documents; browser redirect grants remain
  intentionally refused. OAuth clients and AWS role mappings can be managed by
  sysadmins or, for their own apps, by `tenant_admin` credentials through the tenant API
  above.
- WebSocket message-rate limits (chunks/drafts/control frames per second) are not
  implemented. Concurrent connections are capped by `ws_connections`, authenticated
  handshakes use `requests_per_minute`, and pending handshakes have a per-source limit.
- Model-level circuit breakers described in the platform design are not implemented; failed
  model calls fail the request/job directly or after worker retries.
- Quota provider token counts are estimated rather than read from provider usage payloads.
- `Content-Length` on ordinary `/v1/audio` uploads remains required before streaming;
  token/body streaming bounds beyond the current limit checks are future hardening.
