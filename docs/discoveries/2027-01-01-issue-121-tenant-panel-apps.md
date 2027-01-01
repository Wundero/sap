# Tenant panel API demo pages (#121)

- **Sign-up credentials needed all scopes for quick start.** Public tenant app
  key/OAuth creation requires requested app scopes to be present on the calling
  `tenant_admin` credential. Sign-up credentials previously carried only
  tenant-level scopes, so a panel-created app could not mint a usable
  `audio:write`/`jobs:read` key or scoped OAuth client. `complete_signup_verification`
  now issues the same all-scope set used by admin-created tenant credentials;
  `tenant_admin` still cannot call app routes (role checks are separate).
- **Action results are the show-once delivery seam.** Secret-bearing mutations
  use client `useActionState` forms whose server actions return the secret once
  without persisting it or putting it in a redirect URL. Reloading clears the
  result; revocation forms disappear after `router.refresh`, so tests assert the
  new metadata state instead of the transient success alert.
- **Contact verification links share `/verify-email`.** `#126` sends contact
  verification links to `/verify-email?token=...`; the panel now recognizes
  `purpose: "contact"` before treating other purposes as signup/unavailable and
  shows a contact-verified state. Optional-message unsubscribe links target
  `/unsubscribe?token=...` and call the public `POST /v1/email/unsubscribe`.
- **Quick-start upload uses `POST /v1/audio` + `POST /v1/jobs`.** The panel
  creates a new app and member key server-side with `audio:write`, `jobs:read`
  and `metrics:read`, uploads the selected sample as the app, polls
  `GET /v1/jobs/{id}` (falling back to recording transcript), and returns the
  transcript plus the one-time key and an executable SDK snippet. Next server
  action body limit is raised to 25 MB for audio samples.
- **Browser tests use a local mock SAP and clear panel rate limits between
  tests.** `tests/browser/sap-mock.ts` implements the public endpoints used by
  the panel (sign-up/verification, magic-link email messages, apps/keys/OAuth/
  DCR, spend/alerts, contacts, reporting CSV, audio/jobs) with control endpoints
  for test tokens and dollars-off mode. The panel's durable Better Auth rate
  limit is cleared between browser tests because each new context signs in
  again; no provider-shaped credential literals are committed.
- **Known gaps.** Quick start waits up to roughly 30 seconds for a transcript
  and otherwise returns the key and job/recording ids for the shown code steps;
  long audio needs the executable snippet or a rerun with a longer poll. Live
  OIDC, real email/SMS delivery, real SAP workers, and container/Helm deployment
  were not exercised in this slice; browser tests use the mock SAP.
