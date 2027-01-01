# SAP Admin test identity provider

Local simulated OIDC + SAML identity provider for the admin panel Compose
profile and browser/integration tests. It is not for production.

- OIDC issuer: `IDP_PUBLIC_URL` (default `http://localhost:8090`), discovery at
  `/.well-known/openid-configuration`, client `sap-admin` / `test-secret`.
- SAML entity ID: `${IDP_PUBLIC_URL}/saml`, metadata at `/metadata`, SSO at
  `/saml/sso`.
- **No key or certificate is committed.** The server generates an ephemeral
  RSA key and self-signed certificate at startup using `openssl` (the
  container image installs `openssl`). Startup fails with a clear message if
  `openssl` is unavailable.
- To pre-generate test-only files in an ignored directory:

  ```bash
  bun run --cwd apps/admin-test-idp generate:fixtures --out /tmp/sap-admin-idp
  IDP_KEY_FILE=/tmp/sap-admin-idp/dev-test-idp.key \
  IDP_CERT_FILE=/tmp/sap-admin-idp/dev-test-idp.crt \
  bun run --cwd apps/admin-test-idp start
  ```

  Never commit generated keys or certificates; `.gitignore` excludes
  `.generated/`, `generated/`, `fixtures/`, `*.key`, `*.crt` and `*.pem`.

The server exposes a simple persona picker: Owner (`owner-1`), Owner with MFA
(`owner-mfa-1`), Viewer, Billing, Operator and an unauthorized Outsider. See
[`docs/admin-panel.md`](../../docs/admin-panel.md) for first-owner commands and
Compose usage.
