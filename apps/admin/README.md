# SAP Admin panel

Next.js admin control panel foundation and sign-in slice (#119). See
[`docs/admin-panel.md`](../../docs/admin-panel.md) for identity provider setup
(OIDC/SAML, AWS IAM Identity Center and Cognito), roles and credentials, the
local test IdP, security protections, Compose/Helm deployment and tests.

```bash
bun run --cwd apps/admin db:migrate
bun run --cwd apps/admin admin first-owner \
  --issuer http://localhost:8090 --subject owner-1 --email owner@example.test
bun run --cwd apps/admin dev
```

The panel database is separate from sap's; `ADMIN_DATABASE_URL` is required.
This slice includes the read-only reporting pages (overview, usage and costs,
overhead, performance, machines and audit); tenant management, settings, models,
email, access and spend-default pages are in the next slice.
