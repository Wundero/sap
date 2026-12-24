# Authentication, authorization, and quotas design

Status: approved for implementation. This replaces the proposed model in
`docs/auth-and-quotas.md` where the two differ. SAP is greenfield: there are no production
deployments and no compatibility layer is required.

## Intent

Apps authenticate their own users and delegate narrowly scoped access to SAP resources.
SAP authenticates apps, services, and administrators, enforces that each caller only reaches
its own resources, and accounts for expensive work before it starts. Users do not need SAP
accounts, and SAP never becomes the authority for who a person is.

## Identity and ownership

A tenant groups apps and owns aggregate quota. An app is the authority boundary inside a
tenant. A resource has one owning tenant and app. Another app in the same tenant cannot read
or manage it, even with a valid key.

SAP records an app-supplied user reference when issuing delegated access. References are
scoped to the app; equal strings in two apps do not identify the same person. SAP stores no
profile for that reference.

Every request resolves to an immutable caller containing a principal, optional tenant/app,
role, scopes, and optional resource grant. Repository operations require an ownership scope
made of tenant and app. Global service and sysadmin callers cannot use app resource
operations implicitly. Workers act only on work they have claimed, using ownership read from
the stored work item.

## Credentials

Credentials are random 256-bit values returned once and stored as SHA-256 hashes. They are
not low-entropy passwords, so a slow password hash is unnecessary. Credential prefixes select
the verifier. Raw credentials are never logged or stored.

- **App API key** — long-lived, revocable, attached to an app principal. Carries a role,
  allowed scopes, optional expiry, and audit timestamps. Several keys per app support
  rotation.
- **Resource grant** — short-lived and attached to one app, optional app user reference, one
  resource, role, scopes, and expiry. The app creates a resource and grant in one transaction
  or mints another grant for an existing resource. Older grants remain valid until expiry
  unless revoked. Only an app key with management permission can issue or revoke grants for
  that app's resources. Grants are opaque; SAP records what the authenticated app requested.
- **Live ticket** — short-lived, single-use, and bound to a grant, resource, operation, and
  origin where applicable. The connection consumes it transactionally. A live connection
  lasts no longer than its underlying grant, so expiry or revocation forces reconnection
  through the app.
- **OIDC token** — authenticates an already-configured app, service, or sysadmin through a
  validated issuer token mapped to a fixed principal and permissions. OIDC does not
  authenticate end users and does not discover tenants or create access from claims alone.

## Roles, scopes, and operations

Operations are explicit capabilities. Route middleware authenticates; each operation checks
an action name. A role grants a broad set, scopes narrow it, and a resource grant narrows it
again to one resource. Invalid credentials return `401` with `WWW-Authenticate: Bearer`.
Valid callers lacking permission return `403`. Cross-tenant or cross-app resource lookups do
not reveal existence.

`sysadmin` manages tenants, apps, credentials, destination allow-lists, mappings, quota
policies, and audit records through an audited API or bootstrap command. `member` uses
operations allowed by its scopes. `viewer` can read jobs, transcripts, conversations, and
model metadata but cannot create work or change configuration. Workers and internal model
services have separate service identities and cannot use app credentials.

Upload destinations must be allowed for the requesting app. Object keys are random and are
only resolved after authorization. Admin access never silently impersonates an app or user.

## Quotas

Limits apply independently at every configured scope: tenant, app, and user. Every applicable
limit must pass; a lower-level limit cannot raise a tenant allowance. A request reserves
against all relevant scopes in one transaction with the resource or work creation.

Usage has three forms:

- UTC calendar-month totals for uploaded bytes, processed audio, model tokens, TTS
  characters, and similar consumption.
- Current amounts for stored bytes and open connections, which rise and fall with resources.
- Active counts for jobs and live sessions, derived from live reservations.

Unknown costs reserve a ceiling. Workers confirm or extend a reservation before expensive
decoding or model work and renew it with the job lease. Streaming work reserves bounded
increments before accepting input. Successful completion records actual usage and releases
the excess. Failure, cancellation, and expiry release unused capacity without charging.
Retries refer to the same reservation. Accepted data is never deleted to correct an
accounting overrun; further acceptance or processing stops instead.

Usage events are an append-only ledger. Counters are transactionally maintained for fast
checks and can be rebuilt. A reconciler releases expired reservations and verifies counters.
Hard denials return `403`; exhausted time-window or concurrency limits return `429` with a
stable `quota_exceeded` body and retry time.

## Rate limits

Rate limits control request velocity separately from quota and do not consume quota. Durable
Postgres token buckets are authoritative across instances. Limits apply by tenant, app, and
user for operations such as jobs, TTS, turns, and WebSocket connections. Authentication
failures are throttled by source and credential without letting an attacker lock out a key.
Responses use `429`, `rate_limited`, and retry timing. WebSocket message limits close
sustained violations with a policy close code.

## Configuration and operation

`SAP_AUTH_MODE=api_key|oidc|disabled` defaults to authenticated mode. `disabled` is allowed
only with an explicit flag and a loopback listener and creates a fixed local tenant and app.
It cannot be enabled on a public listener. There is no production audit-only authentication
mode.

Bootstrap sysadmin and worker credentials are one-time commands. Both are stored hashed and
shown once. Rotation accepts two keys during a configured overlap. Replacing a key requires
no downtime.

Quota accounting can run before enforcement so operators can see would-be denials. Enabling
a limit does not remove existing data.

## Service boundaries

Workers claim work through a service credential and operate with the claimed item's
ownership. Internal model services require a service credential or network policy and are
not exposed publicly. Storage deletion and retention report byte changes to the same quota
service used by upload and creation.

## Follow-up work

Separate plans cover a JS server SDK for apps, Postgres row-level security as an additional
tenant barrier, local caching in front of durable rate limits, shared state for model circuit
breakers, and circuit breakers themselves. Circuit breakers are availability behaviour, not
part of authentication or quota correctness.
