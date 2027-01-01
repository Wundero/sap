## 0.1.1 (2027-01-01)

### Features

- Add caller-language speech segments with pause-preferred chunk cuts.
- Derive review confidence and flags from model capabilities.
- Add word-level timing contracts to processing, the API, and SDK schemas.
- Add validated expected-language policy handling, transcript evidence and review flags, and regenerated API SDKs.
- Add a second speech check over audio uncovered by the initial loudness windows.
- Detect and filter invented streaming transcript text and report audit removal counts.
- Add caller-declared local/remote track relationships and conservative post-transcription echo detection that hides marked utterances by default while exposing them with `include_echo=true`.
- Add fixed branded text/HTML email templates and previews, verified tenant contacts and preferences, hashed single-use verification links, unsubscribe links, and a restricted allowlisted panel messaging endpoint with per-tenant and per-address limits.
- Add app-scoped privacy export/deletion and configurable retention policies.
- Add per-tenant spend limits with admin and tenant bounds, configurable UTC reset periods, expected-cost reservations, spend errors, live-session warnings, audit/webhook events, and admin/public APIs and SDK support.
- Add tenant usage and cost reporting endpoints with grouping, time steps, filters, finality and adjustments, CSV/cursors, markup-inclusive tenant prices, usage-only deployment mode, and typed server SDK methods.
- Add browser recording capabilities with bearer HTTP upload/download, first-message single-use WebSocket authentication, hashed rotating reconnect tokens, and scoped revocation/suspension/session-closure handling.

#### Add AWS IAM role OAuth clients verified through STS, admin mapping/audit,

server SDK SigV4 credential helper, and documentation.

#### Add dynamic OAuth client registration with tenant registration tokens, RFC 7591

registration and RFC 7592 read/update/delete, opt-in client ID metadata documents,
scope and client-type bounds, per-app and per-minute limits, unused-client expiry,
SSRF-safe metadata fetching, audit records, and typed server SDK management methods.
Browser redirect, authorization-code, and refresh-token flows are refused with
standard OAuth errors.

#### Add per-tenant budget alert defaults, active/inactive thresholds, once-per-period

coalesced email and webhook alerts, limit-reached notices, alert history, public and
admin APIs, OpenAPI/SDK clients, and webhook events.

#### Add tenant sign-up with invite, approval, open, and closed deployment modes,

single-use invites with presets, verified-email activation and show-once
credential recovery, open-mode limits and rate caps, admin approval/rejection,
notifications, audit, OpenAPI, and SDK support.

#### Add the OAuth client-credentials authorization server with secret,

`private_key_jwt`, and trusted workload OIDC clients, admin management and
rotation, DB-checked revocations, SSRF-safe JWKS fetching, and server SDK token
acquisition helpers.

#### Add the tenant management public API for apps, API keys, OAuth clients,

bounded limits and usage, granted storage/speaker visibility, confirmation-gated
app deletion, tenant audit history, and typed server SDK methods.
