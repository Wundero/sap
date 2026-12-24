# Server SDK, webhooks, and idempotency design

## Intent

Let an application backend use SAP through a typed TypeScript SDK, and notify that backend
when asynchronous work finishes. The app authenticates its own users and identifies itself
to SAP with one app credential. Browser devices continue to use the client SDK.

## Constraints

- The SDK uses web APIs only: `fetch`, `Request`, `Response`, streams, standards-based
  timers, and Web Crypto. Supported runtimes are Cloudflare Workers, Vercel Functions,
  Node.js 22 or newer, and Bun. Runtime dependencies must not require Node APIs.
- One client represents one app and its credential. It does not log in the app's users or
  acquire OIDC tokens. A caller-supplied credential provider may refresh tokens.
- Ordinary server calls use the app credential directly. Resource grants and live tickets
  are explicit methods for provisioning callers that do not have the app credential.
- The public API is the app API. Admin, worker, and model-service operations are not in
  the public SDK.
- HTTP only. WebSockets and realtime transcription remain in the client SDK.
- Postgres is the only authoritative store. The API uses one database for state,
  idempotency records, events, and delivery state.
- Generated TypeScript and Zod contracts come from OpenAPI. Validation is strict for
  inputs and untrusted webhook data. Responses accept added fields from newer servers.

## API contract

Rust types are the source of truth. OpenAPI 3.1 documents are generated with macros from
those types. Public and administrative documents are separate. Public operations have
stable operation IDs. Tests fail if a route in one audience has no documented operation,
or if a documented operation is not mounted.

Generated code is a separate layer from the SDK's developer-facing methods. It supplies
types, validation schemas, and low-level typed operations. The handwritten client owns
credentials, grants, typed errors, retries, and idempotency, so all methods behave
consistently.

## Idempotency

Mutating JSON API operations accept an optional `Idempotency-Key` header. It is scoped to
the authenticated app and operation. The key, request fingerprint, state change, emitted
events, and response are committed in one database transaction. A replay returns the
original status and body. Reusing a key with different input is a conflict. A request
that arrives while the same key is still running does not start another operation.

Keys are retained for 24 hours. The SDK generates a random key once per method call and
reuses it for every attempt of that call, unless the caller supplies one. It does not
derive the key from the request body: two intentional identical requests must remain
distinct. Streaming responses, naturally idempotent operations, uploads, and live
connections do not use this mechanism.

Retries are limited to connection failures, `408`, `429`, and retryable `5xx`, with bounded
backoff and `Retry-After` support. Mutations retry only with an idempotency key. Caller
cancellation does not retry. A `401` may refresh credentials once before retrying a safe
operation or an idempotent mutation.

## Webhooks

An app owns several destinations. Each selects event types, but not individual resources.
Destinations must be public HTTPS URLs without credentials, are never redirected, and
cannot resolve to private, loopback, link-local, or otherwise non-public addresses.
Operators cannot enable internal destinations.

A destination starts pending and must pass a signed HTTP challenge before receiving
events. A deployment may additionally require a DNS TXT challenge. Secret rotation allows
the old and new secrets to verify deliveries during an overlap. Secrets are returned once
and stored encrypted for signing.

An owning operation writes its event and matching destination deliveries in the same
transaction as the state change. Delivery happens separately from transcription work.
Delivery is at least once and unordered, retries with backoff for up to 72 hours, and can
be triggered again through the API. Redelivery keeps the event ID and creates a new
delivery. Receivers deduplicate by event ID and fetch canonical state when acting.

Initial events:

- `job.created` (assembly jobs carry `audio_id: null` until assembled), `job.started`, `job.succeeded`, `job.failed`
- `session.closed`
- `transcript.ready`

Cancellation is not exposed yet, so `job.canceled` is not advertised until a job cancellation operation exists.

Pre-final transcript revisions, partial transcripts, audio chunks, turns, TTS streaming,
and speaker changes are not webhook events. Events carry a stable envelope and the small
set of identifiers needed to fetch details. They do not embed transcripts or other
mutable, potentially large state.

Deliveries use an HMAC-SHA256 signature over a timestamp and the exact request bytes. The
timestamp protects against captured-request replay; legitimate retries are freshly signed.
Signature verification happens before JSON parsing. A valid signed event of a type the
receiver's SDK does not know is acknowledged and exposed through an optional hook rather
than failing forever.

The SDK has a framework-agnostic web `Request` to web `Response` handler that verifies
requests, answers endpoint challenges, validates known events, and calls the app. A
lower-level verifier returns a typed event and rejects endpoint challenges, which are
answered by a separate helper. The SDK does not deduplicate deliveries.

## SDK shape

One `@sam-audio/server-sdk` package exposes:

- the managed client at the package root;
- `/webhooks` for request verification and handling, requiring only the signing secret;
- `/generated` for typed operations without automatic retries or idempotency management.

The public API is implemented in workflow order: asynchronous jobs and transcripts first,
then session management, speakers and samples, then TTS and conversations. Generated
operations cover every public endpoint even when a resource lacks a convenience layer.
