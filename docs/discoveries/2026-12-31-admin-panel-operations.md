# Admin panel operations pages (#120 second slice)

- **All operations widgets are server actions through the role-scoped admin
  client.** Pages resolve the existing panel session, while mutations use
  `requireSensitiveAction()` + `assertSameOrigin()` + a role capability check
  and then call the typed admin client. Secrets (invite tokens, tenant/app keys,
  OAuth client secrets, admin credential secrets) are returned only as an
  ephemeral action result and never stored or displayed in credentials lists.
- **Admin SDK request-body typing was repaired.** Admin `api-types` emits
  `requestBody?:` while the generated client's `RequestBodyFor` required a
  present `requestBody`, which narrowed every body-taking operation to
  `body?: never`. The tiny type fix in `src/generated.ts` and its generator uses
  `Exclude<Body, undefined>`; no backend API changed. A contract test now
  verifies a JSON mutation body is serialized.
- **Server action redirects and preview resets needed care.** `redirect()` must
  run outside the API `try/catch` or its control-flow throw is treated as an
  action error. Settings preview returns a validation result without resetting
  the edited document: `SettingsForm` restores captured field values after a
  preview and the settings editor is keyed by the current server version so a
  save/restore remounts fields from fresh server values instead of keeping stale
  uncontrolled DOM values.
- **No admin privacy leakage through rendering.** Operations pages render only
  explicit allowlisted fields (IDs, counts, status, public model metadata,
  destination/speaker names, presets, limits, retention). App names, OAuth
  client names, OIDC subjects, invite/recipient addresses, user references,
  transcripts, audio, free-text reasons and raw sentinel fields are never
  rendered, including in prefilled inputs. The fake API injects sentinel extras
  on operation responses and the browser suite asserts their absence from HTML.
- **Role visibility matches the API scope matrix.** All four roles can read the
  operations pages because each role has `read_only`; operator/owner get write
  controls (tenants/settings), while only owner gets `/admin-access` and
  credential management. Dangerous settings and credential routes remain
  full-only at the API and are additionally guarded in server actions/UI.
  Admin access shows panel people/invites read-only because there is no SAP
  admin API for panel membership; changes remain CLI/group-driven.
- **Storage/speaker/OIDC permissions use the settings scope, not tenants.**
  Their API handlers check `SettingsWrite` even though they are surfaced inside
  tenant detail, so their controls are gated on settings write (operator/owner)
  and confirmed before removal. Tenant settings overrides likewise check
  settings write, while lifecycle/spend/quota/app/key actions check tenants write.
- **Browser fixtures reset between operation test files.** The fake SAP state
  for settings versions, tenants, suppressions, models and credentials is
  reset via `/__reset` in the operations browser setup so reruns with
  `reuseExistingServer` start from version 2 and deterministic fixtures.
