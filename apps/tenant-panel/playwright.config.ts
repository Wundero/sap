import { defineConfig, devices } from "@playwright/test";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const tenantPort = 3002;
const tenantUrl = `http://127.0.0.1:${tenantPort}`;
const sapMockPort = 3099;
const sapMockUrl = `http://127.0.0.1:${sapMockPort}`;
const databaseUrl =
  process.env.TENANT_TEST_DATABASE_URL ??
  process.env.TEST_DATABASE_URL ??
  "postgres://tenant:tenant@localhost:55435/tenant";
const tenantDir = dirname(fileURLToPath(import.meta.url));

export const browserTestConfig = {
  tenantUrl,
  sapMockUrl,
  databaseUrl,
  encryptionKey: "test-encryption-key-placeholder-at-least-32-chars",
  betterAuthSecret: "0123456789abcdef0123456789abcdef",
  tenantCredentialA: "tenant-credential-a-placeholder",
  tenantCredentialB: "tenant-credential-b-placeholder",
};

export default defineConfig({
  testDir: "./tests/browser",
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: [["list"]],
  timeout: 60_000,
  expect: { timeout: 20_000 },
  use: {
    baseURL: tenantUrl,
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
      command: "bun run tests/browser/sap-mock.ts",
      cwd: tenantDir,
      url: `${sapMockUrl}/health`,
      reuseExistingServer: !process.env.CI,
      timeout: 30_000,
      env: {
        SAP_MOCK_PORT: String(sapMockPort),
      },
    },
    {
      command:
        "bun --conditions=react-server run tests/browser/seed.ts && bun run dev",
      cwd: tenantDir,
      url: `${tenantUrl}/api/health`,
      reuseExistingServer: !process.env.CI,
      timeout: 120_000,
      env: {
        TENANT_DATABASE_URL: databaseUrl,
        TENANT_BETTER_AUTH_SECRET: browserTestConfig.betterAuthSecret,
        TENANT_ENCRYPTION_KEY: browserTestConfig.encryptionKey,
        TENANT_BASE_URL: tenantUrl,
        TENANT_COOKIE_SECURE: "false",
        SAP_BASE_URL: sapMockUrl,
      },
    },
  ],
});
