# Tenant panel shell and access (#121)

- **Separate app and database.** `apps/tenant-panel` is a Next.js app with its
  own Better Auth schema, Drizzle migration and Postgres database. It shares
  `@sam-audio/ui` and root catalog versions, uses `@sam-audio/server-sdk`, and
  never imports admin clients, sap store crates or sap tables. A unit guard
  scans source imports/dependencies (including `package.json` and direct
  `postgres`/`drizzle-orm` usage); client components and built `.next/static`
  chunks are scanned for credential markers.
- **Email sign-in uses Better Auth magic links sent through #126.** The magic
  link plugin generates `ml_`-prefixed tokens stored hashed in the panel DB.
  `sendMagicLink` resolves the recipient to an existing team membership, a
  staged signup or a pending team invite, decrypts that team's tenant
  credential server-side, calls `POST /v1/email/messages`
  (`verify_email` + token), and does nothing for unknown addresses so the
  endpoint stays uniform. The fixed #126 link `/verify-email?token=...` is
  routed by token prefix: `ml_` verifies the Better Auth magic link and sets
  the session cookie; other tokens are exchanged with
  `POST /v1/email/verifications/confirm`.
- **Sign-up credential staging.** Public sign-up verification returns the
  show-once tenant credential. The panel encrypts it with AES-256-GCM
  (`TENANT_ENCRYPTION_KEY`, random 12-byte IV, `v1.` envelope) into a
  `pending_team` row, never renders or returns it, and claims the team as owner
  on the first magic-link session for the matching email. Approval mode shows a
  waiting state with no credential stored; recovery re-verifies after approval.
  A sign-up intent cookie supplies the tenant name/email when the link opens in
  the same browser; otherwise the verification page asks for the email and
  stages an unclaimed row.
- **Team isolation and roles.** `team`, `team_member`, `team_invite` and
  `pending_team` live in the panel schema. `team.credential_encrypted` is only
  decrypted by server-only helpers. Every team page joins membership to the
  signed-in user id and returns 404 otherwise. Owner can invite/change
  role/remove; developer and billing are read-only for team management; the
  last owner cannot be removed or demoted. Invitation tokens are `ti_`-prefixed,
  hashed in the database, emailed through #126 `team_invite`, single-use and
  bound to the invited email.
- **Branding and replaceability.** All name, short name, logo, colours, links
  and nav live in `src/config/panel.ts` and flow into layout/theme. Pages are
  independent route folders and shared helpers do not import pages, so removing
  a page only requires deleting its folder and nav entry. Docs describe
  customising or replacing the app.
- **Deployment.** The Docker image bundles the panel migration and runs as
  non-root UID/GID 10001 with `/api/health`. Compose adds opt-in `tenant` profile
  services (`tenant-postgres`, `tenant-panel`) loopback-only; Helm adds
  off-by-default `tenantPanel.*` values and three templates with ClusterIP
  default, optional ingress, non-root security contexts and secret refs for the
  database, auth secret and encryption key. The image workflow includes
  `tenant-panel` amd64/arm64.
- **Verification and gaps.** Unit tests cover config branding, encryption,
  sign-up modes, role policy, public-API guard and secret boundary; integration
  tests cover magic-link sign-in through #126, sign-up verify/staging/claim,
  approval waiting, team isolation/roles and hashed invite tokens. No OIDC
  end-to-end IdP flow or live email delivery was exercised in this slice, and
  Playwright browser tests plus the apps/clients/budget/contacts/usage/quick
  start pages belong to the next slice.
