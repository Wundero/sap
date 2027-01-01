# Tenant sign-up

Tenant sign-up is deployment-configured and off to outside callers by default
(`invite`). It never creates a SAP user account. Every mode verifies the email
address through the fixed message and hashed single-use verification tokens from
`docs/email.md` before activating a tenant or releasing a tenant credential.

## Modes

```toml
[signup]
mode = "invite"                  # invite (default), approval, open, or closed
open_cap = 100                   # maximum open-mode tenants ever created
open_spend_limit_usd = "10"      # optional admin spend limit for open tenants
rate_limit_per_hour = 20         # requests per source address per hour
address_rate_limit_per_hour = 5  # requests per email address per hour
deployment_rate_limit_per_hour = 200
invite_ttl_seconds = 604800      # default invite lifetime (60..=7776000 seconds)
# admin_webhook_url = "https://hooks.example.com/sap-signup"

[signup.open_limits]
concurrent_jobs = 2
concurrent_live_sessions = 2
uploaded_bytes_month = 104857600
processed_audio_seconds_month = 3600
llm_tokens_month = 100000
tts_characters_month = 10000
stored_bytes = 536870912
ws_connections = 4
requests_per_minute = 120
```

Environment variables are `SAP_SIGNUP_MODE`, `SAP_SIGNUP_OPEN_LIMITS`
(comma-separated `dimension=value` entries), `SAP_SIGNUP_OPEN_SPEND_LIMIT_USD`,
`SAP_SIGNUP_OPEN_CAP`, `SAP_SIGNUP_RATE_LIMIT_PER_HOUR`,
`SAP_SIGNUP_ADDRESS_RATE_LIMIT_PER_HOUR`,
`SAP_SIGNUP_DEPLOYMENT_RATE_LIMIT_PER_HOUR`, `SAP_SIGNUP_INVITE_TTL_SECONDS`, and
`SAP_SIGNUP_ADMIN_WEBHOOK_URL`. The same keys are runtime settings
(`signup.mode`, `signup.open_limits`, `signup.open_spend_limit_usd`,
`signup.open_cap`, `signup.rate_limit_per_hour`,
`signup.address_rate_limit_per_hour`, `signup.deployment_rate_limit_per_hour`,
`signup.invite_ttl_seconds`, `signup.admin_webhook_url`). Changing the mode only
affects later sign-ups; existing tenants keep their state and settings.

| Mode | Behaviour |
|---|---|
| `invite` | Requires a valid single-use admin invite matching the verified address. |
| `approval` | Creates a pending tenant after verification; an admin approves or rejects it. |
| `open` | Active after verification with low starting limits, subject to rate limits and the deployment-wide cap. |
| `closed` | Public `POST /v1/signup` returns `403 signup_closed`. Existing tenants can still recover credentials. |

Open mode is callable without a trusted panel. It relies on verified email,
per-source/per-address/deployment rate limits, low starting limits, and the
deployment-wide tenant cap. Forks that need CAPTCHA or another attestation can
add it before calling the same sign-up flow.

## Public flow

- `POST /v1/signup` accepts `{tenant_name, email, invite_token?}` and always
  returns `202 {"accepted": true}` for a well-formed request when sign-up is not
  closed. Unknown addresses, existing sign-ups, invalid/expired/revoked invites,
  and valid invites get the same response; only a valid new request (or recovery
  of an existing sign-up) queues an email.
- `POST /v1/signup/recover` accepts `{email}` and always returns
  `202 {"accepted": true}` subject to rate limits. It queues a fresh verification
  link for an existing sign-up, including an already-active tenant, so a lost
  credential response can be recovered.
- `POST /v1/email/verifications/confirm` consumes the single-use verification
  token. For an active invite/open sign-up (or re-verification of an active
  sign-up) it returns `credential` once: `{tenant_id, id, principal_id, key,
  scopes}`. The plaintext key is never stored; only its hash is persisted.
  Approval mode returns `signup_status: "pending"` without a credential until an
  admin approves and the user re-verifies.
- `GET /v1/signup` returns `{mode, invite_required}` for panel rendering.

Pending tenants cannot authenticate any app or tenant API, including audio
uploads. A pending tenant's first credential is only released after approval and
re-verification.

## Admin APIs

- `POST /v1/admin/tenant-invites` creates an invite for an email address with
  optional `expires_in_seconds` (60 seconds to 90 days), preset `limits`,
  `spend_limit_usd`, `markup_bps`, and `compliance_level`. The response returns
  the invite token once and queues the fixed `tenant_invite` email when email is
  configured.
- `GET /v1/admin/tenant-invites` lists invite metadata and status without the
  address or token.
- `DELETE /v1/admin/tenant-invites/{invite_id}` revokes an unconsumed invite.
- `GET /v1/admin/tenants?state=pending` lists pending tenants by name, ID, state,
  and timestamps without any email address.
- `POST /v1/admin/tenants/{tenant_id}/approve` activates a pending tenant and
  sends the fixed `signup_approved` email.
- `POST /v1/admin/tenants/{tenant_id}/reject` moves a pending tenant to
  `rejected` and sends the fixed `signup_rejected` email.

Invites preset tenant-scope quota limits, admin spend limit, tenant markup
(stored in `tenant_setting_overrides` and the cost markup history), and tenant
compliance level. Open-mode tenants receive the configured low limits and
optional spend limit.

## Notifications and audit

New verified sign-ups queue the optional `admin_signup_waiting` email to
configured admin addresses and POST `{event, signup_id, tenant_id, tenant_name,
mode, state}` to `signup.admin_webhook_url` when configured. Notifications never
include the email address, verification token, or credential. Admin audit rows
record invite creation/revocation, sign-up requests/completions, credential
issuance, approval, and rejection with IDs, states, and presets only. Invite
addresses are stored as keyed hashes; sign-up addresses are encrypted at rest
for approval/rejection notices. Rate-limit counters are durable in Postgres.

## Limits and privacy

Rate limits are consumed before checking whether an address, invite, or tenant
exists, so callers cannot probe existence through response shapes. The open-mode
cap is checked under a transaction lock when a verified sign-up activates.
Invite and verification tokens are stored only as SHA-256 hashes and are
single-use; credential secrets are returned once and never stored or logged.
