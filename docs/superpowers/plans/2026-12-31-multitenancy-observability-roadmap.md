# Multi-tenant platform implementation roadmap

> **For agentic workers:** This is the ordering and ownership plan for a single
> linear stack of PRs. Before editing, read the design spec and the issues named
> for your slice. Each slice owner writes its own failing tests first, keeps the
> change inside its slice, runs the affected checks, and commits atomically.

**Goal:** Implement issues #105–#122 and #124–#126 as one open GitHub stack.

**Design:** `docs/superpowers/specs/2026-12-31-multitenancy-observability-design.md`

**Stack rule:** every branch is based on the PR immediately below it. Nothing is
merged to `main` during this pass. Independent slices may be built from the same
lower branch in parallel, then rebased into stack order. The integrator owns
stack order and shared files (migrations, generated OpenAPI/SDK output,
lockfiles, Compose/Helm wiring).

## Migration allocation

Use at most the allocated migration number unless the integrator grants another.
One migration file per PR is normally enough; it may contain several statements.

| PR | Branch | Migration | Issues |
|---|---|---|---|
| 0 | `mt/00-design` | none | #122 design |
| 1 | `mt/01-tenants` | 0037 | #112 |
| 2 | `mt/02-admin-auth-api` | 0038 | #117 |
| 3 | `mt/03-admin-ops-api` | 0039 | #117, #120 API needs |
| 4 | `mt/04-settings` | 0040 | #118 |
| 5 | `mt/05-telemetry` | 0041 | #105 |
| 6 | `mt/06-ledger` | 0042 | #106 |
| 7 | `mt/07-compute-usage` | 0043 | #107, rest of #105 |
| 8 | `mt/08-storage-network` | 0044 | #108 |
| 9 | `mt/09-costs` | 0045 | #109 |
| 10 | `mt/10-oauth` | 0046 | #114 |
| 11 | `mt/11-aws-roles` | 0047 | AWS workload follow-up |
| 12 | `mt/12-tenant-apps` | 0048 | #113 |
| 13 | `mt/13-dcr` | 0049 | #115 |
| 14 | `mt/14-admin-reporting` | 0050 | #110 |
| 15 | `mt/15-tenant-reporting` | 0051 | #111 |
| 16 | `mt/16-email-delivery` | 0052 | #125 |
| 17 | `mt/17-email-messages` | 0053 | #126 |
| 18 | `mt/18-spend-limits` | 0054 | #124 |
| 19 | `mt/19-budget-alerts` | 0055 | #124 |
| 20 | `mt/20-privacy` | 0056 | GDPR, retention, compliance |
| 21 | `mt/21-signup` | 0057 | #116 |
| 22 | `mt/22-recording-credentials` | 0058 | browser recording credentials |
| 23 | `mt/23-admin-panel-auth` | none in sap-store | #119 |
| 24 | `mt/24-admin-panel-reporting` | none | #120 |
| 25 | `mt/25-admin-panel-operations` | none | #120 |
| 26 | `mt/26-tenant-panel-auth` | none in sap-store | #121 |
| 27 | `mt/27-tenant-panel-apps` | none | #121 |

## Slices

1. **Tenants (#112).** Tenant states, tenant credentials with overlap and
   revocation, `tenant_admin`, scopes, default limits, setup-created first
   tenant, suspension and deletion without breaking billing/audit obligations.
2. **Admin API core (#117).** Scoped admin credentials and rotation, audit actor
   reporting, resource CRUD/list/read endpoints, privacy allowlist, filtered
   audit reads, admin OpenAPI/client foundation.
3. **Admin operations API (#117/#120).** Read endpoints for jobs, queues,
   workers, models and cluster state; model evaluation, shadow and
   promotion/rollback endpoints needed by the panel; no tenant content.
4. **Runtime settings (#118).** Versioned validated settings, locking, previews,
   restore, export, conflict detection, propagation and reported version,
   per-tenant overrides, strong permission and reason for loosening.
5. **Telemetry core (#105).** Always-on instrumentation and trace propagation,
   durable minute summaries in Postgres, protected optional Prometheus/OTLP,
   label/sensitive-attribute guard, export isolation, Compose/Helm collector and
   dashboard. Model/machine metric completion follows with #107.
6. **Usage ledger (#106).** Append-only ledger superseding `usage_events`,
   app user references, idempotent writes with work, overhead causes, rebuildable
   rollups, separate detail/rollup retention, quota reservation integration and
   operation coverage.
7. **Compute measurement (#107).** Versioned model-service usage contract,
   GPU/CPU/memory measurement including failures and streaming, shared batch and
   model-memory attribution, in-process parity, machine heartbeats and
   reconciliation, machine/model OTel metrics.
8. **Storage and network (#108).** Local/S3 byte-hours, object request counts,
   network by destination class, abandoned multipart cleanup, external lifecycle
   deletion detection, shared disk/database/model storage overhead, signed URL
   accounting or documented gap.
9. **Costs (#109).** Exact-decimal USD engine, price precedence, AWS list/spot
   rates with documented fixtures, custom machine/storage/request/network/email
   prices, machine splitting, markup history, idle/overhead separation, price
   snapshots and audited recalculation. Every metered operation has an estimator
   and the registry is covered by a completeness test.
10. **OAuth (#114).** Client-credentials authorization server, secret,
    `private_key_jwt`, generic trusted workload OIDC, short-lived DB-checked
    tokens, metadata, rotation, rate limits, SSRF protection, admin-route
    rejection, SDK token support.
11. **AWS roles.** Configurable IAM role ARNs mapped to apps (many roles may map
    to one app), SigV4/STS token exchange for a normal short-lived sap token,
    replay protection, docs and examples.
12. **Tenant apps API (#113).** Tenant-authenticated CRUD for apps, keys, OAuth
    clients, limits, granted storage/speakers, management history, pagination,
    idempotent creates, conflict detection, confirmation for deletion, public
    OpenAPI and SDK.
13. **Dynamic registration (#115).** Registration tokens, RFC 7591/7592,
    metadata documents off by default, scope caps, revocation, per-app/min limits,
    expiry, SSRF/size/time/redirect limits, audit and unknown-field handling.
14. **Admin reporting (#110).** Admin usage, cost, machine, performance and
    overhead APIs with multi-grouping, time steps, filters, CSV, stable cursors,
    replica-combined percentiles, estimation/unpriced/settling indicators,
    admin-only privacy and generated client.
15. **Tenant reporting (#111).** Public usage/cost and recording-cost APIs,
    finality and adjustments, markup-inclusive prices, app vs tenant visibility,
    CSV/cursors, `metrics:read`, usage-only mode and typed SDK methods.
16. **Email delivery (#125).** Outbox-backed SES v2/SMTP with explicit selection,
    retries, permanent errors, bounce/complaint verification, rate limits,
    encrypted addresses, retention, admin metadata, cost events, Compose catcher
    and test command.
17. **Email messages (#126).** Verified contacts, fixed translated text/HTML
    templates, hashed expiring single-use links, restricted panel endpoint,
    allowlisted message types, link construction, rate limits, unsubscribe,
    privacy tests and message previews.
18. **Spend limits (#124).** Period schedule with calendar edge cases, admin and
    tenant limits, default inheritance, cost reservations, fail-closed limit
    errors and reset time, live-session warning/close, immediate limit changes,
    APIs and SDK.
19. **Budget alerts (#124).** Threshold alerts once per period, multi-threshold
    coalescing, limit-reached alert, inactive alerts above lowered limits,
    email/webhook delivery, admin/public APIs, events and panel data.
20. **Privacy and retention.** App-scoped GDPR export/delete by app user
    reference, asynchronous jobs, no cost/usage in export, deletion overriding
    content retention, billing/audit IDs retained, new internal ID after
    deletion, configurable retention/audit policy and external lifecycle
    awareness.
21. **Sign-up (#116).** Four modes, invites with presets, approvals, open-mode
    rate limits and deployment cap, verified email before activation or
    credential release, lost-response recovery, indistinct responses, admin
    notifications and panel skeleton support.
22. **Recording credentials.** App-minted, short-lived capabilities bound to
    tenant, app, user, recording and one operation. HTTP uses bearer auth;
    WebSockets authenticate with a one-time first message, one ticket per socket,
    and hashed rotating reconnect tokens for the exact same operation with a
    15-minute offline window. Reconnect resumes from the acknowledged upload
    position; reuse closes connections. Downloads use a separate credential.
    Replace the query-string live-ticket browser flow while retaining non-browser
    header authentication where appropriate.
23. **Admin panel auth (#119).** `apps/*` workspace, Next.js admin shell,
    Better Auth schema, OIDC/SAML including IAM Identity Center, local simulated
    provider, role-to-scope credential selection on the server, reported actor,
    sign-in protections, container and off-by-default deployment.
24. **Admin panel reporting pages (#120).** Overview, usage/costs, overhead,
    performance, machines and audit pages through the admin API only, with URL
    filters, CSV, states, accessibility and browser tests.
25. **Admin panel operations pages (#120).** Tenants/detail/defaults, email,
    models/settings and admin access pages, including previews, restores,
    conflicts, dangerous confirmations, role-aware UI and browser tests.
26. **Tenant panel shell and access (#121).** Separate Next app and database,
    email/OIDC sign-in, sign-up modes, team roles, quick start, config file,
    public-API-only guard and off-by-default container.
27. **Tenant panel API demos (#121).** Apps, clients, registration tokens, API
    keys, budget, contacts and usage/cost pages demonstrating the public API and
    server SDK, with browser tests and replaceability docs.

## Cross-slice constraints

- No admin response may return tenant content or personal data. Add allowlist
  tests when introducing or changing admin response types.
- Every new metered operation must declare its cost estimator and usage units;
  the completeness test fails when one is missing.
- Every new tenant-scoped route needs isolation tests for tenant, app and grant
  credentials.
- Migrations are additive and use the allocated number. Avoid editing generated
  files another slice owns; report needed changes to the integrator.
- Update the public and admin OpenAPI documents and generated clients in the
  slice that changes the API. Keep them out of parallel branches where possible.
- Compose and Helm changes stay opt-in and off by default for panels and
  telemetry exporters.
- Run the package-level checks from `AGENTS.md`; do not run workspace-wide
  formatting on legacy code.
