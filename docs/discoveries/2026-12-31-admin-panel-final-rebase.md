# Admin panel rebase onto mt/22-recording-credentials

- **Clean `--onto` rebase**: `mt/23-admin-panel-auth` was rebased from the
  `mt/15-tenant-reporting` base (`80ebf5e6`) onto the final backend stack tip
  `mt/22-recording-credentials` (`c4456f09`). No conflicts occurred; all admin
  Compose/Helm/package additions remained additive and backend/API/SDK/Compose/
  Helm features from #125–#122 were preserved.
- **Expanded generated admin SDK**: `@sam-audio/admin-sdk` now covers the
  email, spend, signup, privacy, reporting and admin operations endpoints. The
  panel still consumes the typed `GeneratedClient` through
  `createAdminClientForRole` / `createPanelAdminClient`, so the credential and
  `x-sap-actor` reported actor are attached server-side for every generated
  operation without changing admin app types.
- **Credential fixture rule**: admin-test-idp continues to generate its RSA key
  and self-signed certificate at runtime with `openssl` (or via the documented
  `generate:fixtures` script); no private-key or certificate fixture is tracked
  in the admin slice. Parent email/backend PEM fixtures were left untouched to
  preserve the parent stack; they are not part of the admin panel diff.
