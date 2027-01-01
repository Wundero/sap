import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";
import { fakeSapUrl } from "./credentials";

const adminDir = dirname(dirname(dirname(fileURLToPath(import.meta.url))));
const adminUrl = "http://127.0.0.1:3001";
const databaseUrl =
  process.env.ADMIN_TEST_DATABASE_URL ??
  process.env.TEST_DATABASE_URL ??
  "postgres://admin:admin@localhost:55434/admin";
const idpUrl = "http://127.0.0.1:8091";

const TENANT_ID = "11111111-1111-1111-1111-111111111111";
const APP_ID = "33333333-3333-3333-3333-333333333333";
const USER_ID = "44444444-4444-4444-4444-444444444444";
const RECORDING_ID = "55555555-5555-5555-5555-555555555555";
const EMPTY_TENANT_ID = "00000000-0000-0000-0000-000000000000";

const FORBIDDEN_TEXT = [
  "Secret Tenant Name",
  "Secret App Name",
  "secret-user-reference",
  "secret transcript content",
  "https://audio.example.test/secret-audio",
  "secret draft hint",
  "secret free text reason",
  "patient-secret@example.test",
];

async function signInWith(
  page: Page,
  personaLabel: string,
  providerLabel: "Company sign-in (OIDC)" | "Company sign-in (SAML)" = "Company sign-in (OIDC)",
) {
  await page.goto("/sign-in");
  await page.getByRole("button", { name: providerLabel }).click();
  await page.getByRole("button", { name: new RegExp(personaLabel) }).click();
}

async function expectNoForbiddenText(page: Page, body?: string) {
  const content = body ?? (await page.content());
  for (const sentinel of FORBIDDEN_TEXT) {
    expect(content).not.toContain(sentinel);
  }
}

async function seenRequests() {
  const response = await fetch(`${fakeSapUrl}/__seen`);
  return ((await response.json()) as {
    requests: Array<{
      path: string;
      query: string;
      role: string | null;
      actor: string | null;
      authorized: boolean;
    }>;
  }).requests;
}

test.describe.configure({ mode: "serial" });

test.beforeAll(() => {
  execFileSync("bun", ["run", "tests/browser/seed.ts"], {
    cwd: adminDir,
    env: {
      ...process.env,
      ADMIN_DATABASE_URL: databaseUrl,
      ADMIN_OIDC_ISSUER: idpUrl,
    },
  });
});

test("overview shows spend, idle, overhead, active sessions, queue delay and errors", async ({ page }) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  for (const label of [
    "Overview",
    "Usage and costs",
    "Overhead",
    "Performance",
    "Machines",
    "Audit",
  ]) {
    await expect(page.getByRole("link", { name: label, exact: true })).toBeVisible();
  }
  await expect(page.getByText("owner-1")).toBeVisible();
  await expect(page.getByText("full", { exact: true })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Overview", exact: true })).toBeVisible();
  await expect(page.getByText("Spend (tenant price)").first()).toBeVisible();
  await expect(page.getByText("$8.8000").first()).toBeVisible();
  await expect(page.getByText("Idle cost").first().first()).toBeVisible();
  await expect(page.getByText("$2.3400").first()).toBeVisible();
  await expect(page.getByText("Overhead cost").first()).toBeVisible();
  await expect(page.getByText("Active sessions").first()).toBeVisible();
  await expect(page.getByText("Queue delay", { exact: true }).first()).toBeVisible();
  await expect(page.getByText("4s").first()).toBeVisible();
  await expect(page.getByText("Errors", { exact: true }).first()).toBeVisible();
  await expect(page.getByText("Estimated (2 records)")).toBeVisible();
  await expect(page.getByText("Unpriced (1 records)")).toBeVisible();
  await expect(page.getByText(/Incomplete \/ settling/).first()).toBeVisible();
  await expectNoForbiddenText(page);

  const seen = await seenRequests();
  expect(
    seen.some(
      (entry) =>
        entry.path === "/v1/admin/performance" &&
        entry.role === "owner" &&
        entry.actor === "owner-1" &&
        entry.authorized,
    ),
  ).toBe(true);
});

test("usage and costs keep filters in the URL, paginate, export CSV and show states", async ({ page }) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  const url = `/usage?view=usage&tenant_id=${TENANT_ID}&app_id=${APP_ID}&user_id=${USER_ID}&recording_id=${RECORDING_ID}&model=whisper-large&machine=gpu-1&resource_type=gpu_seconds&group_by=tenant&group_by=recording&step=hour&limit=25&from=2026-03-01T00:00:00Z&to=2026-04-01T00:00:00Z`;
  await page.goto(url);
  await expect(page.getByRole("heading", { name: "Usage and costs" })).toBeVisible();
  await expect(page.locator("#usage-tenant")).toHaveValue(TENANT_ID);
  await expect(page.locator("#usage-app")).toHaveValue(APP_ID);
  await expect(page.locator("#usage-user")).toHaveValue(USER_ID);
  await expect(page.locator("#usage-recording")).toHaveValue(RECORDING_ID);
  await expect(page.locator("#usage-model")).toHaveValue("whisper-large");
  await expect(page.locator("#usage-machine")).toHaveValue("gpu-1");
  await expect(page.locator("#usage-resource")).toHaveValue("gpu_seconds");
  await expect(page.locator("#usage-step")).toHaveValue("hour");
  await expect(page.locator("#usage-limit")).toHaveValue("25");
  await expect(page.getByRole("checkbox", { name: "Tenant ID" })).toBeChecked();
  await expect(page.getByRole("checkbox", { name: "Recording ID" })).toBeChecked();
  await expect(page.getByRole("checkbox", { name: "Model" })).not.toBeChecked();
  await expect(page.getByText(TENANT_ID)).toHaveCount(1);
  await expect(page.getByText(RECORDING_ID)).toHaveCount(1);
  await expect(page.getByText("whisper-large").first()).toBeVisible();
  await expect(page.getByText("31.5")).toBeVisible();
  await expect(page.getByText("Estimated", { exact: true }).first()).toBeVisible();
  await expectNoForbiddenText(page);

  await page.getByRole("link", { name: "Costs", exact: true }).click();
  await expect(page).toHaveURL(/view=costs/);
  await expect(page).toHaveURL(new RegExp(`tenant_id=${TENANT_ID}`));
  await expect(page).toHaveURL(/group_by=tenant/);
  await expect(page).toHaveURL(/group_by=recording/);
  await expect(page).toHaveURL(/step=hour/);
  await expect(page.getByText("Tenant price").first()).toBeVisible();
  await expect(page.getByText("$8.8000").first()).toBeVisible();
  await expect(page.getByText("$0.8000").first()).toBeVisible();
  await expect(page.getByText("Missing price (1)").first()).toBeVisible();
  await expectNoForbiddenText(page);

  const exportHref = await page
    .getByRole("link", { name: "Export cost CSV" })
    .getAttribute("href");
  expect(exportHref).toContain("/api/admin/export/costs?");
  expect(exportHref).toContain("format=csv");
  expect(exportHref).toContain(`tenant_id=${TENANT_ID}`);
  expect(exportHref).toContain("group_by=tenant");
  const csvResponse = await page.request.get(exportHref!);
  expect(csvResponse.status()).toBe(200);
  expect(csvResponse.headers()["content-type"]).toContain("text/csv");
  const csvBody = await csvResponse.text();
  expect(csvBody.startsWith("bucket_start,")).toBe(true);
  expect(csvBody).toContain(TENANT_ID);
  await expectNoForbiddenText(page, csvBody);

  await expect(page.getByRole("link", { name: "Next page" })).toBeVisible();
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(/cursor=costs-cursor-1/);
  await expect(page.getByText("2026-03-02T00:00:00Z")).toBeVisible();
  await expect(page.getByRole("link", { name: "First page" })).toBeVisible();

  await page.locator("#usage-tenant").fill("22222222-2222-2222-2222-222222222222");
  await page.locator("#usage-step").selectOption("month");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page).toHaveURL(/tenant_id=22222222-2222-2222-2222-222222222222/);
  await expect(page).toHaveURL(/step=month/);
  await expect(page).not.toHaveURL(/cursor=/);

  await page.goto(`/usage?view=usage&tenant_id=${EMPTY_TENANT_ID}`);
  await expect(page.getByText("No usage rows match these filters.")).toBeVisible();

  await page.goto("/usage?view=costs&from=invalid");
  await expect(page.getByText("Could not load costs")).toBeVisible();
  await expect(page.getByText(/rejected these filters/i)).toBeVisible();
  await expectNoForbiddenText(page);
});

test("overhead and performance show trends, queues, latency, errors and URL filters", async ({ page }) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  await page.goto(
    `/overhead?tenant_id=${TENANT_ID}&from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z&step=day`,
  );
  await expect(page.getByRole("heading", { name: "Overhead", exact: true })).toBeVisible();
  await expect(page.getByText("failed_attempt")).toBeVisible();
  await expect(page.getByText("shadow_model").first()).toBeVisible();
  await expect(page.getByText("idle").first()).toBeVisible();
  await expect(page.getByText("Deployment-wide").first()).toBeVisible();
  await expect(page.getByText(TENANT_ID)).toBeVisible();
  await expect(page.getByText("$5.6400").first()).toBeVisible();
  await expect(page.getByText("$3.3000").first()).toBeVisible();
  await expect(page.getByText("$2.3400").first()).toBeVisible();
  await expect(page.getByRole("heading", { name: "Overhead trend" })).toBeVisible();
  await expectNoForbiddenText(page);
  const overheadCsv = await page
    .getByRole("link", { name: "Export overhead CSV" })
    .getAttribute("href");
  expect(overheadCsv).toContain("format=csv");
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(/cursor=overhead-cursor-1/);
  await expect(page.getByText("email").first()).toBeVisible();

  await page.goto(
    `/performance?from=2026-05-01T00:00:00Z&to=2026-05-02T00:00:00Z&step=hour`,
  );
  await expect(page.getByRole("heading", { name: "Performance", exact: true })).toBeVisible();
  await expect(page.getByText("sap.jobs.completed").first()).toBeVisible();
  await expect(page.getByText("http.server.request.duration").first()).toBeVisible();
  await expect(page.getByText("sap.jobs.queue.age").first()).toBeVisible();
  await expect(page.getByText("sap.api.errors").first()).toBeVisible();
  await expect(page.getByText("/v1/jobs").first()).toBeVisible();
  await expect(page.getByText("500").first()).toBeVisible();
  await expect(page.getByText("3").first()).toBeVisible();
  await expect(page.locator("#performance-from")).toHaveValue("2026-05-01T00:00:00Z");
  await expect(page.locator("#performance-to")).toHaveValue("2026-05-02T00:00:00Z");
  await expect(page.locator("#performance-step")).toHaveValue("hour");
  await expectNoForbiddenText(page);

  const seen = await seenRequests();
  expect(
    seen.some(
      (entry) =>
        entry.path === "/v1/admin/performance" &&
        entry.query.includes("step=hour") &&
        entry.query.includes("from=2026-05-01T00%3A00%3A00Z") &&
        entry.role === "owner" &&
        entry.actor === "owner-1",
    ),
  ).toBe(true);

  await page.locator("#performance-step").selectOption("day");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page).toHaveURL(/step=day/);
  await page.goto("/performance?from=invalid");
  await expect(page.getByText("Could not load performance")).toBeVisible();
});

test("machines shows hardware, loaded models, use, idle cost and missing prices", async ({ page }) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  await page.goto("/machines?from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z");
  await expect(page.getByRole("heading", { name: "Machines", exact: true })).toBeVisible();
  await expect(page.getByText("Hardware and loaded models").first()).toBeVisible();
  await expect(page.getByText("node-1").first()).toBeVisible();
  await expect(page.getByText(/NVIDIA L4/)).toBeVisible();
  await expect(page.getByText("whisper-large@v3").first()).toBeVisible();
  await expect(page.getByText("gpu-1").first()).toBeVisible();
  await expect(page.getByText("50%").first()).toBeVisible();
  await expect(page.getByText("Idle cost").first().first()).toBeVisible();
  await expect(page.getByText("$2.0000").first()).toBeVisible();
  await expect(page.getByRole("link", { name: "Next page" })).toBeVisible();
  await expectNoForbiddenText(page);

  const exportHref = await page
    .getByRole("link", { name: "Export machines CSV" })
    .getAttribute("href");
  expect(exportHref).toContain("/api/admin/export/machines?");
  expect(exportHref).toContain("format=csv");
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(/cursor=gpu-unpriced/);
  await expect(page.getByText("gpu-unpriced").first()).toBeVisible();
  await expect(page.getByText("Missing price (3)").first()).toBeVisible();

  await page.goto("/machines");
  await page.locator("#machines-machine").fill("gpu-1");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page).toHaveURL(/machine=gpu-1/);
  await expect(page.locator("#machines-machine")).toHaveValue("gpu-1");
});

test("audit covers admin and model records, filters, pagination and privacy", async ({ page }) => {
  await signInWith(page, "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  await page.goto(`/audit?tenant_id=${TENANT_ID}&action=costs.price.set`);
  await expect(page.getByRole("heading", { name: "Audit", exact: true })).toBeVisible();
  await expect(page.getByText("costs.price.set").first()).toBeVisible();
  await expect(page.getByText("gpu_seconds").first()).toBeVisible();
  await expect(page.getByText("owner-1").first()).toBeVisible();
  await expect(page.getByText("limit_value").first()).toBeVisible();
  await expect(page.getByText("read_only").first()).toBeVisible();
  await expect(page.locator("#audit-tenant")).toHaveValue(TENANT_ID);
  await expect(page.locator("#audit-action")).toHaveValue("costs.price.set");
  await expectNoForbiddenText(page);

  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(/cursor=101/);
  await expect(page.getByText("tenant.suspend").first()).toBeVisible();
  await expect(page.getByText("suspended").first()).toBeVisible();
  await expectNoForbiddenText(page);

  await page.goto("/audit?view=admin&action=missing");
  await expect(page.getByText("No admin audit records match these filters.")).toBeVisible();
  await page.goto("/audit?view=admin&after=invalid");
  await expect(page.getByText("Could not load admin audit")).toBeVisible();

  await page.goto(`/audit?view=model&tenant_id=${TENANT_ID}&model=whisper-large&override=true&purpose=asr`);
  await expect(page.getByText("whisper-large", { exact: true })).toBeVisible();
  await expect(page.getByText("v3", { exact: true })).toBeVisible();
  await expect(page.getByText("asr", { exact: true })).toBeVisible();
  await expect(page.getByText("standard · overridden")).toBeVisible();
  await expect(page.getByText(/"language": "en"/)).toBeVisible();
  await expect(page.getByText(/"prompt_echo": 2/)).toBeVisible();
  await expect(page.locator("#model-audit-tenant")).toHaveValue(TENANT_ID);
  await expect(page.locator("#model-audit-model")).toHaveValue("whisper-large");
  await expect(page.locator("#model-audit-purpose")).toHaveValue("asr");
  await expect(page.locator("#model-audit-override")).toHaveValue("true");
  await expectNoForbiddenText(page);

  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page).toHaveURL(/cursor=9001/);
  await expect(page.getByText("diarization", { exact: true })).toBeVisible();
  await expect(page.getByText("shadow", { exact: true })).toBeVisible();

  await page.goto("/audit?view=model&purpose=missing");
  await expect(page.getByText("No model audit records match these filters.")).toBeVisible();
  await page.goto("/audit?view=model&after=invalid");
  await expect(page.getByText("Could not load model audit")).toBeVisible();
});

test("each panel role sees role-appropriate navigation and calls SAP with its own role credential", async ({
  browser,
}) => {
  const personas = [
    ["Viewer Example", "viewer", "viewer-1"],
    ["Billing Example", "billing", "billing-1"],
    ["Operator Example", "operator", "operator-1"],
  ] as const;
  for (const [persona, role, subject] of personas) {
    const context = await browser.newContext();
    const page = await context.newPage();
    await signInWith(page, persona);
    await expect(page).toHaveURL(`${adminUrl}/`);
    await expect(page.getByText(subject)).toBeVisible();
    await expect(page.getByText(role, { exact: true }).first()).toBeVisible();
    for (const label of [
      "Overview",
      "Usage and costs",
      "Overhead",
      "Performance",
      "Machines",
      "Models",
      "Settings",
      "Tenants",
      "Defaults",
      "Email",
      "Audit",
    ]) {
      await expect(page.getByRole("link", { name: label, exact: true })).toBeVisible();
    }
    await expect(page.getByRole("link", { name: "Admin access", exact: true })).toHaveCount(0);
    await page.goto("/usage?view=usage");
    await expect(page.getByRole("heading", { name: "Usage and costs" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Export usage CSV" })).toBeVisible();
    await expectNoForbiddenText(page);

    await page.goto("/tenants");
    await expect(page.getByRole("heading", { name: "Tenants", exact: true })).toBeVisible();
    if (role === "operator") {
      await expect(page.getByRole("button", { name: "Create tenant" })).toBeVisible();
    } else {
      await expect(page.getByRole("button", { name: "Create tenant" })).toHaveCount(0);
      await expect(page.getByText("Read-only for your role")).toBeVisible();
    }
    await page.goto("/admin-access");
    await expect(page.getByText("cannot view panel people or manage admin credentials")).toBeVisible();
    await expectNoForbiddenText(page);

    const seen = await seenRequests();
    const latest = [...seen].reverse().find((entry) => entry.path === "/v1/admin/usage");
    expect(latest).toMatchObject({
      role,
      actor: subject,
      authorized: true,
    });
    const html = await page.content();
    expect(html).not.toContain("browser-secret");
    expect(html).not.toContain("SAP_ADMIN_CREDENTIAL");
    await context.close();
  }
});
