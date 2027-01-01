import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";
import { browserTestCredentials } from "../../playwright.config";

const adminDir = dirname(dirname(dirname(fileURLToPath(import.meta.url))));
const adminUrl = "http://127.0.0.1:3001";
const databaseUrl =
  process.env.ADMIN_TEST_DATABASE_URL ??
  process.env.TEST_DATABASE_URL ??
  "postgres://admin:admin@localhost:55434/admin";

async function signInWith(
  page: import("@playwright/test").Page,
  providerLabel: "Company sign-in (OIDC)" | "Company sign-in (SAML)",
  personaLabel: string,
) {
  await page.goto("/sign-in");
  await page.getByRole("button", { name: providerLabel }).click();
  await page.getByRole("button", { name: new RegExp(personaLabel) }).click();
}

test.describe.configure({ mode: "serial" });

test("unauthenticated root redirects to sign-in with OIDC and SAML available", async ({ page }) => {
  await page.goto("/");
  await expect(page).toHaveURL(/\/sign-in$/);
  await expect(page.getByRole("button", { name: "Company sign-in (OIDC)" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Company sign-in (SAML)" })).toBeVisible();
});

test("first owner signs in with OIDC and no admin credential reaches the browser", async ({ page }) => {
  const bodies: string[] = [];
  const authorizationHeaders: string[] = [];
  page.on("response", async (response) => {
    const contentType = response.headers()["content-type"] ?? "";
    if (
      contentType.includes("text/html") ||
      contentType.includes("javascript") ||
      contentType.includes("json")
    ) {
      const body = await response.text().catch(() => "");
      bodies.push(body);
    }
  });
  page.on("request", (request) => {
    const authorization = request.headers()["authorization"];
    if (authorization) authorizationHeaders.push(authorization);
    expect(request.headers()["x-sap-actor"]).toBeUndefined();
  });

  await signInWith(page, "Company sign-in (OIDC)", "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  await expect(page.getByText("owner-1")).toBeVisible();
  await expect(page.getByText("full", { exact: true })).toBeVisible();

  const session = await page.evaluate(async () => {
    const response = await fetch("/api/session");
    return { status: response.status, body: await response.text() };
  });
  expect(session.status).toBe(200);
  expect(session.body).toContain('"subject":"owner-1"');
  for (const secret of Object.values(browserTestCredentials)) {
    expect(session.body).not.toContain(secret);
  }
  expect(session.body).not.toContain("SAP_ADMIN_CREDENTIAL");
  expect(session.body).not.toContain("Authorization");

  const html = await page.content();
  for (const secret of Object.values(browserTestCredentials)) {
    expect(html).not.toContain(secret);
  }
  expect(html).not.toContain("SAP_ADMIN_CREDENTIAL");
  expect(authorizationHeaders).toEqual([]);
  const allBodies = bodies.join("\n");
  for (const secret of Object.values(browserTestCredentials)) {
    expect(allBodies).not.toContain(secret);
  }
  expect(allBodies).not.toContain("SAP_ADMIN_CREDENTIAL");
});

test("a signed-in outsider is denied access", async ({ page }) => {
  await signInWith(page, "Company sign-in (OIDC)", "Outsider Example");
  await expect(page).toHaveURL(/\/sign-in\?error=not_authorized/);
  await expect(page.getByText(/not invited or in an allowed company group/i)).toBeVisible();
  const session = await page.evaluate(async () => {
    const response = await fetch("/api/session");
    return response.status;
  });
  expect(session).toBe(401);
});

test("SAML sign-in works for an invited identity", async ({ page }) => {
  await signInWith(page, "Company sign-in (SAML)", "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);
  await expect(page.getByText("owner-1")).toBeVisible();
});

test("removing a member ends their browser session immediately", async ({ page }) => {
  await signInWith(page, "Company sign-in (OIDC)", "Owner Example");
  await expect(page).toHaveURL(`${adminUrl}/`);

  execFileSync(
    "bun",
    ["run", "src/cli/panel.ts", "remove", "--email", "owner@example.test"],
    {
      cwd: adminDir,
      env: {
        ...process.env,
        ADMIN_DATABASE_URL: databaseUrl,
      },
    },
  );

  await page.reload();
  await expect(page).toHaveURL(/\/sign-in$/);
  const session = await page.evaluate(async () => {
    const response = await fetch("/api/session");
    return response.status;
  });
  expect(session).toBe(401);
});
