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

The panel covers sign-in/sign-up, team roles, apps and app credentials (API
keys, OAuth clients, registration tokens and metadata approvals), budget and
alerts, contacts and unsubscribe, usage/cost reports with CSV and limits, and a
runnable quick start that creates an app key and transcribes a sample upload.
