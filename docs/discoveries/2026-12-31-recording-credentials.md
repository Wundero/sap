# Recording credentials slice (2026-12-31)

- **Capabilities over live tickets:** recording capabilities reuse `live_tickets` with
  operations `upload`, `download`, `stream`, and `events`. HTTP capability resolution is
  non-consuming so an upload credential can send many chunks/finalize calls and a download
  credential can serve range requests; WebSocket ticket consumption remains single-use.
  Download shares `JobsRead` scope with read APIs but is a distinct operation and resource
  binding, so upload/stream/events capabilities cannot read audio and download cannot
  write/finalize.
- **WebSocket authentication:** the HTTP auth middleware lets unauthenticated WebSocket
  upgrades for recording/conversation streams through to the route only when auth is
  enabled. The route accepts no session allocation before the first JSON auth frame is
  consumed; the first frame is bounded (3 s, 2 KiB) and any non-auth/binary/oversized frame
  closes the socket. Local disabled-auth mode still authenticates as the loopback local
  caller at the handshake so existing explicit development mode and tests keep working.
- **Reconnect tokens:** new `recording_reconnect_tokens` stores only SHA-256 hashes and
  binds tenant, app, principal, grant, user reference, resource, session, and operation.
  Consumption rotates the token; presenting a consumed token triggers reuse detection that
  closes all registered connections for that session. `GuardedSocket` refreshes the
  offline window on activity and on a 5 s timer while connected, lazily expires after 15
  minutes offline, and also receives explicit close signals for revocation, suspension,
  session closure, deletion, and reuse.
- **No credential leakage:** query parameters named `ticket`, `access_token`, `token`,
  `credential`, or `authorization`, and any query/cookie/subprotocol value with a SAP
  credential prefix are rejected (`401`) and, for queries, counted in the existing
  failed-auth buckets. The `POST /v1/live-tickets` response keeps `url` as the endpoint
  path without any ticket query so older clients do not build leaking URLs.
- **Store invalidation:** key revocation, app deletion, tenant state changes/deletion,
  grant revocation, recording deletion, and session close (`close_session_input`) delete
  matching tickets and reconnect tokens in the same transaction. Server admin handlers
  also close affected live connections through an in-process registry; the connection
  refresh/tick paths cover cross-process or store-only revocation on the next poll.
- **Generated docs:** OpenAPI public dump also picked up the pre-existing cluster metrics
  route and settings/version fields that were missing from the committed SDK snapshot;
  generated api-types, Zod schemas, and the low-level client were updated manually where
  the local `openapi-typescript` binary was incompatible with the installed TypeScript 7
  package. `generate-zod.mjs --check` and the generated client generation passed.
