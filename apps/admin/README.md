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
The panel includes reporting pages (overview, usage and costs, overhead,
performance, machines and audit) and operations pages for tenants and tenant
detail, spend/alerts defaults, email delivery statistics/suppressions, models
and versions with evaluation/shadow results and gated lifecycle controls,
runtime settings with preview/conflicts/history/restore, and owner-only admin
access (panel people/roles plus scoped SAP admin credentials). All SAP reads and
mutations use the server-only role-scoped admin API client with reported actor;
browser code receives no admin credential.
