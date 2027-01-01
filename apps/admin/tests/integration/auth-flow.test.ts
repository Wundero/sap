import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { join } from "node:path";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import { createFirstOwner, removePanelMember } from "../../src/lib/server/access";
import { getAuth, resetAuthForTests } from "../../src/lib/server/auth";
import { closeDb, getDb } from "../../src/lib/server/db";
import { createPanelAdminClient } from "../../src/lib/server/admin-client";
import { resolvePanelSession } from "../../src/lib/server/session";

const databaseUrl =
  process.env.ADMIN_TEST_DATABASE_URL ?? process.env.TEST_DATABASE_URL;
const describeDb = databaseUrl ? describe : describe.skip;

const adminBaseUrl = "http://127.0.0.1:3001";
const idpPort = 19000 + (process.pid % 1000);
const idpUrl = `http://127.0.0.1:${idpPort}`;
const credentials = {
  viewer: "viewer-secret-value",
  billing: "billing-secret-value",
  operator: "operator-secret-value",
  owner: "owner-secret-value",
};

function storeCookies(jar: Map<string, string>, response: Response): void {
  const setCookies = response.headers.getSetCookie?.() ?? [];
  for (const cookie of setCookies) {
    const [pair] = cookie.split(";");
    if (!pair) continue;
    const separator = pair.indexOf("=");
    const name = pair.slice(0, separator);
    const value = pair.slice(separator + 1);
    if (!value) jar.delete(name);
    else jar.set(name, value);
  }
}

function cookieHeader(jar: Map<string, string>): string {
  return [...jar.entries()]
    .filter(([, value]) => value.length > 0)
    .map(([name, value]) => `${name}=${value}`)
    .join("; ");
}

async function authRequest(
  path: string,
  init: RequestInit,
  jar: Map<string, string> = new Map(),
): Promise<Response> {
  const auth = await getAuth();
  const headers = new Headers(init.headers);
  const cookies = cookieHeader(jar);
  if (cookies) headers.set("Cookie", cookies);
  const response = await auth.handler(
    new Request(`${adminBaseUrl}${path}`, { ...init, headers, redirect: "manual" }),
  );
  storeCookies(jar, response);
  return response;
}

async function oidcSignIn(personaId: string): Promise<{
  jar: Map<string, string>;
  location: string | null;
}> {
  const jar = new Map<string, string>();
  const start = await authRequest(
    "/api/auth/sign-in/sso",
    {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: adminBaseUrl },
      body: JSON.stringify({
        providerId: "oidc",
        callbackURL: "/",
        errorCallbackURL: "/sign-in",
      }),
    },
    jar,
  );
  expect(start.status).toBe(200);
  const { url } = (await start.json()) as { url: string };
  const authorize = await fetch(url);
  expect(authorize.status).toBe(200);
  const html = await authorize.text();
  const requestId = /name="requestId" value="([^"]+)"/.exec(html)?.[1];
  expect(requestId).toBeTruthy();
  const decision = await fetch(`${idpUrl}/authorize/decision`, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ requestId: requestId!, personaId }),
    redirect: "manual",
  });
  expect(decision.status).toBe(302);
  const callbackUrl = new URL(decision.headers.get("location")!);
  expect(callbackUrl.origin).toBe(adminBaseUrl);
  const callback = await authRequest(
    `${callbackUrl.pathname}${callbackUrl.search}`,
    { method: "GET" },
    jar,
  );
  return { jar, location: callback.headers.get("location") };
}

async function samlSignIn(personaId: string): Promise<{
  jar: Map<string, string>;
  location: string | null;
}> {
  const jar = new Map<string, string>();
  const start = await authRequest(
    "/api/auth/sign-in/sso",
    {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: adminBaseUrl },
      body: JSON.stringify({
        providerId: "saml",
        callbackURL: "/",
        errorCallbackURL: "/sign-in",
      }),
    },
    jar,
  );
  expect(start.status).toBe(200);
  const { url } = (await start.json()) as { url: string };
  const idpPage = await fetch(url);
  expect(idpPage.status).toBe(200);
  const html = await idpPage.text();
  const requestId = /name="requestId" value="([^"]+)"/.exec(html)?.[1];
  expect(requestId).toBeTruthy();
  const decision = await fetch(`${idpUrl}/saml/sso/decision`, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ requestId: requestId!, personaId }),
    redirect: "manual",
  });
  const formHtml = await decision.text();
  const action = /action="([^"]+)"/.exec(formHtml)?.[1];
  const samlResponse = /name="SAMLResponse" value="([^"]+)"/.exec(formHtml)?.[1];
  const relayState = /name="RelayState" value="([^"]*)"/.exec(formHtml)?.[1];
  expect(action).toBeTruthy();
  expect(samlResponse).toBeTruthy();
  const actionUrl = new URL(action!);
  expect(actionUrl.origin).toBe(adminBaseUrl);
  const body = new URLSearchParams({ SAMLResponse: samlResponse! });
  if (relayState) body.set("RelayState", relayState);
  const acs = await authRequest(
    `${actionUrl.pathname}${actionUrl.search}`,
    {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: body.toString(),
    },
    jar,
  );
  expect(acs.status).toBe(302);
  return { jar, location: acs.headers.get("location") };
}

function setAuthEnv(allowedGroups: string): void {
  process.env.ADMIN_DATABASE_URL = databaseUrl!;
  process.env.ADMIN_BASE_URL = adminBaseUrl;
  process.env.ADMIN_BETTER_AUTH_SECRET = "0123456789abcdef0123456789abcdef";
  process.env.ADMIN_COOKIE_SECURE = "false";
  process.env.ADMIN_REQUIRE_MFA = "false";
  process.env.ADMIN_ALLOWED_GROUPS = allowedGroups;
  process.env.ADMIN_GROUP_CLAIM = "groups";
  process.env.ADMIN_OIDC_ISSUER = idpUrl;
  process.env.ADMIN_OIDC_CLIENT_ID = "sap-admin";
  process.env.ADMIN_OIDC_CLIENT_SECRET = "test-secret";
  process.env.ADMIN_OIDC_DISCOVERY_URL = `${idpUrl}/.well-known/openid-configuration`;
  process.env.ADMIN_SAML_METADATA_URL = `${idpUrl}/metadata`;
  process.env.ADMIN_SAML_SP_ENTITY_ID = `${adminBaseUrl}/saml/metadata`;
  process.env.ADMIN_SAML_ENTRY_POINT = `${idpUrl}/saml/sso`;
  delete process.env.ADMIN_SAML_METADATA_XML;
  delete process.env.ADMIN_SAML_IDP_ENTITY_ID;
  delete process.env.ADMIN_SAML_IDP_CERT;
  process.env.SAP_BASE_URL = "http://127.0.0.1:8080";
  process.env.SAP_ADMIN_CREDENTIAL_VIEWER = credentials.viewer;
  process.env.SAP_ADMIN_CREDENTIAL_BILLING = credentials.billing;
  process.env.SAP_ADMIN_CREDENTIAL_OPERATOR = credentials.operator;
  process.env.SAP_ADMIN_CREDENTIAL_OWNER = credentials.owner;
}

let idpProcess: ReturnType<typeof Bun.spawn> | null = null;

describeDb("admin panel sign-in flows", () => {
  beforeAll(async () => {
    process.env.ADMIN_DATABASE_URL = databaseUrl;
    const migrationClient = postgres(databaseUrl!, {
      max: 1,
      onnotice: () => undefined,
    });
    await migrate(drizzle(migrationClient), {
      migrationsFolder: join(import.meta.dir, "..", "..", "drizzle"),
    });
    await migrationClient.end({ timeout: 5 });

    idpProcess = Bun.spawn(["bun", "run", "server.ts"], {
      cwd: join(import.meta.dir, "..", "..", "..", "admin-test-idp"),
      env: {
        ...process.env,
        IDP_PORT: String(idpPort),
        IDP_PUBLIC_URL: idpUrl,
        IDP_INTERNAL_URL: idpUrl,
        ADMIN_BASE_URL: adminBaseUrl,
      },
      stdout: "ignore",
      stderr: "ignore",
    });
    for (let attempt = 0; attempt < 50; attempt += 1) {
      try {
        const response = await fetch(`${idpUrl}/health`);
        if (response.ok) return;
      } catch {
        // Wait for the test IdP to start.
      }
      await Bun.sleep(100);
    }
    throw new Error("test identity provider did not start");
  });

  beforeEach(async () => {
    await getDb().execute(
      sql`TRUNCATE TABLE panel_invite, panel_member, session, account, verification, rate_limit, sso_provider, "user" CASCADE`,
    );
    setAuthEnv("");
    await resetAuthForTests();
  });

  afterAll(async () => {
    idpProcess?.kill();
    await resetAuthForTests();
    await closeDb();
  });

  test("first-owner identity signs in with OIDC, unauthorized users are denied, and removal ends the session", async () => {
    await createFirstOwner(getDb(), {
      issuer: idpUrl,
      subject: "owner-1",
      email: "owner@example.test",
    });

    const owner = await oidcSignIn("owner-1");
    expect(owner.location).toBe("/");
    expect(owner.jar.has("better-auth.session_token")).toBe(true);
    const session = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(owner.jar) }),
    );
    expect(session.status).toBe("authorized");
    if (session.status === "authorized") {
      expect(session.role).toBe("owner");
      expect(session.subject).toBe("owner-1");
      expect(session.issuer).toBe(idpUrl);
      expect(session.scopes).toEqual(["full"]);
    }
    if (session.status === "authorized") {
      let captured: { headers?: Headers; url?: string } = {};
      const admin = createPanelAdminClient(session, {
        fetchImpl: async (input, init) => {
          captured = {
            url: input,
            headers: new Headers(init?.headers),
          };
          return new Response(
            JSON.stringify({ tenants: [], next_cursor: null }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        },
      });
      await admin.listTenants({ query: { limit: 5 } });
      expect(captured.url).toBe(
        "http://127.0.0.1:8080/v1/admin/tenants?limit=5",
      );
      expect(captured.headers?.get("authorization")).toBe(
        `Bearer ${credentials.owner}`,
      );
      expect(captured.headers?.get("x-sap-actor")).toBe("owner-1");
    }
    const serialized = JSON.stringify(session);
    for (const secret of Object.values(credentials)) {
      expect(serialized).not.toContain(secret);
    }
    expect(serialized).not.toContain("Authorization");

    const outsider = await oidcSignIn("outsider-1");
    expect(outsider.location).toContain("error=not_authorized");
    expect(outsider.jar.has("better-auth.session_token")).toBe(false);
    const outsiderSession = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(outsider.jar) }),
    );
    expect(outsiderSession.status).toBe("unauthenticated");

    const removed = await removePanelMember(getDb(), {
      email: "owner@example.test",
    });
    expect(removed.sessionsDeleted).toBeGreaterThan(0);
    const afterRemoval = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(owner.jar) }),
    );
    expect(afterRemoval.status).toBe("unauthenticated");

    const retry = await oidcSignIn("owner-1");
    expect(retry.location).toContain("error=access_revoked");
    expect(retry.jar.has("better-auth.session_token")).toBe(false);
  });

  test("SAML first owner works and both providers can sign in the same person", async () => {
    await createFirstOwner(getDb(), {
      issuer: `${idpUrl}/saml`,
      subject: "owner-1",
      email: "owner@example.test",
    });
    const saml = await samlSignIn("owner-1");
    expect(saml.location).toBe("/");
    expect(saml.jar.has("better-auth.session_token")).toBe(true);
    const samlSession = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(saml.jar) }),
    );
    expect(samlSession.status).toBe("authorized");
    if (samlSession.status === "authorized") {
      expect(samlSession.role).toBe("owner");
      expect(samlSession.issuer).toBe(`${idpUrl}/saml`);
    }

    const samlOutsider = await samlSignIn("outsider-1");
    expect(samlOutsider.location).toContain("error=not_authorized");
    expect(samlOutsider.jar.has("better-auth.session_token")).toBe(false);

    setAuthEnv("sap-admins:owner,sap-billing:billing,sap-ops:operator,sap-viewers:viewer");
    await resetAuthForTests();
    const oidc = await oidcSignIn("owner-1");
    expect(oidc.location).toBe("/");
    const linked = await samlSignIn("owner-1");
    expect(linked.location).toBe("/");
    const linkedSession = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(linked.jar) }),
    );
    expect(linkedSession.status).toBe("authorized");
    if (linkedSession.status === "authorized") {
      expect(linkedSession.role).toBe("owner");
    }
  });

  test("company groups map to panel roles and scopes", async () => {
    setAuthEnv("sap-admins:owner,sap-billing:billing,sap-ops:operator,sap-viewers:viewer");
    await resetAuthForTests();
    const expectations = [
      ["viewer-1", "viewer", ["read_only"]],
      ["billing-1", "billing", ["read_only", "billing"]],
      ["operator-1", "operator", ["read_only", "tenants", "settings"]],
      ["owner-1", "owner", ["full"]],
    ] as const;
    for (const [persona, role, scopes] of expectations) {
      const result = await oidcSignIn(persona);
      expect(result.location).toBe("/");
      const session = await resolvePanelSession(
        new Headers({ Cookie: cookieHeader(result.jar) }),
      );
      expect(session.status).toBe("authorized");
      if (session.status === "authorized") {
        expect(session.role).toBe(role);
        expect(session.scopes).toEqual(scopes);
      }
    }
  });

  test("MFA requirement rejects sign-ins without a second factor", async () => {
    setAuthEnv("sap-admins:owner");
    process.env.ADMIN_REQUIRE_MFA = "true";
    await resetAuthForTests();

    const rejected = await oidcSignIn("owner-1");
    expect(rejected.location).toContain("error=mfa_required");
    expect(rejected.jar.has("better-auth.session_token")).toBe(false);

    const accepted = await oidcSignIn("owner-mfa-1");
    expect(accepted.location).toBe("/");
    const session = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(accepted.jar) }),
    );
    expect(session.status).toBe("authorized");
    if (session.status === "authorized") {
      expect(session.member.mfaVerified).toBe(true);
    }
  });

  test("signed-in users whose access is revoked on the server are denied", async () => {
    await createFirstOwner(getDb(), {
      issuer: idpUrl,
      subject: "owner-1",
      email: "owner@example.test",
    });
    const owner = await oidcSignIn("owner-1");
    expect(owner.location).toBe("/");
    await getDb().execute(
      sql`UPDATE panel_member SET status = 'revoked' WHERE issuer = ${idpUrl} AND subject = 'owner-1'`,
    );
    const session = await resolvePanelSession(
      new Headers({ Cookie: cookieHeader(owner.jar) }),
    );
    expect(session.status).toBe("denied");
    if (session.status === "denied") expect(session.reason).toBe("access_revoked");
  });

  test("public sign-up and dynamic SSO provider registration are disabled", async () => {
    const signUp = await authRequest("/api/auth/sign-up/email", {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: adminBaseUrl },
      body: JSON.stringify({
        email: "new@example.test",
        password: "password1234",
        name: "New User",
      }),
    });
    expect(signUp.status).toBe(404);
    const register = await authRequest("/api/auth/sso/register", {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: adminBaseUrl },
      body: JSON.stringify({}),
    });
    expect(register.status).toBe(404);
  });

  test("recent-auth window is wired into Better Auth sessions", async () => {
    setAuthEnv("sap-admins:owner");
    process.env.ADMIN_RECENT_AUTH_SECONDS = "180";
    await resetAuthForTests();
    const auth = await getAuth();
    expect(auth.options.session?.freshAge).toBe(180);
  });

  test("sign-in endpoints are rate limited", async () => {
    const statuses: number[] = [];
    for (let attempt = 0; attempt < 11; attempt += 1) {
      const response = await authRequest("/api/auth/sign-in/sso", {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: adminBaseUrl },
        body: JSON.stringify({
          providerId: "oidc",
          callbackURL: "/",
          errorCallbackURL: "/sign-in",
        }),
      });
      statuses.push(response.status);
    }
    expect(statuses.slice(0, 10)).toEqual(Array(10).fill(200));
    expect(statuses[10]).toBe(429);
  });
});
