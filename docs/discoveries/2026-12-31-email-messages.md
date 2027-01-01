# Email messages, contacts and verification (#126)

- **Migration 0053 adds contacts, hashed tokens, preferences, unsubscribe tokens, and
  address rate limits.** `email_contacts` stores encrypted addresses plus keyed hashes;
  only verified contacts receive non-verification messages. `email_verification_tokens`
  stores SHA-256 hashes of random 256-bit tokens with expiry/consumption, and enables
  single-use confirmation plus per-contact resend bounds. `email_message_preferences`
  stores optional opt-outs by tenant/deployment scope and address hash.
- **Only `en` is a complete catalogue now.** `services/sap/src/email/catalog.rs` keeps
  templates keyed by message type with a locale lookup so translations can be added
  without changing enqueue callers. Template placeholders are restricted to brand name,
  configured links, expiry text, and the numeric budget threshold; HTML escapes all
  substituted values and deployment URLs are validated. Links are built exclusively from
  `email.panel_url`/`admin_url`, never `Host`.
- **Panel endpoint is tenant-admin-only and fixed-body.** `POST /v1/email/messages`
  requires `tenant_admin` without an app binding and the `messages:send` scope; app keys,
  grants, and OAuth tokens are rejected. `deny_unknown_fields` blocks free text. Unknown,
  unverified, verified, and suppressed recipients all return the same accepted response;
  unverified contacts are skipped for non-verification types. Per-tenant counters use the
  existing `rate_limit_counters`; per-address hourly counters use
  `email_address_rate_limits`.
- **Unsubscribe and preferences share one store.** Optional messages create an opaque
  unsubscribe token in the same transaction as the outbox row; applying it disables that
  message type for the address. The contact preference API reads/updates the same rows.
  Admin alert seams use the same preference store with deployment scope.
- **Hooks and seams.** Tenant suspension/deletion and admin-created credentials hook the
  new seams best-effort after their existing operations. Sign-up, budget/spend,
  credential-expiry, and admin alert seams are public functions for later slices; no
  spend rules, sign-up flow, panel UI, admin email pages, or transport changes were added.
- **Limits.** Verification token plaintext exists only in the delivered outbox body until
  the parent retention window prunes it; token tables store hashes only. Emails in tests
  use synthetic `example.test` addresses and no real credentials or user/patient data.
