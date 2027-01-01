# Tenant control panel

`apps/tenant-panel` is the small reference tenant control panel for #121. It is
a separate Next.js App Router app with its own Better Auth database and schema,
its own container image, and its own opt-in Compose/Helm deployment. It uses
only the public SAP API through the published `@sam-audio/server-sdk`; it never
reads sap tables or imports admin clients.

It demonstrates sign-up, sign-in, team roles, apps and app credentials, budget
and alerts, contacts and unsubscribe, usage/cost reporting, and a runnable
quick start from a new app to a first transcript.

## Configuration

Copy `apps/tenant-panel/.env.example` and set:

- `TENANT_DATABASE_URL` — separate Postgres database for the panel.
- `TENANT_BASE_URL` — public panel origin used by Better Auth and callbacks.
- `TENANT_BETTER_AUTH_SECRET` — at least 32 characters (`openssl rand -hex 32`).
- `TENANT_ENCRYPTION_KEY` — at least 32 characters; encrypts stored tenant
  credentials with AES-256-GCM. Keep it server-side and back it up separately
  from the database. Changing it makes stored tenant credentials unreadable.
- `SAP_BASE_URL` — public SAP API base URL.
- Optional `TENANT_OIDC_ISSUER`, `TENANT_OIDC_CLIENT_ID`,
  `TENANT_OIDC_CLIENT_SECRET`, `TENANT_OIDC_DISCOVERY_URL`,
  `TENANT_OIDC_SCOPES`, `TENANT_OIDC_LABEL`.

For SAP to build links that land on this panel, set the deployment's email
`panel_url` (`SAP_EMAIL_PANEL_URL`, or `email.panel_url` in settings) to
`TENANT_BASE_URL`, and configure the email backend/outbox on SAP. Sign-up
verification emails are sent by the public sign-up API itself; panel sign-in
links and team invitations are sent through the restricted #126
`POST /v1/email/messages` endpoint using the team's tenant credential. Contact
verification links land on `/verify-email`; optional message unsubscribe links
land on `/unsubscribe`.

## Sign-up, sign-in and email verification

- `GET /v1/signup` supplies the deployment mode; `/sign-up` renders invite,
  approval, open or closed flows and labels waiting/approval states.
- `POST /v1/signup` and `POST /v1/signup/recover` are called through the public
  SDK. Responses stay uniform; closed mode is shown explicitly.
- The fixed #126 verification link points at `/verify-email?token=...`. The
  panel exchanges it with `POST /v1/email/verifications/confirm`. An active
  sign-up (open or invite) returns the show-once tenant credential; the panel
  encrypts and stages it server-side and never renders or returns it. Approval
  mode shows a waiting state; after approval the person recovers the link and
  verifies again to receive the credential. Contact verification tokens show a
  contact-verified state instead.
- Email sign-in uses Better Auth magic links. The link token is prefixed `ml_`
  and sent through #126 `verify_email` with the team credential. The panel
  verifies the Better Auth token, creates the session and claims the staged
  sign-up team for the matching email as owner.
- Optional OIDC uses Better Auth `genericOAuth`. Register the callback
  `${TENANT_BASE_URL}/api/auth/callback/oidc` with the provider. OIDC users with
  no team see an empty team list until they sign up or accept an invitation.

## Teams, roles and isolation

Better Auth manages people and sessions in the panel database. The same schema
holds teams, memberships, invitations, staged sign-ups and sign-up intents.
Each team links to exactly one sap tenant; its tenant credential is stored in
`team.credential_encrypted` and decrypted only in server-only code for public
API calls.

Roles are `owner`, `developer` and `billing`:

- `owner` — manage team members, invitations and roles; manage apps and
  billing.
- `developer` — manage apps, credentials and quick start.
- `billing` — manage budget, limits, contacts and alert preferences.

Only owners can invite, change roles or remove members, and the last owner
cannot be removed or demoted. App create/rename/delete, API keys, OAuth clients,
registration tokens, metadata approvals and quick start require owner or
developer. Budget limits, alerts, contact actions and limit updates require
owner or billing. The UI hides or disables disallowed actions **and** every
server action re-checks the role before decrypting the tenant credential; sap
remains authoritative for all API scope checks. Every `/teams/[teamId]` lookup
joins membership to the signed-in user; a non-member gets `404` even when
changing the URL. Team invitations use single-use hashed tokens sent through
#126 `team_invite`; accepting requires the signed-in email to match the invite.

## Pages

- `/teams/[teamId]` — team members, invitations and roles.
- `/teams/[teamId]/apps` and `/teams/[teamId]/apps/[appId]` — app create,
  rename and delete with server-reported deletion impact; API keys (create,
  rotate, revoke); OAuth clients (`secret`, `private_key_jwt`, `workload`,
  `aws_role`); dynamic registration tokens; metadata document approvals; and
  read-only granted destinations/speaker sources. Tenant scope and app scope
  validation stays in sap.
- `/teams/[teamId]/budget` — current period spend and reserved spend, next
  reset and pending period, admin maximum, tenant limit, tenant-limited alerts
  with active/inactive state and alert history.
- `/teams/[teamId]/contacts` — billing/security/general contacts, verification
  status and resend limits, delete, and optional budget/credential preferences.
  `/unsubscribe?token=...` applies optional-message unsubscribe links.
- `/teams/[teamId]/usage` — usage and cost reports by time, app, user,
  recording and resource type, with filters, grouping, step, cursor paging,
  exact-decimal amounts, current limits (including lowering app/user limits) and
  CSV export through `/teams/[teamId]/usage/csv`. When the deployment disables
  dollars, costs show an explicit notice and usage/CSV remain available.
- `/quick-start` — choose a team and run a guided example: creates an app and
  app API key with `audio:write`/`jobs:read`/`metrics:read`, uploads the chosen
  audio sample through the public API, creates a transcription job, polls until
  the transcript is ready, and shows the transcript and key once. It also shows
  an executable server SDK snippet for repeating the flow.
- `/sign-up`, `/sign-in`, `/verify-email`, `/team/invites`, `/unsubscribe` —
  auth, verification, invitation and unsubscribe flows.

Show-once secrets (API keys, OAuth client secrets, registration tokens and the
quick-start key) are returned by server actions and displayed once in the
browser; they are never persisted by the panel or placed in URLs/query strings.
Tenant credentials never reach the browser.

## Branding, removing pages and replacing the app

All branding, links and navigation live in
`apps/tenant-panel/src/config/panel.ts`: `name`, `shortName`, `logoUrl`,
`colors` (`primary`, `background`, `foreground`, `muted`), `links` (`docs`,
`support`, `privacy`, `terms`), top-level `nav` and per-team `teamNav`. The
layout reads the config and applies the colours as theme variables.

Pages are independent route folders under `src/app`. To remove a page, delete
its route folder and remove its `nav` or `teamNav` entry from
`src/config/panel.ts`; no page imports another page's modules. Shared server
helpers live in `src/lib/server` and do not depend on individual pages. Actions
live inside their page folder, so removing a folder removes its actions too.
Keep `/verify-email` if SAP email verification is configured and
`/unsubscribe` if optional messages are enabled, since #126 builds those links.

Deployers are expected to customise or replace this reference app. The
minimum contract is: use the public SAP API (`@sam-audio/server-sdk`), keep
tenant credentials server-side and encrypted, use #126 for fixed panel emails,
and enforce team membership and roles server-side on every team resource.

## Public-API-only guard

`tests/unit/guard.test.ts` scans the app and fails on imports of
`@sam-audio/admin-sdk`, `apps/admin`, sap crates/store code or admin
credentials. It also restricts direct `postgres`/`drizzle-orm` imports to the
panel's own database seam/schema and rejects admin packages in
`package.json`. `tests/unit/secret-boundary.test.ts` checks client components
and built client chunks for credential markers; `GET /api/session` returns only
the user and team metadata.

## Container, Compose and Helm

Build from the repository root:

```bash
docker build -f apps/tenant-panel/Dockerfile -t sap/tenant-panel .
```

The runtime image runs as UID/GID `10001`, exposes port `3000`, serves
`/api/health`, applies panel migrations on start (disable with
`TENANT_SKIP_MIGRATE=true`) and runs Next's standalone server. It is included
in the CPU images workflow as `tenant-panel` (amd64 + arm64).

Compose is opt-in under the `tenant` profile and binds both the panel and its
separate database to loopback:

```bash
docker compose -f docker/platform-compose.yml --profile tenant up -d --build \
  tenant-postgres tenant-panel
```

Set `SAP_EMAIL_PANEL_URL=http://localhost:3002` and the desired sign-up mode /
email settings on `sap-server`. Open <http://localhost:3002>.

Helm is off by default. Enable it with an existing Secret containing
`database-url`, `better-auth-secret` and `encryption-key` (key names
configurable under `tenantPanel.secrets.keys`):

```bash
kubectl -n sap create secret generic sap-tenant-panel \
  --from-literal=database-url='postgres://tenant:...@postgres:5432/tenant' \
  --from-literal=better-auth-secret="$(openssl rand -hex 32)" \
  --from-literal=encryption-key="$(openssl rand -hex 32)"

helm upgrade --install sap charts/sap --namespace sap \
  --set tenantPanel.enabled=true \
  --set tenantPanel.existingSecret=sap-tenant-panel \
  --set tenantPanel.baseUrl=https://panel.example.com \
  --set tenantPanel.env.SAP_BASE_URL=http://sap-api

# optional OIDC
helm upgrade --install sap charts/sap --namespace sap \
  --set tenantPanel.enabled=true \
  --set tenantPanel.existingSecret=sap-tenant-panel \
  --set tenantPanel.baseUrl=https://panel.example.com \
  --set tenantPanel.env.SAP_BASE_URL=http://sap-api \
  --set tenantPanel.env.TENANT_OIDC_ISSUER=https://idp.example.com \
  --set tenantPanel.env.TENANT_OIDC_CLIENT_ID=sap-tenant-panel
```

Put provider client secrets in the Secret via `tenantPanel.extraEnv`/`envFrom`
rather than plain values. Defaults: `ClusterIP` Service, no ingress
(`tenantPanel.ingress.enabled=false`), no mounted service account token,
non-root security contexts and `/api/health` probes. Run
`HELM=helm scripts/check-tenant-chart.sh` to verify the opt-in resources.

## Security baseline

- Separate database and schema; no sap or admin database access.
- Tenant credentials encrypted at rest (AES-256-GCM, random IV); decrypted only
  in server-only modules; never in page props, `/api/session` or client chunks.
- Better Auth cookies are `HttpOnly`, `SameSite=Lax`, `Path=/` and `Secure`
  when configured/production; no cookie cache so revocation is immediate.
- Magic-link tokens are hashed at rest, single-use and short-lived; unknown
  addresses produce the same accepted response without sending email.
- Restrictive CSP (no frames, objects or base changes), HSTS, nosniff,
  frame-deny and same-origin checks on mutations (`assertSameOrigin`).
- Rate limiting uses the panel database (`/sign-in/magic-link`,
  `/magic-link/verify`); password sign-up/sign-in and reset paths are disabled.
- No committed provider-shaped credential or private-key literal in tests or
  examples; tests use obvious placeholders.

## Tests

```bash
bun run --cwd apps/tenant-panel test          # unit + guard + browser boundary (after build)
bun run --cwd apps/tenant-panel typecheck
bun run --cwd apps/tenant-panel lint
bun run --cwd apps/tenant-panel build
TENANT_TEST_DATABASE_URL=postgres://tenant:tenant@localhost:55435/tenant \
  bun run --cwd apps/tenant-panel test:integration
bun run --cwd apps/tenant-panel test:browser
docker compose -f docker/platform-compose.yml --profile tenant config
HELM=helm scripts/check-tenant-chart.sh
```

Integration tests need a Postgres database and exercise magic-link sign-in
through #126, sign-up verification and credential encryption, approval mode,
team isolation and owner/developer/billing role checks, including the shared
team API helper's role gate. Browser tests need `tenant-postgres` (or
`TENANT_TEST_DATABASE_URL`/`TEST_DATABASE_URL`) and Playwright Chromium; they
start a local mock SAP API and cover sign-up, app/API key/OAuth client/
registration token management with show-once secrets, budget/contacts,
usage/cost pages with CSV and dollars-off behavior, role-gated UI, cross-team
404s, credential boundaries, and the quick-start upload-to-transcript flow.
