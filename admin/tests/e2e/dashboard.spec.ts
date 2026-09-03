import { expect, test } from "@playwright/test";

const DEV_DATABASE_URL =
  process.env.DATABASE_URL ?? "postgresql://sap:sap_dev@localhost:5432/sap";

let seededJobId: string | null = null;

test.beforeAll(async () => {
  process.env.DATABASE_URL = DEV_DATABASE_URL;
  process.env.SKIP_ENV_VALIDATION = "1";

  const { db } = await import("@sap-admin/db");
  const { jobs, jobStages } = await import("@sap-admin/db/schema");
  const { randomUUID } = await import("node:crypto");

  const jobId = randomUUID();
  await db.insert(jobs).values({
    jobId,
    status: "completed",
    requestJson: { audio_path: "/tmp/e2e-test.wav" },
  });
  await db.insert(jobStages).values([
    { jobId, stageName: "preprocess", status: "completed" },
    { jobId, stageName: "finalize", status: "completed" },
  ]);
  seededJobId = jobId;
});

test("unauthenticated user is redirected to login", async ({ page }) => {
  await page.goto("/jobs");
  await expect(page).toHaveURL(/\/login/);
});

test("register, login, and browse dashboard pages", async ({ page }) => {
  const email = `e2e-${Date.now()}@example.com`;

  await page.goto("/register");
  await page.getByLabel("Name").fill("E2E Tester");
  await page.getByLabel("Email").fill(email);
  await page.getByLabel("Password", { exact: true }).fill("TestPass123");
  await page.getByLabel("Confirm Password").fill("TestPass123");
  await page.getByRole("button", { name: "Sign Up" }).click();

  await expect(page).toHaveURL(/\/jobs/);

  await page.goto("/analytics");
  await expect(page.getByText("Analytics")).toBeVisible();

  await page.goto("/config");
  await expect(page.getByText("Admin access required")).toBeVisible();

  await page.goto("/live");
  await expect(page.getByText("Live sessions")).toBeVisible();
});

test("jobs list renders and navigates to job detail", async ({ page }) => {
  await page.goto("/register");
  const email = `e2e-${Date.now()}-detail@example.com`;
  await page.getByLabel("Name").fill("E2E Tester");
  await page.getByLabel("Email").fill(email);
  await page.getByLabel("Password", { exact: true }).fill("TestPass123");
  await page.getByLabel("Confirm Password").fill("TestPass123");
  await page.getByRole("button", { name: "Sign Up" }).click();
  await expect(page).toHaveURL(/\/jobs/);

  await expect(page.getByText("Job ID")).toBeVisible();

  if (seededJobId) {
    await page.goto(`/jobs/${seededJobId}`);
    await expect(page.getByText("Pipeline")).toBeVisible();
    await expect(page.getByText("Result")).toBeVisible();
  }
});
