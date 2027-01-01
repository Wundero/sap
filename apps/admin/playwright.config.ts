import { defineConfig, devices } from "@playwright/test";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { browserTestCredentials, fakeSapUrl } from "./tests/browser/credentials";

export { browserTestCredentials };

const adminPort = 3001;
const adminUrl = `http://127.0.0.1:${adminPort}`;
const idpPort = 8091;
const idpUrl = `http://127.0.0.1:${idpPort}`;
const databaseUrl =
  process.env.ADMIN_TEST_DATABASE_URL ??
  process.env.TEST_DATABASE_URL ??
  "postgres://admin:admin@localhost:55434/admin";
const adminDir = dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  testDir: "./tests/browser",
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: [["list"]],
  timeout: 45_000,
  expect: { timeout: 15_000 },
  use: {
    baseURL: adminUrl,
    trace: "retain-on-failure",
  },
  projects: [
    {
      name: "chromium",
      use: {
        ...devices["Desktop Chrome"],
        launchOptions: {
          args: ["--no-sandbox"],
        },
      },
    },
  ],
  webServer: [
    {
      command: "bun run tests/browser/fake-sap.ts",
      cwd: adminDir,
      url: `${fakeSapUrl}/__health`,
      reuseExistingServer: !process.env.CI,
      timeout: 30_000,
    },
    {
      command: "bun run server.ts",
      cwd: join(adminDir, "..", "admin-test-idp"),
      url: `${idpUrl}/health`,
      reuseExistingServer: !process.env.CI,
      timeout: 30_000,
      env: {
        IDP_PORT: String(idpPort),
        IDP_PUBLIC_URL: idpUrl,
        IDP_INTERNAL_URL: idpUrl,
        ADMIN_BASE_URL: adminUrl,
      },
    },
    {
      command: "bun run tests/browser/seed.ts && bun run dev",
      cwd: adminDir,
      url: `${adminUrl}/api/health`,
      reuseExistingServer: !process.env.CI,
      timeout: 120_000,
      env: {
        ADMIN_DATABASE_URL: databaseUrl,
        ADMIN_BETTER_AUTH_SECRET: "0123456789abcdef0123456789abcdef",
        ADMIN_BASE_URL: adminUrl,
        ADMIN_COOKIE_SECURE: "false",
        ADMIN_OIDC_ISSUER: idpUrl,
        ADMIN_OIDC_CLIENT_ID: "sap-admin",
        ADMIN_OIDC_CLIENT_SECRET: "test-secret",
        ADMIN_OIDC_DISCOVERY_URL: `${idpUrl}/.well-known/openid-configuration`,
        ADMIN_SAML_METADATA_URL: `${idpUrl}/metadata`,
        ADMIN_SAML_SP_ENTITY_ID: `${adminUrl}/saml/metadata`,
        ADMIN_SAML_ENTRY_POINT: `${idpUrl}/saml/sso`,
        ADMIN_ALLOWED_GROUPS: "",
        SAP_BASE_URL: fakeSapUrl,
        SAP_ADMIN_CREDENTIAL_VIEWER: browserTestCredentials.viewer,
        SAP_ADMIN_CREDENTIAL_BILLING: browserTestCredentials.billing,
        SAP_ADMIN_CREDENTIAL_OPERATOR: browserTestCredentials.operator,
        SAP_ADMIN_CREDENTIAL_OWNER: browserTestCredentials.owner,
      },
    },
  ],
});
