import { expect, test, type Page } from "@playwright/test";
import postgres from "postgres";
import { browserTestConfig } from "../../playwright.config";

const { tenantUrl, sapMockUrl, tenantCredentialA, databaseUrl } =
  browserTestConfig;

const panelDb = postgres(databaseUrl, { max: 1, onnotice: () => undefined });

async function resetMock() {
  await fetch(`${sapMockUrl}/__test/reset`, { method: "POST" });
}

async function mockToken(
  recipient: string,
  type: "signup" | "verify_email" | "contact" | "team_invite",
): Promise<string> {
  const response = await fetch(
    `${sapMockUrl}/__test/token?recipient=${encodeURIComponent(recipient)}&type=${type}`,
  );
  expect(response.ok).toBe(true);
  const body = (await response.json()) as { token: string };
  return body.token;
}

async function setMockDollarsEnabled(enabled: boolean) {
  const response = await fetch(`${sapMockUrl}/__test/config`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ dollarsEnabled: enabled }),
  });
  expect(response.ok).toBe(true);
}

function formFor(page: Page, buttonName: string) {
  return page.locator("form").filter({
    has: page.getByRole("button", { name: buttonName, exact: true }),
  });
}

async function completeMagicLink(
  page: Page,
  email: string,
  expectedPath = "/",
) {
  await page.goto("/sign-in");
  await page.getByLabel("Email address").fill(email);
  await page.getByRole("button", { name: "Email me a sign-in link" }).click();
  await expect(
    page.getByText(/a sign-in link is on its way/i),
  ).toBeVisible();
  const token = await mockToken(email, "verify_email");
  await page.goto(`/verify-email?token=${encodeURIComponent(token)}`);
  await page.getByRole("button", { name: "Verify email" }).click();
  await expect(page).toHaveURL(`${tenantUrl}${expectedPath}`);
}

test.beforeEach(async () => {
  await resetMock();
  // New browser contexts exercise sign-in repeatedly; clear the panel's
  // durable Better Auth rate-limit counters between tests.
  await panelDb`DELETE FROM rate_limit`;
});

test.afterAll(async () => {
  await panelDb.end({ timeout: 5 });
});

test.describe.configure({ mode: "serial" });

test("a new tenant signs up, verifies email and reaches the team dashboard without seeing the credential", async ({
  page,
}) => {
  const bodies: string[] = [];
  const authHeaders: string[] = [];
  page.on("response", async (response) => {
    const contentType = response.headers()["content-type"] ?? "";
    if (
      contentType.includes("text/html") ||
      contentType.includes("application/json") ||
      contentType.includes("javascript")
    ) {
      const text = await response.text().catch(() => "");
      bodies.push(text);
    }
  });
  page.on("request", (request) => {
    const authorization = request.headers()["authorization"];
    if (authorization) authHeaders.push(authorization);
  });

  await page.goto("/sign-up");
  await expect(page.getByText(/Sign-up mode on this deployment:/)).toContainText(
    "open",
  );
  await page.getByLabel("Tenant or team name").fill("Signup Team");
  await page.getByLabel("Email address").fill("signup@example.test");
  await page.getByRole("button", { name: "Create tenant" }).click();
  await expect(page.getByRole("status")).toContainText("Check your email");

  const signupToken = await mockToken("signup@example.test", "signup");
  await page.goto(`/verify-email?token=${encodeURIComponent(signupToken)}`);
  await page.getByRole("button", { name: "Verify email" }).click();
  await expect(page).toHaveURL(/\/sign-in\?verified=1/);
  await expect(page.getByText("Email verified")).toBeVisible();

  await page.getByLabel("Email address").fill("signup@example.test");
  await page.getByRole("button", { name: "Email me a sign-in link" }).click();
  await expect(
    page.getByText(/a sign-in link is on its way/i),
  ).toBeVisible();
  const magicToken = await mockToken("signup@example.test", "verify_email");
  await page.goto(`/verify-email?token=${encodeURIComponent(magicToken)}`);
  await page.getByRole("button", { name: "Verify email" }).click();
  await expect(page).toHaveURL(`${tenantUrl}/`);
  await expect(page.getByText("Signup Team")).toBeVisible();
  await expect(page.getByText("owner", { exact: true })).toBeVisible();

  const html = await page.content();
  expect(html).not.toContain("sapk_");
  for (const body of bodies) {
    expect(body).not.toContain("sapk_");
  }
  expect(authHeaders).toEqual([]);
});

test("apps, API keys, OAuth clients and registration tokens are managed with show-once secrets and no tenant credential in the browser", async ({
  page,
}) => {
  const bodies: string[] = [];
  const authHeaders: string[] = [];
  page.on("response", async (response) => {
    const contentType = response.headers()["content-type"] ?? "";
    if (
      contentType.includes("text/html") ||
      contentType.includes("application/json") ||
      contentType.includes("javascript")
    ) {
      const text = await response.text().catch(() => "");
      bodies.push(text);
    }
  });
  page.on("request", (request) => {
    const authorization = request.headers()["authorization"];
    if (authorization) authHeaders.push(authorization);
  });

  await completeMagicLink(page, "owner@example.test");
  await page.goto("/teams/team-a/apps");
  await expect(page.getByText("No apps yet.")).toBeVisible();

  const createAppForm = formFor(page, "Create app");
  await createAppForm.getByLabel("App name").fill("Demo App");
  await createAppForm.getByRole("button", { name: "Create app" }).click();
  await expect(page.getByRole("link", { name: "Demo App" })).toBeVisible();
  await page.getByRole("link", { name: "Demo App" }).click();
  await expect(page).toHaveURL(/\/teams\/team-a\/apps\/[^/]+$/);
  const appId = page.url().split("/").pop()!;

  const keyForm = formFor(page, "Create API key");
  await keyForm.getByLabel("audio:write").check();
  await keyForm.getByLabel("jobs:read").check();
  await keyForm.getByRole("button", { name: "Create API key" }).click();
  await expect(page.getByTestId("once-secret")).toBeVisible();
  const keySecret =
    (await page.getByTestId("once-secret").locator("code").textContent()) ?? "";
  expect(keySecret.startsWith("sapk_")).toBe(true);
  await expect(page.getByText("member", { exact: true }).first()).toBeVisible();
  await page.reload();
  await expect(page.getByTestId("once-secret")).toHaveCount(0);
  expect(await page.content()).not.toContain(keySecret);

  await page.getByRole("button", { name: "Rotate", exact: true }).first().click();
  await expect(page.getByTestId("once-secret")).toContainText("New API key");
  const rotatedSecret =
    (await page.getByTestId("once-secret").locator("code").textContent()) ?? "";
  expect(rotatedSecret.startsWith("sapk_")).toBe(true);
  expect(rotatedSecret).not.toBe(keySecret);
  await page.reload();
  await expect(page.getByTestId("once-secret")).toHaveCount(0);
  await page
    .getByRole("button", { name: "Revoke key", exact: true })
    .first()
    .click();
  await expect(
    page.getByText("revoked", { exact: true }).first(),
  ).toBeVisible();

  const oauthForm = formFor(page, "Create OAuth client");
  await oauthForm.getByLabel("Client name").fill("CI client");
  await oauthForm.getByLabel("jobs:read").check();
  await oauthForm.getByRole("button", { name: "Create OAuth client" }).click();
  await expect(page.getByTestId("once-secret")).toContainText("OAuth client secret");
  const oauthSecret =
    (await page.getByTestId("once-secret").locator("code").textContent()) ?? "";
  expect(oauthSecret.startsWith("sapcs_")).toBe(true);
  await expect(page.getByText("CI client", { exact: true }).first()).toBeVisible();
  await page.reload();
  await expect(page.getByTestId("once-secret")).toHaveCount(0);
  expect(await page.content()).not.toContain(oauthSecret);

  await page
    .getByRole("button", { name: "Rotate credential", exact: true })
    .first()
    .click();
  await expect(page.getByTestId("once-secret")).toContainText(
    "New OAuth client secret",
  );
  await page.reload();
  await page
    .getByRole("button", { name: "Revoke client", exact: true })
    .first()
    .click();
  await expect(
    page
      .locator("div.rounded-lg")
      .filter({ hasText: "CI client" })
      .first()
      .getByText("revoked", { exact: true }),
  ).toBeVisible();

  const registrationForm = formFor(page, "Create registration token");
  await registrationForm.getByLabel("Token name").fill("DCR token");
  await registrationForm
    .getByRole("button", { name: "Create registration token" })
    .click();
  await expect(page.getByTestId("once-secret")).toContainText(
    "OAuth registration token",
  );
  const registrationSecret =
    (await page.getByTestId("once-secret").locator("code").textContent()) ?? "";
  expect(registrationSecret.startsWith("saprt_")).toBe(true);
  await expect(page.getByText("DCR token", { exact: true }).first()).toBeVisible();
  await page.reload();
  await expect(page.getByTestId("once-secret")).toHaveCount(0);
  expect(await page.content()).not.toContain(registrationSecret);
  await page
    .getByRole("button", { name: "Revoke token", exact: true })
    .first()
    .click();
  await expect(
    page
      .locator("div.rounded-lg")
      .filter({ hasText: "DCR token" })
      .first()
      .getByText("revoked", { exact: true }),
  ).toBeVisible();

  const metadataForm = formFor(page, "Approve metadata client");
  await metadataForm
    .getByLabel("Metadata document URL")
    .fill("https://client.example.test/.well-known/oauth-client");
  await metadataForm.getByLabel("Client name override").fill("Metadata client");
  await metadataForm
    .getByRole("button", { name: "Approve metadata client" })
    .click();
  await expect(page.getByText(/Approved metadata-document client/)).toBeVisible();
  await expect(page.getByText("Metadata client", { exact: true }).first()).toBeVisible();

  const renameForm = formFor(page, "Save name");
  await renameForm.getByLabel("App name").fill("Renamed App");
  await renameForm.getByRole("button", { name: "Save name" }).click();
  await expect(
    page.getByRole("heading", { name: "Renamed App" }),
  ).toBeVisible();

  const deleteForm = formFor(page, "Delete app permanently");
  await deleteForm.getByLabel(/Type/).fill(appId);
  await deleteForm
    .getByRole("button", { name: "Delete app permanently" })
    .click();
  await expect(page).toHaveURL(/\/teams\/team-a\/apps\?deleted=1/);
  await expect(page.getByText("App deleted")).toBeVisible();

  const otherTeam = await page.goto("/teams/team-b/apps");
  expect(otherTeam?.status()).toBe(404);

  const html = await page.content();
  expect(html).not.toContain(tenantCredentialA);
  for (const body of bodies) {
    expect(body).not.toContain(tenantCredentialA);
    expect(body).not.toContain("TENANT_ENCRYPTION_KEY");
  }
  expect(authHeaders).toEqual([]);
});

test("budget, contacts, verification, preferences and unsubscribe work through the public API", async ({
  page,
}) => {
  await completeMagicLink(page, "owner@example.test");
  await page.goto("/teams/team-a/budget");
  await expect(page.getByText("$12.50").first()).toBeVisible();
  await expect(page.getByText("$100.00").first()).toBeVisible();
  await expect(page.getByText("$50.00").first()).toBeVisible();
  await expect(page.getByText("inactive").first()).toBeVisible();

  const limitForm = formFor(page, "Save tenant limit");
  await limitForm.getByLabel("Limit in USD").fill("40");
  await limitForm.getByRole("button", { name: "Save tenant limit" }).click();
  await expect(page.getByText(/Set the tenant spend limit to \$40\./)).toBeVisible();
  await expect(page.getByText("$40.00").first()).toBeVisible();

  const alertsForm = formFor(page, "Save alert amounts");
  await alertsForm.getByLabel(/Alert amounts in USD/).fill("5, 20, 75");
  await alertsForm.getByRole("button", { name: "Save alert amounts" }).click();
  await expect(page.getByText(/Saved 3 budget alert amount/)).toBeVisible();
  await expect(page.getByText("$20", { exact: true }).first()).toBeVisible();
  await expect(page.getByText("$75", { exact: true }).first()).toBeVisible();

  await page.goto("/teams/team-a/contacts");
  await expect(page.getByText("No contacts yet.")).toBeVisible();
  const contactForm = formFor(page, "Add contact");
  await contactForm.getByLabel("Purpose").selectOption("billing");
  await contactForm
    .getByLabel("Email address")
    .fill("billing@example.test");
  await contactForm.getByRole("button", { name: "Add contact" }).click();
  await expect(page.getByText("billing@example.test")).toBeVisible();
  await expect(page.getByText("unverified", { exact: true }).first()).toBeVisible();

  const contactToken = await mockToken("billing@example.test", "contact");
  await page.goto(`/verify-email?token=${encodeURIComponent(contactToken)}`);
  await page.getByRole("button", { name: "Verify email" }).click();
  await expect(page.getByText("Contact email verified")).toBeVisible();

  await page.goto("/teams/team-a/contacts");
  const billingCard = page
    .locator("div.rounded-lg")
    .filter({ hasText: "billing@example.test" })
    .first();
  await expect(billingCard.getByText("verified", { exact: true })).toBeVisible();
  await billingCard.getByLabel("Budget alerts").uncheck();
  await billingCard.getByRole("button", { name: "Save preferences" }).click();
  await expect(page.getByText("Message preferences saved.")).toBeVisible();
  await page.reload();
  const reloadedCard = page
    .locator("div.rounded-lg")
    .filter({ hasText: "billing@example.test" })
    .first();
  await expect(reloadedCard.getByLabel("Budget alerts")).not.toBeChecked();

  const securityForm = formFor(page, "Add contact");
  await securityForm.getByLabel("Purpose").selectOption("security");
  await securityForm
    .getByLabel("Email address")
    .fill("security@example.test");
  await securityForm.getByRole("button", { name: "Add contact" }).click();
  const securityCard = page
    .locator("div.rounded-lg")
    .filter({ hasText: "security@example.test" })
    .first();
  await expect(securityCard).toBeVisible();
  await securityCard.getByRole("button", { name: "Resend verification" }).click();
  await expect(page.getByText(/Verification resend accepted/)).toBeVisible();
  await securityCard.getByRole("button", { name: "Delete contact" }).click();
  await expect(page.getByText("security@example.test")).toHaveCount(0);

  await page.goto("/unsubscribe?token=unsubscribe-token-placeholder");
  await page.getByRole("button", { name: "Unsubscribe" }).click();
  await expect(page.getByText(/has been unsubscribed/)).toBeVisible();
});

test("usage and cost reports support filters, limits, CSV export and dollars-off mode", async ({
  page,
}) => {
  await completeMagicLink(page, "owner@example.test");
  await page.goto("/teams/team-a/usage?app_id=app-sample");
  await expect(page.getByRole("cell", { name: "audio_seconds" })).toBeVisible();
  await expect(page.getByText("Current limits")).toBeVisible();
  await expect(page.getByText("Lower an app or user limit")).toBeVisible();

  const csv = await page.evaluate(async () => {
    const response = await fetch("/teams/team-a/usage/csv?view=usage");
    return {
      status: response.status,
      contentType: response.headers.get("content-type"),
      disposition: response.headers.get("content-disposition"),
      text: await response.text(),
    };
  });
  expect(csv.status).toBe(200);
  expect(csv.contentType).toContain("text/csv");
  expect(csv.disposition).toContain("attachment");
  expect(csv.text).toContain("adjustment_quantity");

  await page.getByRole("link", { name: "Costs", exact: true }).click();
  await expect(page).toHaveURL(/view=costs/);
  await expect(page.getByRole("cell", { name: "$3.25" })).toBeVisible();
  const costCsv = await page.evaluate(async () => {
    const response = await fetch("/teams/team-a/usage/csv?view=costs");
    return {
      status: response.status,
      contentType: response.headers.get("content-type"),
      text: await response.text(),
    };
  });
  expect(costCsv.status).toBe(200);
  expect(costCsv.contentType).toContain("text/csv");
  expect(costCsv.text).toContain("amount_usd");

  const limitForm = formFor(page, "Update limit");
  await limitForm.getByLabel("Limit value").fill("2");
  await limitForm.getByRole("button", { name: "Update limit" }).click();
  await expect(page.getByText("Updated concurrent_jobs limit.")).toBeVisible();

  await setMockDollarsEnabled(false);
  await page.goto("/teams/team-a/usage?view=costs");
  await expect(page.getByText("Dollar amounts are disabled")).toBeVisible();
  await expect(page.getByRole("link", { name: /Export costs CSV/ })).toHaveCount(0);

  await page.getByRole("link", { name: "Usage", exact: true }).click();
  await expect(page.getByRole("cell", { name: "audio_seconds" })).toBeVisible();
  await expect(
    page.getByText(/Dollar amounts are disabled on this deployment\./),
  ).toBeVisible();
});

test("roles gate app and billing actions in the panel UI", async ({ page }) => {
  await completeMagicLink(page, "billing@example.test");
  await page.goto("/teams/team-a/apps");
  await expect(page.getByText("Read-only app access")).toBeVisible();
  await expect(page.getByRole("button", { name: "Create app" })).toHaveCount(0);
  await page.goto("/teams/team-a/budget");
  await expect(page.getByRole("button", { name: "Save tenant limit" })).toBeVisible();
  await page.goto("/teams/team-a/contacts");
  await expect(page.getByRole("button", { name: "Add contact" })).toBeVisible();

  await page.context().clearCookies();
  await completeMagicLink(page, "developer@example.test");
  await page.goto("/teams/team-a/budget");
  await expect(page.getByText("Read-only budget access")).toBeVisible();
  await expect(page.getByRole("button", { name: "Save tenant limit" })).toHaveCount(0);
  await page.goto("/teams/team-a/apps");
  await expect(page.getByRole("button", { name: "Create app" })).toBeVisible();
});

test("quick start creates a new app and key, uploads a sample, and returns a first transcript", async ({
  page,
}) => {
  const bodies: string[] = [];
  const authHeaders: string[] = [];
  page.on("response", async (response) => {
    const contentType = response.headers()["content-type"] ?? "";
    if (
      contentType.includes("text/html") ||
      contentType.includes("application/json") ||
      contentType.includes("javascript")
    ) {
      const text = await response.text().catch(() => "");
      bodies.push(text);
    }
  });
  page.on("request", (request) => {
    const authorization = request.headers()["authorization"];
    if (authorization) authHeaders.push(authorization);
  });

  await completeMagicLink(page, "owner@example.test");
  await page.goto("/quick-start?team=team-a");
  await expect(
    page.getByText("From sign-up to a first transcript", { exact: true }),
  ).toBeVisible();
  const quickForm = formFor(page, "Create app and transcribe");
  await quickForm.getByLabel("New app name").fill("Quick Demo");
  await quickForm.getByLabel("Language").fill("en");
  await quickForm.getByLabel("Sample audio file").setInputFiles({
    name: "sample.wav",
    mimeType: "audio/wav",
    buffer: Buffer.from("RIFF-quick-start-sample"),
  });
  await quickForm.getByRole("button", { name: "Create app and transcribe" }).click();
  await expect(page.getByText("Transcript ready.")).toBeVisible({
    timeout: 30_000,
  });
  await expect(
    page.getByText(/Hello from the quick start sample\./),
  ).toBeVisible();
  await expect(page.getByTestId("once-secret")).toContainText("App API key");
  const secret =
    (await page.getByTestId("once-secret").locator("code").textContent()) ?? "";
  expect(secret.startsWith("sapk_")).toBe(true);
  await expect(page.getByText("Recording id")).toBeVisible();
  await page.reload();
  await expect(page.getByTestId("once-secret")).toHaveCount(0);
  expect(await page.content()).not.toContain(secret);

  await page.goto("/teams/team-a/apps");
  await expect(page.getByRole("link", { name: "Quick Demo" })).toBeVisible();

  const html = await page.content();
  expect(html).not.toContain(tenantCredentialA);
  for (const body of bodies) {
    expect(body).not.toContain(tenantCredentialA);
  }
  expect(authHeaders).toEqual([]);
});
