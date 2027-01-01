# Admin panel rebase onto #111/#15 and test fixture cleanup

- **Admin scopes from #117 are unscoped names**: `read_only`, `billing`,
  `tenants`, `settings`, `full` (not `admin:*`). Panel roles now map directly:
  viewer `read_only`; billing `read_only`+`billing`; operator
  `read_only`+`tenants`+`settings`; owner `full`. `full` cannot be combined with
  narrower scopes by the server validator.
- **Generated admin SDK is now the server seam**: `@sam-audio/admin-sdk` was
  added by the stack and hardcodes the `x-sap-actor` header plus bearer
  credential. The panel wrapper `createAdminClientForRole` selects the
  role-scoped credential and returns the typed `GeneratedClient`; the old
  custom actor-header config and raw fetch seam were removed so actor reporting
  matches the server (`apply_reported_actor` reads `x-sap-actor`).
- **Compose conflict** with the telemetry services from #105 was resolved by
  keeping `otel-collector`/`prometheus` and appending the opt-in admin services
  under the `admin`/`admin-idp` profiles. Helm changes remained additive at the
  end of `values.yaml` with new templates.
- **No committed test IdP key/cert**: per the new `AGENTS.md`
  "Test credentials and fixtures" rule, the `fixtures/` PEM files were removed.
  The test IdP now generates an ephemeral RSA key + self-signed cert with
  `openssl` at startup in a temp directory, with an optional documented
  `generate:fixtures` script and `IDP_KEY_FILE`/`IDP_CERT_FILE` for pre-generated
  test files. The container image installs `openssl`.
- **Test database/browser suites** run migrations automatically and spawn the
  test IdP; no fixture key path is needed. Secret-boundary tests were updated to
  avoid embedding provider-shaped markers directly and still scan client
  components/bundles for credential markers.
