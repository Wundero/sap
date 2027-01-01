import { execFileSync } from "node:child_process";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";
import { browserTestCredentials, fakeSapUrl } from "./credentials";

const adminDir = dirname(dirname(dirname(fileURLToPath(import.meta.url))));
const adminUrl = "http://127.0.0.1:3001";
const databaseUrl =
  process.env.ADMIN_TEST_DATABASE_URL ??
  process.env.TEST_DATABASE_URL ??
  "postgres://admin:admin@localhost:55434/admin";
const idpUrl = "http://127.0.0.1:8091";

const TENANT_ID = "11111111-1111-1111-1111-111111111111";
const OTHER_TENANT_ID = "22222222-2222-2222-2222-222222222222";
const APP_ID = "33333333-3333-3333-3333-333333333333";

const FORBIDDEN_TEXT = [
  "Secret App Name",
  "secret-user-reference",
  "secret transcript content",
  "https://audio.example.test/secret-audio",
  "secret draft hint",
  "secret free text reason",
  "patient-secret@example.test",
];

async function signInWith(page: Page, personaLabel: string) {
  await page.goto("/sign-in");
  await page.getByRole("button", { name: "Company sign-in (OIDC)" }).click();
  await page.getByRole("button", { name: new RegExp(personaLabel) }).click();
}

async function expectNoForbiddenText(page: Page, body?: string) {
  const content = body ?? (await page.content());
  for (const sentinel of FORBIDDEN_TEXT) {
    expect(content).not.toContain(sentinel);
  }
}

test.describe.configure({ mode: "serial" });

test.beforeAll(async () => {
  execFileSync("bun", ["run", "tests/browser/seed.ts"], {
    cwd: adminDir,
    env: {
      ...process.env,
      ADMIN_DATABASE_URL: databaseUrl,
      ADMIN_OIDC_ISSUER: idpUrl,
    },
  });
  const reset = await fetch(`${fakeSapUrl}/__reset`);
  expect(reset.status).toBe(200);
});

test("owner creates a tenant, manages lifecycle and invites, and sees tenant detail by IDs", async ({
  page,
}) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  await expect(page.getByRole("link", { name: "Admin access", exact: true })).toBeVisible();

  await page.goto("/tenants");
  await expect(page.getByRole("heading", { name: "Tenants", exact: true })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Create tenant" })).toBeVisible();
  await page.locator("#tenant-create-name").fill("Operations Tenant");
  await page.getByRole("button", { name: "Create tenant", exact: true }).click();
  await expect(page).toHaveURL(/\/tenants\/[0-9a-f-]+\?notice=/);
  await expect(page.getByRole("heading", { name: "Operations Tenant" })).toBeVisible();
  await expect(page.getByText(/Created tenant/)).toBeVisible();
  for (const heading of [
    "Lifecycle",
    "Spend limit, reset period and alerts",
    "Compliance, limits, markup and storage permissions",
    "Tenant API keys",
    "Apps",
    "OAuth clients",
    "Quota policies",
    "OIDC identity mappings",
  ]) {
    await expect(page.getByRole("heading", { name: heading })).toBeVisible();
  }

  await page.getByRole("button", { name: "Suspend tenant", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Suspend tenant" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Suspend tenant" }).click();
  await expect(page.getByText(/Suspended tenant/)).toBeVisible();
  await expect(page.getByText("suspended", { exact: true }).first()).toBeVisible();

  await page.getByRole("button", { name: "Activate tenant", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Activate tenant" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Activate tenant" }).click();
  await expect(page.getByText(/Activated tenant/)).toBeVisible();
  await expect(page.getByText("active", { exact: true }).first()).toBeVisible();

  await page.goto("/tenants");
  await page.locator("#tenant-invite-email").fill("invitee@example.test");
  await page.locator("#tenant-invite-limits").fill("concurrent_jobs=2");
  await page.getByRole("button", { name: "Create invite", exact: true }).click();
  await expect(page.getByText("Tenant invite token (shown once)")).toBeVisible();
  await expect(page.getByText("placeholder-tenant-invite-token")).toBeVisible();

  const pendingRow = page.getByRole("row", { name: /Pending Organization/ });
  await pendingRow.getByRole("button", { name: "Reject", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Reject" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Reject" }).click();
  await expect(page.getByText(/Rejected sign-up/)).toBeVisible();
  await expectNoForbiddenText(page);

  await page.goto(`/tenants/${TENANT_ID}`);
  await expect(page.getByRole("heading", { name: "Example Tenancy" })).toBeVisible();
  await expect(page.getByText(TENANT_ID).first()).toBeVisible();
  await expect(page.getByText(APP_ID).first()).toBeVisible();
  await expectNoForbiddenText(page);

  await page.locator(`#destination-add-${APP_ID}`).fill("s3-archive");
  await page.getByRole("button", { name: "Allow destination", exact: true }).click();
  await expect(page.getByText(/Allowed storage destination s3-archive/)).toBeVisible();
  await expect(page.getByText("s3-archive", { exact: true })).toBeVisible();
  await expectNoForbiddenText(page);
});

test("settings previews, applies a ROVER weight change, handles a conflict and restores it", async ({
  page,
  context,
}) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);

  await page.goto("/settings");
  await expect(page.getByRole("heading", { name: "Settings", exact: true })).toBeVisible();
  const pipeline = page.locator("#settings-pipeline-asr");
  await expect(pipeline).toHaveValue(/"weight": 0\.8/);
  await expect(page.locator("#settings-worker-qa-flag-threshold")).toBeDisabled();
  await expect(page.getByText("Locked by deployment file").first()).toBeVisible();

  const secondPage = await context.newPage();
  await secondPage.goto("/settings");
  await expect(secondPage.locator("#settings-pipeline-asr")).toHaveValue(/"weight": 0\.8/);

  await pipeline.fill(
    JSON.stringify(
      [
        {
          id: "whisper-large",
          version: "v3",
          weight: 0.9,
          url: "http://onnx-whisper:8081",
        },
        {
          id: "qwen3-asr",
          version: "v1",
          weight: 1,
          url: "http://vllm-qwen3-asr:8000",
        },
      ],
      null,
      2,
    ),
  );
  await page.getByRole("button", { name: "Compare / preview changes" }).click();
  await expect(page.getByRole("heading", { name: "Preview result" })).toBeVisible();
  await expect(page.getByText("Valid", { exact: true })).toBeVisible();
  await expect(page.getByText("pipeline.asr").first()).toBeVisible();
  await expect(pipeline).toHaveValue(/"weight": 0\.9/);

  await page.locator("#settings-reason").fill("Tune ROVER weight from calibration");
  await page.getByRole("button", { name: "Apply settings", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm apply settings" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm apply settings" }).click();
  await expect(page).toHaveURL(/\/settings\?.*notice=/);
  await expect(page.getByText(/Saved settings version 3/)).toBeVisible();
  await expect(page.locator("#settings-pipeline-asr")).toHaveValue(/"weight": 0\.9/);

  await secondPage.locator("#settings-pipeline-asr").fill(
    JSON.stringify([
      { id: "whisper-large", version: "v3", weight: 0.85 },
    ]),
  );
  await secondPage.locator("#settings-reason").fill("Stale edit");
  await secondPage.getByRole("button", { name: "Apply settings", exact: true }).click();
  await secondPage.getByRole("button", { name: "Confirm apply settings" }).click();
  await expect(secondPage.getByText("Version conflict", { exact: true })).toBeVisible();
  await expect(secondPage.getByRole("link", { name: "Reload current settings" })).toBeVisible();
  await secondPage.close();

  await page.goto("/settings?version=2");
  await expect(page.getByRole("heading", { name: "Version 2 detail" })).toBeVisible();
  await page.locator("#settings-restore-reason").fill("Restore baseline weight");
  await page.getByRole("button", { name: "Restore version 2", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Restore version 2" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Restore version 2" }).click();
  await expect(page).toHaveURL(/\/settings\?.*notice=/);
  await expect(page.getByText(/Restored version 2 as new version 4/)).toBeVisible();
  await expect(page.locator("#settings-pipeline-asr")).toHaveValue(/"weight": 0\.8/);
  await expect(
    page.getByRole("row").filter({ hasText: "Restore baseline weight" }),
  ).toBeVisible();
  await page.goto("/settings?version=4");
  await expect(page.getByText("Restored from 2")).toBeVisible();
});

test("models, defaults, email and admin access pages work with effect and privacy", async ({
  page,
}) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);

  await page.goto("/models?model_id=whisper-large&outcome=failed");
  await expect(page.getByRole("heading", { name: "Models", exact: true })).toBeVisible();
  await expect(page.locator("#models-outcome")).toHaveValue("failed");
  await expect(page.getByText("whisper-large").first()).toBeVisible();
  await expect(page.getByText("Selected model: whisper-large")).toBeVisible();
  await expect(page.getByText("v2", { exact: true }).first()).toBeVisible();
  await expect(page.getByRole("cell", { name: "failed", exact: true }).first()).toBeVisible();
  await expect(page.getByRole("cell", { name: "passed", exact: true }).first()).toBeVisible();
  await page.locator("#model-promote-manifest").fill(
    'id = "whisper-large"\nversion = "v4"\n',
  );
  await page.getByRole("button", { name: "Promote manifest", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Promote manifest" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Promote manifest" }).click();
  await expect(page.getByText(/Promoted whisper-large to v4/)).toBeVisible();
  await page.getByRole("button", { name: "Roll back to retired version", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Roll back to retired version" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Roll back to retired version" }).click();
  await expect(page.getByText(/Rolled back whisper-large to v3/)).toBeVisible();
  await expectNoForbiddenText(page);

  await page.goto("/defaults");
  await expect(page.getByRole("heading", { name: "Defaults", exact: true })).toBeVisible();
  await page.locator("#defaults-alerts").fill("1\n50\n500");
  await page.getByRole("button", { name: "Save defaults", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Save defaults" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Save defaults" }).click();
  await expect(page.getByText(/Updated spend defaults/)).toBeVisible();
  await expect(page.locator("#defaults-alerts")).toHaveValue("1\n50\n500");
  await expectNoForbiddenText(page);

  await page.goto(`/email?tenant_id=${TENANT_ID}&message_type=verification`);
  await expect(page.getByRole("heading", { name: "Email", exact: true })).toBeVisible();
  await expect(page.locator("#email-tenant")).toHaveValue(TENANT_ID);
  await expect(page.locator("#email-type")).toHaveValue("verification");
  await expect(page.getByText("$0.1200").first()).toBeVisible();
  await expect(page.getByText("hash-bounce-1")).toBeVisible();
  await expect(page.getByText("Backend: ses")).toBeVisible();
  await expectNoForbiddenText(page);
  await page.getByRole("button", { name: "Clear suppression", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Clear suppression" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Clear suppression" }).click();
  await expect(page.getByText(/Cleared bounce\/complaint suppression/)).toBeVisible();
  await expect(page.getByText("0 active suppressions")).toBeVisible();
  await expectNoForbiddenText(page);

  await page.goto("/admin-access");
  await expect(page.getByRole("heading", { name: "Admin access", exact: true })).toBeVisible();
  await expect(page.getByText("owner@example.test").first()).toBeVisible();
  await expect(page.getByRole("heading", { name: "Admin credentials", exact: true })).toBeVisible();
  await expect(await page.getByText("99999999-9999-9999-9999-999999999999").count()).toBeGreaterThan(0);
  const createForm = page
    .getByRole("button", { name: "Create credential", exact: true })
    .locator("xpath=ancestor::form");
  await createForm.locator('input[name="scopes"][value="read_only"]').check();
  await createForm.getByRole("button", { name: "Create credential", exact: true }).click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Create credential" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Create credential" }).click();
  await expect(page.getByText("placeholder-admin-credential-secret")).toBeVisible();
  await expect(page.getByText("New admin credential secret (shown once)")).toBeVisible();

  await page.getByText("Manage", { exact: true }).first().click();
  await page.getByRole("button", { name: "Rotate credential", exact: true }).first().click();
  await expect(page.getByRole("alertdialog", { name: "Confirm Rotate credential" })).toBeVisible();
  await page.getByRole("button", { name: "Confirm Rotate credential" }).click();
  await expect(page.getByText("placeholder-rotated-admin-secret")).toBeVisible();
  await expectNoForbiddenText(page);
});

test("role guards hide/disable writes and the admin API rejects forbidden credentials", async ({
  browser,
}) => {
  const viewerContext = await browser.newContext();
  const viewerPage = await viewerContext.newPage();
  await signInWith(viewerPage, "Viewer Example");
  await expect(viewerPage).toHaveURL(`${adminUrl}/`);

  await viewerPage.goto("/settings");
  await expect(viewerPage.getByText("Read-only for your role")).toBeVisible();
  await expect(viewerPage.getByRole("button", { name: "Apply settings" })).toBeDisabled();
  await expect(viewerPage.getByRole("button", { name: "Compare / preview changes" })).toBeDisabled();
  await viewerPage.goto("/tenants");
  await expect(viewerPage.getByRole("button", { name: "Create tenant" })).toHaveCount(0);
  await viewerPage.goto("/models?model_id=whisper-large");
  await expect(viewerPage.getByRole("button", { name: "Promote manifest" })).toHaveCount(0);
  await viewerPage.goto("/email");
  await expect(viewerPage.getByRole("button", { name: "Clear suppression" })).toHaveCount(0);
  await expectNoForbiddenText(viewerPage);
  await viewerContext.close();

  const operatorContext = await browser.newContext();
  const operatorPage = await operatorContext.newPage();
  await signInWith(operatorPage, "Operator Example");
  await expect(operatorPage).toHaveURL(`${adminUrl}/`);
  await expect(operatorPage.getByRole("link", { name: "Admin access", exact: true })).toHaveCount(0);
  await operatorPage.goto("/admin-access");
  await expect(operatorPage.getByText("cannot view panel people or manage admin credentials")).toBeVisible();
  await operatorPage.goto("/settings");
  await expect(operatorPage.getByRole("button", { name: "Apply settings", exact: true })).toBeVisible();
  await operatorPage.goto("/tenants");
  await expect(operatorPage.getByRole("button", { name: "Create tenant", exact: true })).toBeVisible();
  await operatorContext.close();

  const deniedWrite = await fetch(`${fakeSapUrl}/v1/admin/tenants`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${browserTestCredentials.viewer}`,
      "x-sap-actor": "viewer-1",
      "content-type": "application/json",
    },
    body: JSON.stringify({ name: "Should Fail" }),
  });
  expect(deniedWrite.status).toBe(403);

  const deniedCredentials = await fetch(`${fakeSapUrl}/v1/admin/credentials`, {
    headers: {
      authorization: `Bearer ${browserTestCredentials.operator}`,
      "x-sap-actor": "operator-1",
    },
  });
  expect(deniedCredentials.status).toBe(403);

  const allowedRead = await fetch(`${fakeSapUrl}/v1/admin/models`, {
    headers: {
      authorization: `Bearer ${browserTestCredentials.viewer}`,
      "x-sap-actor": "viewer-1",
    },
  });
  expect(allowedRead.status).toBe(200);
});
