# Admin panel foundation and sign-in (#119)

- **Better Auth 1.7.32 SSO plugin (`@better-auth/sso`)** handles OIDC and SAML
  with `defaultSSO` configs, so both providers run simultaneously without a
  provider table. `resolveUser` runs inside the Better Auth transaction and is
  the authorization gate: first-owner identity, pending invite or allowed group
  must match or sign-in is rejected. Automatic account linking is disabled for
  `resolveUser` flows, so when the same email signs in through both OIDC and
  SAML the resolver returns `{ action: "link", userId }` only after confirming an
  active panel member exists for that email; otherwise Better Auth returns
  `account_not_linked`.
- **Better Auth identity provider endpoint validation** requires OIDC discovery
  and token/JWKS origins to be in `trustedOrigins`; the panel adds configured
  provider origins automatically plus `ADMIN_TRUSTED_IDP_ORIGINS`. For the
  local Compose test IdP the discovery document advertises the public issuer and
  authorization URL (`http://localhost:8090`) but internal token/userinfo/JWKS
  URLs (`http://admin-idp:8090`), because browsers and the admin container
  resolve different hostnames.
- **SAML MFA visibility is attribute-based.** Better Auth's SAML resolver
  exposes mapped extra attributes rather than raw `AuthnContextClassRef`, so
  `ADMIN_REQUIRE_MFA` checks `amr`, `acr`, `mfa` claims/attributes. The test
  IdP emits them; IAM Identity Center standard mappings do not, so docs state
  to enforce MFA at Identity Center or use an IdP/claim that carries it.
- **Removal needs an email blocklist.** Deleting sessions alone would let a
  removed group member sign in again; revoked member rows block both the exact
  identity and the same email through another provider, and removal deletes all
  Better Auth sessions for linked user ids in one transaction.
- **Rate limiting uses the panel database** (`rateLimit.storage = "database"`)
  so it works across replicas; the `/sign-in/sso` custom rule is 10 attempts per
  minute (Better Auth's default sign-in rule is 3 per 10 seconds).
- **Drizzle adapter transactions** are required for `resolveUser`; enabled with
  `transaction: true`. The panel schema uses Better Auth's snake_case columns
  and separate `panel_member`/`panel_invite` tables in its own database.
- **Secret boundary check** lives in `apps/admin/tests/unit/secret-boundary.test.ts`
  and scans client components plus `.next/static` chunks for credential env
  names, `SAP_ADMIN_CREDENTIAL_`, `Bearer` and credential values. Browser tests
  additionally observe network responses and request headers during sign-in.
- **Compose/Helm are additive.** `admin`/`admin-postgres` use the `admin`
  profile and `admin-idp` uses `admin-idp`; Helm adds only `adminPanel.*`
  values and three new templates. `scripts/check-admin-chart.sh` verifies the
  panel is absent by default, ClusterIP-only and ingress opt-in.
- **Docker runtime** runs Next standalone with Bun, bundles the migration and
  panel CLI scripts with `bun build --target bun`, and applies migrations in
  the entrypoint. Passing `first-owner`/`invite`/`remove`/`list` runs the CLI.
