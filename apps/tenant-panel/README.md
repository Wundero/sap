# SAP Tenant panel

Reference tenant control panel for issue #121. It is a separate Next.js app
with its own Better Auth database and schema. It uses only the public SAP API
and the published `@sam-audio/server-sdk`. See
[`docs/tenant-panel.md`](../../docs/tenant-panel.md) for setup, branding,
customisation and deployment.

```bash
bun run --cwd apps/tenant-panel db:migrate
bun run --cwd apps/tenant-panel dev
```

This slice provides the shell, sign-in, sign-up, team access and encrypted
tenant credential storage. Apps, clients, budget, contacts and usage pages are
added in the next slice; `/quick-start` is a placeholder for now.
