# Admin control panel

`apps/admin` is the deployment control panel. The foundation and sign-in slice
(#119) provides the application foundation, sign-in, access control and
deployment wiring; #120 adds the reporting pages plus the operations pages for
tenants, defaults, email, models, settings and admin access. The panel has its
own Next.js image, Better Auth database and schema, and never reads sap's
tables.

The panel is **opt-in and off by default** in Compose and Helm. It is not public
by default: Compose binds it to loopback, and Helm exposes only a `ClusterIP`
Service unless `adminPanel.ingress.enabled=true` is set explicitly.

## Components

- `apps/admin` — Next.js App Router app, Better Auth (SSO plugin, OIDC + SAML),
  Drizzle/Postgres migrations, server-only admin client seam and panel CLI.
- `apps/admin-test-idp` — local simulated OIDC + SAML identity provider for
  Compose and tests. It generates ephemeral test credentials at runtime; no
  private key or certificate is committed.
- `packages/sap-ui` (`@sam-audio/ui`) — internal shadcn/ui primitives shared
  with the later tenant panel.
- `docker/platform-compose.yml` — additive `admin`, `admin-postgres` and
  `admin-idp` services under opt-in profiles.
- `charts/sap` — additive `adminPanel.*` values and templates (off by default,
  `ClusterIP` Service, ingress disabled by default).

## Roles, admin scopes and credentials

Panel roles map to the admin scopes from #117:

| Panel role | Admin scopes |
|---|---|
| `viewer` | `read_only` |
| `billing` | `read_only`, `billing` |
| `operator` | `read_only`, `tenants`, `settings` |
| `owner` | `full` |

These are the admin credential scopes enforced by `POST /v1/admin/credentials`
on the sap server; `full` cannot be combined with narrower scopes. The
deployment creates one role-scoped SAP admin credential per role and gives it
to the panel through server-only environment variables:

```
SAP_ADMIN_CREDENTIAL_VIEWER
SAP_ADMIN_CREDENTIAL_BILLING
SAP_ADMIN_CREDENTIAL_OPERATOR
SAP_ADMIN_CREDENTIAL_OWNER
```

For each request the Next server selects only the credential matching the
signed-in person's role; a missing credential fails closed and never falls back
to a higher-privileged key. No credential is returned by a page, `/api/session`,
or included in client bundles. `tests/unit/secret-boundary.test.ts` updates the
server-only boundary and scans client components and built client chunks for
credential markers; the browser suite also asserts credentials, `Authorization`
headers and actor headers never reach the browser.

The server client seam uses the generated `@sam-audio/admin-sdk` client via
`apps/admin/src/lib/server/admin-client-core.ts` and `admin-client.ts`:
`createPanelAdminClient(session)` / `createServerAdminClient(role, actor)`.
On every request the generated client attaches
`Authorization: Bearer <role credential>` and the signed-in person's subject
as the `x-sap-actor` reported-actor header. The generated client covers the
full admin API, including reporting, admin operations, email, spend, sign-up
and privacy endpoints. Later pages call the typed admin client methods on the
server only; no credential or actor header is ever constructed in browser code.

## Sign-in and authorization

Email/password and public sign-up are disabled. Every deployment configures at
least one OIDC or SAML identity provider; both can be enabled at once and the
sign-in page shows one button per provider.

- **OIDC** — `ADMIN_OIDC_ISSUER`, `ADMIN_OIDC_CLIENT_ID`,
  `ADMIN_OIDC_CLIENT_SECRET`, optional `ADMIN_OIDC_DISCOVERY_URL`,
  `ADMIN_OIDC_SCOPES`, `ADMIN_OIDC_AUTHORIZATION_ENDPOINT`,
  `ADMIN_OIDC_TOKEN_ENDPOINT`, `ADMIN_OIDC_USERINFO_ENDPOINT`,
  `ADMIN_OIDC_JWKS_URL`, `ADMIN_OIDC_LABEL`.
- **SAML** — `ADMIN_SAML_METADATA_URL` or `ADMIN_SAML_METADATA_XML` (or manual
  `ADMIN_SAML_IDP_ENTITY_ID` + `ADMIN_SAML_IDP_CERT`),
  `ADMIN_SAML_SP_ENTITY_ID`, optional `ADMIN_SAML_ENTRY_POINT`,
  `ADMIN_SAML_LABEL`. SAML assertions must be signed and timestamps are
  required; deprecated algorithms are rejected. The SP metadata is served at
  `${ADMIN_BASE_URL}/api/auth/sso/saml2/sp/metadata?providerId=saml` and ACS at
  `${ADMIN_BASE_URL}/api/auth/sso/saml2/sp/acs/saml`.

Both providers' callback URLs in the provider configuration:

- OIDC callback: `${ADMIN_BASE_URL}/api/auth/sso/callback/oidc`
- SAML ACS: `${ADMIN_BASE_URL}/api/auth/sso/saml2/sp/acs/saml`

### First owner, invites and company groups

- **First owner** — one-time command creates the owner identity (issuer +
  subject), matched exactly on first sign-in:

  ```bash
  bun run --cwd apps/admin admin first-owner \
    --issuer https://idp.example.com --subject <subject> --email owner@example.com
  ```

  Running it again fails. In the container use
  `docker compose ... run --rm admin first-owner ...`.
- **Invites** — invite an exact issuer/subject identity or an email address:

  ```bash
  bun run --cwd apps/admin admin invite --role billing --email person@example.com
  bun run --cwd apps/admin admin invite --role operator \
    --issuer https://idp.example.com --subject user-123
  ```

- **Allowed company groups** — map groups from
  `ADMIN_GROUP_CLAIM` (default `groups`) to roles with `ADMIN_ALLOWED_GROUPS`:

  ```
  ADMIN_ALLOWED_GROUPS=sap-admins:owner,sap-billing:billing,sap-ops:operator,sap-viewers:viewer
  ```

  For OIDC the claim is read from userinfo and the verified ID token. For SAML
  the IdP must emit the group name as an assertion attribute. Multiple groups
  choose the highest role.
- Anyone who signs in without the first-owner identity, an invite, or an
  allowed group is rejected at sign-in (`not_authorized`). A previously
  authorized user who loses access is also denied on every request and sees a
  no-access page with sign out.

### Removing access immediately

```bash
bun run --cwd apps/admin admin remove --email person@example.com
bun run --cwd apps/admin admin remove --issuer https://idp.example.com --subject user-123
```

Removal revokes the panel member, revokes matching pending invites, deletes all
Better Auth sessions for the linked user, and records the email/identity as
revoked so a later group sign-in cannot silently restore access. Active browser
requests are rejected on the next request, and the browser tests verify the
session ends immediately.

### Recent auth and second factor

- Sensitive actions must call `requireSensitiveAction()` from
  `src/lib/server/session.ts` (also `requireRecentAuth()`). It enforces
  `ADMIN_RECENT_AUTH_SECONDS` (default 300) against the session sign-in time;
  stale actions receive `recent_auth_required` and the UI can redirect to
  `/sign-in?reauth=1`. Better Auth's `session.freshAge` is set to the same
  window.
- Set `ADMIN_REQUIRE_MFA=true` to require a provider-declared second factor at
  sign-in and on every request. The panel accepts `amr` values listed in
  `ADMIN_MFA_AMR_VALUES` (default `mfa,otp,hwk,sms,totp`), `acr` values listed
  in `ADMIN_MFA_ACR_VALUES` (any `acr` containing `mfa`/`multi-factor` also
  matches), or a truthy `mfa` claim/attribute. For SAML the IdP must emit the
  `groups` plus `mfa`/`amr`/`acr` attributes (Better Auth's SAML mapping
  exposes these extra attributes to the resolver). For OIDC they are read from
  the verified ID token/userinfo claims.

> **Provider note:** `ADMIN_REQUIRE_MFA` can only enforce what the identity
> provider asserts. IAM Identity Center enforces MFA itself, but its standard
> SAML attribute mappings do not expose MFA context; if you need the panel to
> check MFA, use an IdP that emits `amr`/`acr`/`mfa` (or map a custom attribute)
> and enable the requirement only after confirming a real sign-in carries it.

### AWS examples

**AWS IAM Identity Center (SAML)**

1. In IAM Identity Center, create a custom SAML 2.0 application. Set the ACS
   URL to `${ADMIN_BASE_URL}/api/auth/sso/saml2/sp/acs/saml` and the application
   SAML audience to your `ADMIN_SAML_SP_ENTITY_ID`
   (default `${ADMIN_BASE_URL}/saml/metadata`).
2. Map attributes: `email` → `${user:email}`, `displayName` →
   `${user:displayName}`, and `groups` → your group attribute (for example
   `${user:groups}`); map the resulting group names in
   `ADMIN_ALLOWED_GROUPS`.
3. Download the IAM Identity Center application SAML metadata XML and supply it
   as `ADMIN_SAML_METADATA_XML` (or host it at an HTTPS URL in
   `ADMIN_SAML_METADATA_URL`). Set `ADMIN_SAML_SP_ENTITY_ID` and
   `ADMIN_SAML_ENTRY_POINT` if your provider requires the explicit values.
4. Enforce MFA in IAM Identity Center. Leave `ADMIN_REQUIRE_MFA=false` unless
   you also expose an MFA claim/attribute as described above.

**Amazon Cognito (OIDC)**

1. Create a user pool app client with the callback URL
   `${ADMIN_BASE_URL}/api/auth/sso/callback/oidc` and OAuth scopes
   `openid profile email`.
2. Set `ADMIN_OIDC_ISSUER=https://cognito-idp.<region>.amazonaws.com/<pool-id>`,
   `ADMIN_OIDC_CLIENT_ID`, `ADMIN_OIDC_CLIENT_SECRET` and
   `ADMIN_OIDC_SCOPES=openid,profile,email`. Discovery defaults to
   `<issuer>/.well-known/openid-configuration`.
3. If you use Cognito groups, set `ADMIN_GROUP_CLAIM=cognito:groups` and ensure
   the group claim is present in the verified ID token or userinfo (for
   example with a pre-token-generation trigger); map the groups in
   `ADMIN_ALLOWED_GROUPS`.
4. Configure MFA in Cognito and confirm the resulting ID token/userinfo emits
   an accepted `amr`/`acr`/`mfa` claim before enabling `ADMIN_REQUIRE_MFA`.

Other OIDC providers (Okta, Entra ID, Google Workspace, Keycloak) follow the
same env pattern; for Keycloak with groups use `ADMIN_GROUP_CLAIM=groups` and a
group membership mapper. Generic SAML providers use the same metadata/ACS/SP
configuration.

## Security protections

- Better Auth cookies are `HttpOnly`, `SameSite=Lax`, `Path=/`, and `Secure`
  when `ADMIN_COOKIE_SECURE` is true (default in production and for HTTPS base
  URLs; Better Auth then uses the `__Secure-` cookie prefix). No cookie cache is
  used, so session revocation is checked against the database immediately.
- `next.config.ts` sends a restrictive CSP (`default-src 'self'`, no frames,
  `frame-ancestors 'none'`, `object-src 'none'`, `base-uri 'self'`,
  `form-action 'self'`), `X-Frame-Options: DENY`, `X-Content-Type-Options`,
  `Referrer-Policy`, `Permissions-Policy`, COOP and HSTS.
- Better Auth's built-in CSRF/origin checks stay enabled with
  `trustedOrigins` limited to the panel origin and configured IdP origins.
  Application mutations must also call `assertSameOrigin()` from
  `src/lib/server/origin.ts`.
- Sign-in is rate limited in the panel database (`/sign-in/sso`: 10 attempts
  per minute; callback/ACS paths 20 per minute; other auth paths use Better
  Auth defaults). Rate limiting uses the panel DB, so it works across replicas.
- `/sign-up/email`, password sign-in, password reset and dynamic SSO provider
  registration/update/deletion endpoints are disabled.

## Local development with the test IdP

The test IdP supports OIDC and SAML, has no committed key or certificate, and
generates ephemeral test credentials at startup with `openssl` (installed in
the container image). To pre-generate test-only files explicitly, run
`bun run --cwd apps/admin-test-idp generate:fixtures --out <dir>` and point
`IDP_KEY_FILE`/`IDP_CERT_FILE` at them; never commit them. The IdP provides
these personas:

| Persona | Subject | Groups | MFA |
|---|---|---|---|
| Owner Example | `owner-1` | `sap-admins` | no |
| Owner MFA Example | `owner-mfa-1` | `sap-admins` | yes |
| Viewer Example | `viewer-1` | `sap-viewers` | no |
| Billing Example | `billing-1` | `sap-billing` | no |
| Operator Example | `operator-1` | `sap-ops` | no |
| Outsider Example | `outsider-1` | `contractors` | no |

OIDC issuer is `http://localhost:8090`; SAML IdP entity ID is
`http://localhost:8090/saml`. For local Compose from the repository root:

```bash
docker compose -f docker/platform-compose.yml \
  --profile admin --profile admin-idp up -d --build admin-postgres admin-idp admin

# One-time owner for OIDC sign-in (subject owner-1):
docker compose -f docker/platform-compose.yml --profile admin \
  run --rm admin first-owner \
  --issuer http://localhost:8090 --subject owner-1 --email owner@example.test

# Or for SAML:
docker compose -f docker/platform-compose.yml --profile admin \
  run --rm admin first-owner \
  --issuer http://localhost:8090/saml --subject owner-1 --email owner@example.test

# Invite other identities:
docker compose -f docker/platform-compose.yml --profile admin \
  run --rm admin invite --role viewer --email viewer@example.test
```

Open <http://localhost:3001>. The Compose defaults set OIDC discovery to the
internal IdP URL and browser redirects to `http://localhost:8090`; set
`ADMIN_COOKIE_SECURE=true` and `ADMIN_BASE_URL=https://...` for HTTPS
deployments. `admin-idp` is strictly a local test provider and is off unless
the `admin-idp` profile is requested.

Without Compose, run an IdP (or the test IdP with `cd apps/admin-test-idp &&
bun run server.ts`), start Postgres on `localhost:55434`, then:

```bash
cp apps/admin/.env.example apps/admin/.env.local
# edit values; for local test IdP use the commented values in .env.example
bun run --cwd apps/admin db:migrate
bun run --cwd apps/admin dev
```

## Reporting pages (#120)

All reporting pages run on the Next server and call only the role-scoped admin
API client; the browser never calls SAP directly or receives a credential or
actor header. Pages redirect unauthenticated or denied people through the
existing sign-in/denial shell.

- `/` — **Overview**: tenant-price spend, raw/markup split, idle and overhead
  cost, active sessions/work leases, queue delay, errors, cost by tenant and
  performance summaries. Range filters are in the URL.
- `/usage` — **Usage and costs**: toggle between usage and cost reports; filter
  and group by tenant, app, internal user ID, recording, model, machine and
  resource type; hour/day/month steps; cursor pagination and CSV export.
- `/overhead` — **Overhead**: totals and rows by cause and tenant ID plus an
  idle/overhead trend by hour/day/month.
- `/performance` — **Performance**: throughput, latency percentiles, queue
  delay, current queue depth and errors over time.
- `/machines` — **Machines**: machine use, idle time/cost, utilization, missing
  prices, plus cluster hardware, loaded models and placement metrics.
- `/audit` — **Audit**: admin audit and model audit with filters and cursor
  pagination. Before/after audit values and model parameters are filtered again
  in the panel so names, free text, user references, transcripts and audio never
  render.

All filters are plain GET form fields kept in the URL so views can be shared.
Estimated, unpriced and incomplete (settling) indicators are shown from the API
indicators and row flags. Tables scroll horizontally, controls use native
labels and the responsive layout works on a phone and by keyboard. `loading.tsx`
and `error.tsx` provide route loading/error states, and each report has empty
and per-section error states.

CSV downloads use `/api/admin/export/{usage,costs,overhead,machines}`. The route
handler checks the panel session and role capability, rebuilds an allowlisted
query from the URL (never forwarding arbitrary query fields), adds
`format=csv`, and fetches from SAP through the same server-only role credential
and reported actor seam.

The browser suite starts a local fake SAP admin API
(`tests/browser/fake-sap.ts`) on `127.0.0.1:18080` so reporting views, role-
scoped credentials, URL filters, CSV export, loading/empty/error states and
privacy/no-PII guards are exercised without a full SAP server.

## Operations pages (#120)

The operations slice uses the same server-only, role-scoped admin client and
reported-actor seam. Mutations are Next server actions that re-check the panel
session, require recent sign-in (`requireSensitiveAction()`), verify the request
origin (`assertSameOrigin()`), check the role capability, call the typed admin
API, revalidate the panel, and redirect back with a notice while preserving URL
filters. The browser never calls SAP directly and never receives a credential
or actor header. Secrets returned once by the API (invite tokens, tenant/app
keys, OAuth client secrets, admin credential secrets) are rendered only in the
server action result alert with a one-time warning.

- `/tenants` — **Tenants**: state/limit/cursor filters in the URL; create a
  tenant; create a single-use invite with optional limits/spend/markup/
  compliance presets and show its token once; list invite metadata without
  addresses/tokens; revoke invites; approve/reject pending tenants; suspend,
  activate and delete with confirmation. Read-only roles see the lists only.
- `/tenants/[tenantId]` — **Tenant detail**: lifecycle, name, spend limit,
  reset period, budget alerts and history, per-tenant overrides (quota limits,
  retention, allowed models, markup, compliance, spend reset period, reason),
  tenant API keys, apps (ID/principal only; write-only names), app keys,
  storage destination and speaker source permissions, OAuth clients, quota
  policies, and OIDC identity mappings (subjects write-only). It uses IDs instead
  of app names/user references and links to filtered usage/cost and audit views.
- `/defaults` — **Defaults**: spend limit, reset period and alert defaults for
  new tenants; explicit `apply_to_existing` requires confirmation and shows its
  effect on existing tenants.
- `/email` — **Email**: configured/backend status, delivery counts, failures,
  blocked/bounce/complaint counts and admin-only cost by message type and
  tenant ID, plus suppression hashes with clear confirmation. Addresses and
  message content are never rendered.
- `/models` — **Models**: model list, active version/checksum, licence and
  compliance metadata; selected model versions; evaluation gate results with
  incomplete/failed markers and metric details; shadow outcomes/latency/IDs;
  inline manifest promotion (gated by the evaluation gate) and rollback with
  confirmation. Filters and cursors stay in the URL.
- `/settings` — **Settings**: current effective document and locked deployment
  paths (locked fields are disabled and marked read-only); editors for JSON
  pipeline slots including ROVER weights and scalar thresholds; compare/preview
  with before/after changes, warnings, errors and dangerous-change badges;
  apply with expected-version conflict handling and a required reason; node
  status/apply alerts; version history/detail and confirm-gated restore.
- `/admin-access` — **Admin access** (owner/full only; hidden in navigation and
  denied for other roles): panel people/invites and role-scope mapping
  (read-only; invite/remove remains the panel CLI/company-group workflow) and
  scoped SAP admin credential create/update/rotate/revoke through the admin API.
  Credential secrets are shown once.
- `/audit` and reporting pages remain as documented above.

All operations forms show their effect; dangerous actions (delete, suspend,
reject, revoke, rotate/update credentials, clear suppressions, model
promote/rollback, settings apply/restore, defaults apply-to-existing, compliance
override replacement) require an explicit inline confirmation with keyboard-
focusable confirm/cancel buttons. Pages have loading/empty/error states, keep
filters in URLs, use responsive scrollable tables and native labelled controls.
The admin API remains the authority: panel role guards hide or disable forbidden
controls, server actions re-check capabilities, and the SAP API enforces scopes
(including full-only credentials/dangerous settings).

The fake SAP admin API also holds stateful fixtures for tenant operations,
defaults, email suppressions, models and gated lifecycle, versioned settings
(preview/apply/conflict/restore) and sandbox admin credentials, and enforces
the same scope matrix so browser tests cover creating a tenant, changing and
restoring a ROVER weight, conflict handling, model promote/rollback, defaults,
email suppression clearing, admin credential rotation, role guards and privacy.

## Container image

Build from the repository root:

```bash
docker build -f apps/admin/Dockerfile -t sap/admin-panel .
```

The runtime image runs as UID/GID `10001`, exposes port `3000`, serves
`/api/health`, applies the panel database migrations on start (disable with
`ADMIN_SKIP_MIGRATE=true`), and runs Next's standalone server. Passing a
subcommand such as `first-owner`, `invite`, `remove` or `list` runs the panel
CLI instead of the server. The image is also included in the CPU images
workflow as `admin-panel` (amd64 + arm64).

## Helm

Enable the panel with an existing Secret containing `database-url`,
`better-auth-secret` and optional role credential keys (key names are
configurable under `adminPanel.secrets.keys`):

```bash
kubectl -n sap create secret generic sap-admin-panel \
  --from-literal=database-url='postgres://admin:...@postgres:5432/admin' \
  --from-literal=better-auth-secret="$(openssl rand -hex 32)" \
  --from-literal=admin-credential-viewer='...' \
  --from-literal=admin-credential-billing='...' \
  --from-literal=admin-credential-operator='...' \
  --from-literal=admin-credential-owner='...'

helm upgrade --install sap charts/sap --namespace sap --create-namespace \
  --set adminPanel.enabled=true \
  --set adminPanel.existingSecret=sap-admin-panel \
  --set adminPanel.baseUrl=https://admin.example.com \
  --set adminPanel.env.ADMIN_OIDC_ISSUER=https://idp.example.com \
  --set adminPanel.env.ADMIN_OIDC_CLIENT_ID=sap-admin \
  --set adminPanel.env.ADMIN_SAML_METADATA_URL=https://idp.example.com/saml/metadata \
  --set adminPanel.env.ADMIN_SAML_SP_ENTITY_ID=https://admin.example.com/saml/metadata \
  --set adminPanel.env.ADMIN_ALLOWED_GROUPS='sap-admins:owner,sap-viewers:viewer' \
  --set adminPanel.env.SAP_BASE_URL=http://sap-api
```

Put provider client secrets in the Secret and reference them with
`adminPanel.extraEnv`/`adminPanel.envFrom` rather than plain values. Defaults:
`ClusterIP` service, no ingress (`adminPanel.ingress.enabled=false`), no service
account token mounted, non-root security contexts and `/api/health` probes.
Run `scripts/check-admin-chart.sh` to lint/render the opt-in resources and
assert they are absent by default.

## Test credentials and fixtures

Following `AGENTS.md`, no provider-shaped credential or private-key literal is
committed in the admin app, test IdP, tests, docs or examples. Test credentials
use obvious non-format placeholders; the local test IdP generates its RSA key
and self-signed certificate in a temporary directory at startup (or through
`generate:fixtures`) so secret scanning never sees a committed key.

## Tests

```bash
bun run --cwd apps/admin test          # unit tests (includes secret boundary)
bun run --cwd apps/admin typecheck
bun run --cwd apps/admin lint
bun run --cwd apps/admin build
# database tests (requires a Postgres database; migrations run automatically):
ADMIN_TEST_DATABASE_URL=postgres://admin:admin@localhost:55434/admin \
  bun run --cwd apps/admin test:integration
# browser tests (starts the test IdP, fake SAP admin API and Next dev server):
ADMIN_TEST_DATABASE_URL=postgres://admin:admin@localhost:55434/admin \
  bun run --cwd apps/admin test:browser
docker compose -f docker/platform-compose.yml --profile admin --profile admin-idp config
HELM=helm scripts/check-admin-chart.sh
```
