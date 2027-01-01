# Multi-tenant platform, usage and observability design

**Status:** approved for implementation

**Issues:** #105–#122 and #124–#126. #122 is the tracking issue.

## Goal

Let a deployment run sap as a multi-tenant service: account for resource use and
cost, let tenants manage their own apps and credentials, and give admins and
tenants separate control panels. A single-tenant deployment is the same system
with one tenant. sap is not itself offered as a public hosted service.

## Confirmed decisions

- This pass opens a single linear stack of pull requests against `main`. Nothing
  is merged during the pass; the reviewer will do a separate integration review.
- There are no deployments whose data must be migrated. Breaking schema and API
  changes are allowed.
- The admin panel is a real deployment component. The tenant panel is a small,
  functional demonstration of the public API and server SDK; deployments are not
  expected to run it unchanged.
- The durable usage ledger supersedes `usage_events`. Quota reservations remain
  separate, and charges and usage queries derive from the ledger.
- OpenTelemetry instrumentation is always active. Measurements are written to
  the durable ledger and Postgres performance summaries before any export.
  Exporters are optional and never the source of truth.
- All metered operations have a cost estimator. A missing estimator is a defect:
  a test enumerates all operations and runtime fails closed with a clear error.
  An unconfigured price is `$0`, marked unpriced, and never triggers a limit. An
  explicitly configured zero price is accepted as zero.
- Compliance is configured through retention and audit settings, not named
  presets. sap's settings are authoritative for its data. sap also records the
  expected lifecycle of external storage and treats an earlier external
  deletion as an actual deletion, including for costing.
- GDPR export and deletion are app-scoped public APIs using an app's own user
  reference. Export excludes usage and cost. Deletion overrides content
  retention, removes the app's user mapping, and leaves usage and audit records
  under an internal ID. A later user with the same reference gets a new ID.

## Identity and access

### Tenant, app and user

A tenant owns apps. A person using an app is identified only by the app's own
user reference; the same value in two apps is two users. Each app user also has
a stable internal sap ID. Admins receive the internal ID only. The tenant API
may return the app reference for that app.

Tenant states are `pending`, `active`, `suspended` and `deleting`. A new tenant
receives the deployment's current default limits and spend defaults. The setup
path creates the first tenant for a single-tenant deployment through the same
code. Suspension stops new work and ends live sessions without deleting data;
deletion removes content and credentials under the retention rules.

Credentials can belong to a tenant (`tenant_admin`) or an app. Tenant
credentials manage a tenant's apps, clients, usage and limits, but cannot read
recordings or transcripts or use admin routes. App credentials can name an end
user through an explicit optional input carried on API requests, uploads,
WebSockets and speech calls. The value is scoped to the app and never logged.
The server SDK may read an app-owned cookie and forward it as that input; sap's
public API does not authenticate app credentials or user references with
cookies.

### OAuth and workloads

sap-server is the OAuth authorization server for the client-credentials grant.
Clients are servers with a secret, servers with a registered signing key, or
trusted cloud workloads. Tokens are short-lived and carry the existing scopes,
bounded by the client's allowed scopes. OAuth clients never reach admin routes.

Generic workload trust uses OIDC issuers and exact issuer, audience and subject
rules. AWS workload support is a follow-up stacked on that work: a service
assumes a configured IAM role, signs a token-exchange request with SigV4, sap
verifies the caller through STS, matches the role ARN to an app, and issues a
normal short-lived sap token. Several role ARNs may map to one app. Services do
not sign every sap API request.

### Tenant foundation (implemented in #112)

Migration `0037` adds tenant states `pending`, `active`, `suspended` and `deleting`, a
single `tenant_admin` principal and credential family per tenant, and deployment defaults
in `tenant_default_limits` with explicit `-1` for unlimited. New tenants receive a
snapshot of the current defaults; the `sap bootstrap-tenant` path creates the first
single-tenant deployment tenant through the same code. Suspension blocks authentication
and new work, stops worker claims, invalidates live tickets and closes active WebSockets
without deleting data. Deletion removes content and credentials in stages, deleting
storage bytes before database rows and leaving the tenant row in `deleting` so retries are
safe and audit/usage/billing records remain addressable. Tenant-level scopes
`apps:manage`, `clients:manage`, `usage:read` and `limits:manage` are defined here; the
broader tenant and admin APIs consume them in later slices.

### Admin identity

People sign in to the admin panel through AWS IAM Identity Center or another
configured OIDC/SAML provider. Identity Center is the supported AWS path for an
organization account and username/password; sap never receives AWS passwords.
The panel maps allowed groups or identities to viewer, billing, operator and
owner roles.

The admin panel server holds deployment-created, role-scoped admin credentials.
No admin credential reaches a browser. For each request the server selects the
credential matching the signed-in person's role and sends that person's subject
as the actor reported by the panel. sap enforces the credential's scopes and
records both the credential and the reported actor in its audit log. Per-user
admin token exchange is not part of this pass.

## Browser recording credentials

The tenant app authorizes its user, then calls sap with its app credential to
create a recording or connection operation. sap returns a short-lived capability
scoped to the tenant, app, user, recording and operation. Download and playback
always require a separate credential.

- HTTP uploads and downloads use `Authorization: Bearer`.
- A WebSocket connection is pending until its first message authenticates. It
  must arrive within a short deadline, is size-limited, and is the only accepted
  message before authentication. sap allocates no recording session resources
  until it succeeds. Tickets do not go in URLs, cookies or subprotocol headers.
- Each WebSocket gets its own single-use ticket.
- After authentication, sap issues a single-use reconnect token for the same
  recording session and exact operation. Tokens are stored hashed, rotate on
  successful use, are refreshed while connected, and expire after 15 minutes
  offline. Reuse of a consumed token closes the session's connections.
  Reconnection resumes from the last acknowledged upload position so data is
  not stored twice.
- App revocation, tenant suspension and session closure invalidate all tickets
  and reconnect tokens and close affected connections.

## Usage and observability

Instrumentation emits one measurement path for each operation. That path writes
an append-only usage record and updates performance summaries in Postgres.
OpenTelemetry exporters observe the same operations when configured; export
failure never blocks work. Traces may contain internal IDs but no transcripts,
prompts, speaker names or user references. Metrics never label by tenant, app,
user or recording.

Usage records identify who, what, where, how much, quality and billing class.
They carry idempotency keys and are written with work results so retries, lost
leases and crashes neither lose nor duplicate use. Rollups are rebuildable.
Overhead has an explicit cause and is never billed to a tenant: failed attempts
caused by sap, shadow models, re-embedding, evaluation, email and shared
services. Detail and rollup retention are separate settings.

Model services return measured GPU, CPU and memory use with responses,
including failures and streaming intervals. Shared batch and model memory are
divided among users. Machines heartbeat with identity, hardware, instance type
and uptime so attributed plus idle time reconciles to uptime. Storage accounts
for byte-hours until actual deletion, object requests and network bytes;
external lifecycle deletion is detected and recorded. Missing measurements are
estimates and marked as such.

Costs are exact decimal USD. Price selection is operator override, then AWS
list/spot price or documented AWS rate, then `$0` marked unpriced. Each record
keeps the prices and markup used. Attributed, idle and overhead cost reconcile
to the full machine and storage cost; idle, overhead and email are admin-only.
Tenant price is cost plus a per-tenant markup. Recalculation is explicit and
audited. Period spend limits use tenant price and reserve expected cost before
work, under the existing quota reservation mechanism. Accepted work finishes;
new work over the limit fails with the reset time. Limits, alerts and reset
period follow #124.

Performance data and admin usage/cost reporting always come from Postgres so
they work without an exporter. Minute summaries cover every replica and
percentiles are combined correctly. OpenTelemetry adds traces, detailed metrics
and optional Prometheus endpoints on protected listeners.

## Email, contacts and sign-up

sap sends through one outbox-backed delivery interface: SES v2 using the AWS
credential chain or SMTP with TLS, chosen explicitly with no automatic fallback.
Messages enter the outbox in the transaction that caused them. Retries,
permanent failures, bounces, complaints and provider rate limits are handled;
addresses are encrypted, never logged and purged on their retention schedule.
Email is admin-only cost.

Each tenant has verified billing, security and general contacts managed by the
public API. Messages are fixed, translated catalogs in text and HTML, never
contain recording content, user references or credentials, and link to a
configured address. Panels use a restricted authenticated endpoint with an
allowlist of message types and no free text.

Sign-up supports `invite`, `approval`, `open` and `closed`. Every mode verifies
email before activation or credential release. Open mode is genuinely callable
without a trusted panel: it relies on verified email, rate limits, low limits
and a deployment-wide cap. Forks may add CAPTCHA or their own attestation. A
lost first credential response is recovered by re-verifying the email and
issuing a new credential rather than storing the original secret. Sign-up
responses do not reveal whether an address or invite exists.

## Control panels

Both panels are separate Next.js applications with separate images, databases
and Better Auth schemas. Shared UI lives in one internal package. The admin API
credential stays on the admin panel's server. The tenant panel uses only the
public API and published server SDK, with a test or lint rule blocking admin
client and database imports. It is a functional skeleton covering sign-up,
apps, clients, budget, contacts, usage and team; it is not production-hardened
for general hosting.

## Delivery

Work is implemented in a single linear GitHub stack. Shared contracts that
later PRs consume are at the bottom. Independent slices can be built in
parallel, then ordered and rebased into the stack; migration numbers, generated
OpenAPI/SDK files, lockfiles and Compose/Helm integration remain under the
integrator's control. Every PR stays open for review.
