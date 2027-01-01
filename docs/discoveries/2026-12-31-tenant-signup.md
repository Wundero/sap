# Tenant sign-up (#116)

- **Migration 0057 adds invites, sign-up requests, sign-up rate limits, a
  `signup_id` link on #126 verification tokens, and a `rejected` tenant state.**
  Rejection is a terminal pending outcome (only deletion follows), so rejected
  tenants never authenticate or appear in pending lists. Invite addresses are
  stored only as keyed hashes; sign-up addresses are encrypted for fixed
  approval/rejection notifications. Credential secrets exist only in the
  show-once verification response; `api_keys` keeps the hash. A lost response is
  recovered through `POST /v1/signup/recover`, which queues a fresh #126
  verification link and issues a new key without storing the old secret.
- **Sign-up intents snapshot the mode at request time.** Changing `signup.mode`
  or open limits only affects later sign-ups; existing tenants keep working,
  and recovery of an existing sign-up still works while new sign-up is closed.
  The public `POST /v1/signup` and `/recover` responses are uniform `202
  {"accepted": true}` across new, duplicate, invalid-invite, and existing
  addresses; rate-limit counters are consumed before existence checks. The
  open-mode cap is enforced under an advisory transaction lock when a verified
  sign-up activates.
- **Admin notifications and audit stay address-free.** New verified sign-ups
  queue the fixed `admin_signup_waiting` email and optionally POST a payload of
  IDs, tenant name, mode, and state to `signup.admin_webhook_url`. Admin invite
  list/responses omit the address and token (token is returned once on create);
  pending tenant listings remain the existing tenant list filtered by state.
  Audit rows include IDs, presets, modes, and states only.
- **Validation:** signup integration tests cover all four modes, invite
  presets/bounds/revocation/expiry, pending audio blocking, show-once/recovery,
  indistinguishability, rate limits, open cap, mode changes, email/webhook
  notifications, privacy, and audit. Existing email, settings, tenant, OpenAPI,
  privacy allowlist, SDK, clippy, and type/lint checks pass. No live SES/SMTP
  delivery or real admin panel was exercised (same gap as #125/#126); push-style
  admin webhooks are best-effort with a 5-second timeout and are not retried.
