import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { join } from "node:path";
import { SapApiError } from "@sam-audio/server-sdk";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import { resetAuthForTests, getAuth } from "../../src/lib/server/auth";
import {
  decryptCredential,
  encryptCredential,
} from "../../src/lib/server/crypto";
import { closeDb, getDb } from "../../src/lib/server/db";
import { resolveSession } from "../../src/lib/server/session";
import {
  startSignup,
  verifySignupEmailToken,
} from "../../src/lib/server/signup";
import {
  acceptTeamInvite,
  createTeamInvite,
  findPendingInvite,
  getTeamMembership,
  LastOwnerError,
  listTeamMembers,
  listTeamsForUser,
  removeTeamMember,
  requireTeamMembership,
  TeamRoleError,
  updateTeamMemberRole,
} from "../../src/lib/server/teams";
import {
  pendingTeam,
  team,
  teamInvite,
  teamMember,
  user,
} from "../../src/lib/server/schema";
import { panelErrorMessage, requireTeamSap } from "../../src/lib/server/panel-api";
import { GET as sessionRoute } from "../../src/app/api/session/route";
import { POST as verifyEmailRoute } from "../../src/app/api/verify-email/route";
import { SIGNUP_INTENT_COOKIE } from "../../src/lib/server/cookies";

const databaseUrl =
  process.env.TENANT_TEST_DATABASE_URL ?? process.env.TEST_DATABASE_URL;
const describeDb = databaseUrl ? describe : describe.skip;

const baseUrl = "http://127.0.0.1:3002";
const sapBaseUrl = "http://sap.example.test";
const encryptionKey = "test-encryption-key-placeholder-at-least-32-chars";
const credentialValue = "tenant-credential-placeholder-value";

interface CapturedSapRequest {
  url: string;
  method: string;
  authorization: string | null;
  body: unknown;
}

const originalFetch = globalThis.fetch;

function setTestEnv(): void {
  process.env.TENANT_DATABASE_URL = databaseUrl!;
  process.env.TENANT_BASE_URL = baseUrl;
  process.env.TENANT_BETTER_AUTH_SECRET = "0123456789abcdef0123456789abcdef";
  process.env.TENANT_ENCRYPTION_KEY = encryptionKey;
  process.env.TENANT_COOKIE_SECURE = "false";
  process.env.SAP_BASE_URL = sapBaseUrl;
  delete process.env.TENANT_OIDC_ISSUER;
  delete process.env.TENANT_OIDC_CLIENT_ID;
}

function mockSap(
  handler: (request: CapturedSapRequest) => Response | Promise<Response>,
): { requests: CapturedSapRequest[]; restore: () => void } {
  const requests: CapturedSapRequest[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
    if (!url.startsWith(sapBaseUrl)) {
      return originalFetch(input, init);
    }
    const captured: CapturedSapRequest = {
      url,
      method: init?.method ?? "GET",
      authorization: new Headers(init?.headers).get("authorization"),
      body:
        typeof init?.body === "string" && init.body.startsWith("{")
          ? JSON.parse(init.body)
          : init?.body ?? null,
    };
    requests.push(captured);
    return handler(captured);
  }) as typeof fetch;
  return {
    requests,
    restore: () => {
      globalThis.fetch = originalFetch;
    },
  };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function cookieHeader(jar: Map<string, string>): string {
  return [...jar.entries()]
    .filter(([, value]) => value.length > 0)
    .map(([name, value]) => `${name}=${value}`)
    .join("; ");
}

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
    new Request(`${baseUrl}${path}`, { ...init, headers, redirect: "manual" }),
  );
  storeCookies(jar, response);
  return response;
}

async function seedUser(id: string, email: string, name: string) {
  const now = new Date();
  await getDb().insert(user).values({
    id,
    name,
    email,
    emailVerified: true,
    createdAt: now,
    updatedAt: now,
  });
}

async function seedTeam(
  id: string,
  name: string,
  tenantId: string,
  credential = credentialValue,
) {
  await getDb().insert(team).values({
    id,
    name,
    tenantId,
    credentialEncrypted: encryptCredential(credential, encryptionKey),
  });
}

async function seedMember(
  teamId: string,
  userId: string,
  role: "owner" | "developer" | "billing",
) {
  await getDb().insert(teamMember).values({ teamId, userId, role });
}

describeDb("tenant panel auth and team flows", () => {
  beforeAll(async () => {
    const migrationClient = postgres(databaseUrl!, {
      max: 1,
      onnotice: () => undefined,
    });
    await migrate(drizzle(migrationClient), {
      migrationsFolder: join(import.meta.dir, "..", "..", "drizzle"),
    });
    await migrationClient.end({ timeout: 5 });
  });

  beforeEach(async () => {
    setTestEnv();
    await resetAuthForTests();
    await getDb().execute(
      sql`TRUNCATE TABLE team_invite, team_member, pending_team, signup_intent, team, session, account, verification, rate_limit, "user" CASCADE`,
    );
  });

  afterAll(async () => {
    await resetAuthForTests();
    await closeDb();
    globalThis.fetch = originalFetch;
  });

  test("email sign-in sends a verification link through the restricted SAP endpoint and creates a server session", async () => {
    await seedUser("user-owner", "owner@example.test", "Owner");
    await seedTeam("team-1", "Acme", "tenant-1");
    await seedMember("team-1", "user-owner", "owner");

    let magicToken = "";
    const sap = mockSap((request) => {
      expect(request.url).toBe(`${sapBaseUrl}/v1/email/messages`);
      expect(request.method).toBe("POST");
      expect(request.authorization).toBe(`Bearer ${credentialValue}`);
      const body = request.body as {
        message_type: string;
        recipient: string;
        token: string;
      };
      expect(body.message_type).toBe("verify_email");
      expect(body.recipient).toBe("owner@example.test");
      expect(body.token.startsWith("ml_")).toBe(true);
      magicToken = body.token;
      return jsonResponse({ accepted: true, expires_in_seconds: null }, 202);
    });
    try {
      const jar = new Map<string, string>();
      const start = await authRequest(
        "/api/auth/sign-in/magic-link",
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Origin: baseUrl,
          },
          body: JSON.stringify({
            email: "Owner@Example.test",
            callbackURL: "/",
            errorCallbackURL: "/sign-in",
          }),
        },
        jar,
      );
      expect(start.status).toBe(200);
      expect(sap.requests).toHaveLength(1);
      expect(magicToken.startsWith("ml_")).toBe(true);

      const verify = await authRequest(
        `/api/auth/magic-link/verify?token=${encodeURIComponent(magicToken)}&callbackURL=%2F`,
        { method: "GET" },
        jar,
      );
      expect(verify.status).toBe(302);
      expect(verify.headers.get("location")).toBe(`${baseUrl}/`);
      expect(jar.has("better-auth.session_token")).toBe(true);

      const session = await resolveSession(
        new Headers({ Cookie: cookieHeader(jar) }),
      );
      expect(session?.email).toBe("owner@example.test");
      expect(session?.id).toBe("user-owner");
      expect(JSON.stringify(session)).not.toContain(credentialValue);

      const apiResponse = await sessionRoute(
        new Request(`${baseUrl}/api/session`, {
          headers: { Cookie: cookieHeader(jar) },
        }),
      );
      expect(apiResponse.status).toBe(200);
      const body = await apiResponse.text();
      expect(body).toContain('"status":"authenticated"');
      expect(body).toContain("tenant-1");
      expect(body).not.toContain(credentialValue);
      expect(body).not.toContain(encryptionKey);
      expect(body).not.toContain("Bearer");

      const beforeUnknown = sap.requests.length;
      const unknown = await authRequest(
        "/api/auth/sign-in/magic-link",
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Origin: baseUrl,
          },
          body: JSON.stringify({
            email: "nobody@example.test",
            callbackURL: "/",
          }),
        },
        new Map(),
      );
      expect(unknown.status).toBe(200);
      expect(sap.requests.length).toBe(beforeUnknown);
    } finally {
      sap.restore();
    }
  });

  test("sign-up verification stores the tenant credential encrypted and claims the team on first sign-in", async () => {
    const sap = mockSap((request) => {
      if (request.url === `${sapBaseUrl}/v1/signup`) {
        return jsonResponse({ accepted: true }, 202);
      }
      if (request.url === `${sapBaseUrl}/v1/email/verifications/confirm`) {
        return jsonResponse({
          verified: true,
          purpose: "signup",
          tenant_id: "tenant-new",
          contact_id: null,
          signup_status: "active",
          credential: {
            tenant_id: "tenant-new",
            id: "key-1",
            principal_id: "principal-1",
            key: "fresh-tenant-credential-placeholder",
            scopes: ["apps:manage", "messages:send"],
          },
        });
      }
      if (request.url === `${sapBaseUrl}/v1/email/messages`) {
        return jsonResponse({ accepted: true, expires_in_seconds: null }, 202);
      }
      throw new Error(`unexpected SAP request ${request.url}`);
    });
    try {
      const started = await startSignup({
        tenantName: "New Team",
        email: "New@Example.test",
        inviteToken: "invite-token-placeholder",
      });
      expect(started.email).toBe("new@example.test");

      const verified = await verifySignupEmailToken("signup-token-placeholder", {
        intentId: started.intentId,
      });
      expect(verified.kind).toBe("active");
      if (verified.kind !== "active") return;
      expect(verified.email).toBe("new@example.test");

      const staged = await getDb().select().from(pendingTeam);
      expect(staged).toHaveLength(1);
      expect(staged[0]!.email).toBe("new@example.test");
      expect(staged[0]!.name).toBe("New Team");
      expect(staged[0]!.credentialEncrypted).not.toContain(
        "fresh-tenant-credential-placeholder",
      );
      expect(
        decryptCredential(staged[0]!.credentialEncrypted, encryptionKey),
      ).toBe("fresh-tenant-credential-placeholder");

      const jar = new Map<string, string>();
      const start = await authRequest(
        "/api/auth/sign-in/magic-link",
        {
          method: "POST",
          headers: { "Content-Type": "application/json", Origin: baseUrl },
          body: JSON.stringify({
            email: "new@example.test",
            callbackURL: "/",
          }),
        },
        jar,
      );
      expect(start.status).toBe(200);
      const sent = sap.requests.find((r) => r.url === `${sapBaseUrl}/v1/email/messages`);
      expect(sent?.authorization).toBe(
        "Bearer fresh-tenant-credential-placeholder",
      );
      const token = (sent!.body as { token: string }).token;
      const verify = await authRequest(
        `/api/auth/magic-link/verify?token=${encodeURIComponent(token)}&callbackURL=%2F`,
        { method: "GET" },
        jar,
      );
      expect(verify.status).toBe(302);
      const session = await resolveSession(
        new Headers({ Cookie: cookieHeader(jar) }),
      );
      expect(session?.email).toBe("new@example.test");
      const teams = await listTeamsForUser(getDb(), session!.id);
      expect(teams).toHaveLength(1);
      expect(teams[0]!.teamName).toBe("New Team");
      expect(teams[0]!.tenantId).toBe("tenant-new");
      expect(teams[0]!.role).toBe("owner");
      expect(await getDb().select().from(pendingTeam)).toHaveLength(0);
    } finally {
      sap.restore();
    }
  });

  test("the verification route consumes the sap token, stages the credential and clears the intent cookie", async () => {
    const sap = mockSap((request) => {
      if (request.url === `${sapBaseUrl}/v1/email/verifications/confirm`) {
        return jsonResponse({
          verified: true,
          purpose: "signup",
          tenant_id: "tenant-route",
          contact_id: null,
          signup_status: "active",
          credential: {
            tenant_id: "tenant-route",
            id: "key-route",
            principal_id: "principal-route",
            key: "route-tenant-credential-placeholder",
            scopes: ["apps:manage", "messages:send"],
          },
        });
      }
      throw new Error(`unexpected SAP request ${request.url}`);
    });
    try {
      const started = await startSignup(
        { tenantName: "Route Team", email: "route@example.test" },
        { fetchImpl: async () => jsonResponse({ accepted: true }, 202) },
      );
      const form = new URLSearchParams({ token: "signup-token-route" });
      const response = await verifyEmailRoute(
        new Request(`${baseUrl}/api/verify-email`, {
          method: "POST",
          headers: {
            "Content-Type": "application/x-www-form-urlencoded",
            Origin: baseUrl,
            Cookie: `${SIGNUP_INTENT_COOKIE}=${started.intentId}`,
          },
          body: form.toString(),
        }),
      );
      expect(response.status).toBe(303);
      expect(response.headers.get("location")).toBe(
        `${baseUrl}/sign-in?verified=1&email=route%40example.test`,
      );
      expect(response.headers.get("set-cookie")).toContain(
        `${SIGNUP_INTENT_COOKIE}=;`,
      );
      const staged = await getDb().select().from(pendingTeam);
      expect(staged).toHaveLength(1);
      expect(staged[0]!.email).toBe("route@example.test");
      expect(staged[0]!.name).toBe("Route Team");
    } finally {
      sap.restore();
    }
  });

  test("approval-mode verification returns waiting state without storing a credential", async () => {
    const sap = mockSap((request) => {
      if (request.url === `${sapBaseUrl}/v1/email/verifications/confirm`) {
        return jsonResponse({
          verified: true,
          purpose: "signup",
          tenant_id: "tenant-pending",
          contact_id: null,
          signup_status: "pending",
        });
      }
      throw new Error(`unexpected SAP request ${request.url}`);
    });
    try {
      const result = await verifySignupEmailToken("pending-token-placeholder");
      expect(result).toEqual({ kind: "pending", tenantId: "tenant-pending" });
      expect(await getDb().select().from(pendingTeam)).toHaveLength(0);
    } finally {
      sap.restore();
    }
  });

  test("teams are isolated by membership and team mutations require owner role", async () => {
    await seedUser("user-a", "a@example.test", "A");
    await seedUser("user-b", "b@example.test", "B");
    await seedUser("user-c", "c@example.test", "C");
    await seedTeam("team-a", "Team A", "tenant-a", "credential-a-placeholder");
    await seedTeam("team-b", "Team B", "tenant-b", "credential-b-placeholder");
    await seedMember("team-a", "user-a", "owner");
    await seedMember("team-a", "user-c", "developer");
    await seedMember("team-b", "user-b", "owner");

    const teamsA = await listTeamsForUser(getDb(), "user-a");
    expect(teamsA.map((t) => t.teamId)).toEqual(["team-a"]);
    expect(await getTeamMembership(getDb(), "user-a", "team-b")).toBeNull();
    await expect(
      requireTeamMembership(getDb(), "user-a", "team-b"),
    ).rejects.toThrow("Team access denied");

    const sap = mockSap(() =>
      jsonResponse({ accepted: true, expires_in_seconds: null }, 202),
    );
    try {
      await expect(
        createTeamInvite(getDb(), {
          teamId: "team-a",
          actorUserId: "user-c",
          email: "invitee@example.test",
          role: "billing",
        }),
      ).rejects.toThrow(TeamRoleError);

      const invite = await createTeamInvite(getDb(), {
        teamId: "team-a",
        actorUserId: "user-a",
        email: "Invitee@Example.test",
        role: "developer",
      });
      expect(invite.email).toBe("invitee@example.test");
      const inviteMessage = sap.requests.find(
        (r) => r.url === `${sapBaseUrl}/v1/email/messages`,
      );
      expect(inviteMessage?.authorization).toBe("Bearer credential-a-placeholder");
      const messageBody = inviteMessage!.body as {
        message_type: string;
        recipient: string;
        token: string;
      };
      expect(messageBody.message_type).toBe("team_invite");
      expect(messageBody.recipient).toBe("invitee@example.test");
      expect(messageBody.token.startsWith("ti_")).toBe(true);

      const storedInvite = await getDb().select().from(teamInvite);
      expect(storedInvite[0]!.tokenHash).not.toContain(messageBody.token);
      const pending = await findPendingInvite(getDb(), messageBody.token);
      expect(pending?.teamId).toBe("team-a");
      expect(pending?.role).toBe("developer");

      await expect(
        acceptTeamInvite(getDb(), {
          token: messageBody.token,
          userId: "user-b",
          email: "b@example.test",
        }),
      ).rejects.toThrow("different email");

      const accepted = await acceptTeamInvite(getDb(), {
        token: messageBody.token,
        userId: "user-b",
        email: "invitee@example.test",
      });
      expect(accepted).toEqual({ teamId: "team-a", role: "developer" });
      // Seed a real user for user-b email to keep member listing joins valid.
      await getDb()
        .update(user)
        .set({ email: "invitee@example.test" })
        .where(sql`${user.id} = ${"user-b"}`);
      const members = await listTeamMembers(getDb(), "team-a");
      expect(members.find((m) => m.userId === "user-b")?.role).toBe("developer");

      await expect(
        removeTeamMember(getDb(), {
          teamId: "team-a",
          actorUserId: "user-b",
          memberId: members.find((m) => m.userId === "user-a")!.id,
        }),
      ).rejects.toThrow(TeamRoleError);
      await removeTeamMember(getDb(), {
        teamId: "team-a",
        actorUserId: "user-a",
        memberId: members.find((m) => m.userId === "user-b")!.id,
      });
      const remaining = await listTeamMembers(getDb(), "team-a");
      expect(remaining.map((m) => m.userId)).not.toContain("user-b");

      const ownerMember = remaining.find((m) => m.role === "owner")!;
      await expect(
        removeTeamMember(getDb(), {
          teamId: "team-a",
          actorUserId: "user-a",
          memberId: ownerMember.id,
        }),
      ).rejects.toThrow(LastOwnerError);
      await expect(
        updateTeamMemberRole(getDb(), {
          teamId: "team-a",
          actorUserId: "user-a",
          memberId: ownerMember.id,
          role: "developer",
        }),
      ).rejects.toThrow(LastOwnerError);

      const developerMember = remaining.find((m) => m.userId === "user-c")!;
      await updateTeamMemberRole(getDb(), {
        teamId: "team-a",
        actorUserId: "user-a",
        memberId: developerMember.id,
        role: "billing",
      });
      expect(await getTeamMembership(getDb(), "user-c", "team-a")).toMatchObject({
        role: "billing",
      });
    } finally {
      sap.restore();
    }
  });

  test("team API helper enforces roles before decrypting and calling SAP, and contact verification is recognised", async () => {
    await seedUser("user-owner", "owner@example.test", "Owner");
    await seedUser("user-developer", "developer@example.test", "Developer");
    await seedUser("user-billing", "billing@example.test", "Billing");
    await seedTeam("team-a", "Team A", "tenant-a", "credential-a-placeholder");
    await seedMember("team-a", "user-owner", "owner");
    await seedMember("team-a", "user-developer", "developer");
    await seedMember("team-a", "user-billing", "billing");

    const sap = mockSap((request) => {
      if (request.url.startsWith(`${sapBaseUrl}/v1/apps`)) {
        expect(request.authorization).toBe("Bearer credential-a-placeholder");
        return jsonResponse({ items: [], next_cursor: null });
      }
      if (request.url === `${sapBaseUrl}/v1/email/verifications/confirm`) {
        return jsonResponse({
          verified: true,
          purpose: "contact",
          tenant_id: "tenant-a",
          contact_id: "contact-1",
          signup_status: null,
          credential: null,
        });
      }
      throw new Error(`unexpected SAP request ${request.url}`);
    });
    try {
      const developer = await requireTeamSap("user-developer", "team-a", "manage_apps");
      expect(developer.membership.role).toBe("developer");
      await expect(
        requireTeamSap("user-developer", "team-a", "manage_billing"),
      ).rejects.toThrow();
      await expect(
        requireTeamSap("user-billing", "team-a", "manage_apps"),
      ).rejects.toThrow();
      const billing = await requireTeamSap("user-billing", "team-a", "manage_billing");
      expect(billing.membership.role).toBe("billing");
      await expect(
        requireTeamSap("user-owner", "team-b", "view"),
      ).rejects.toThrow("Team access denied");
      await developer.client.apps.list();
      await billing.client.apps.list();

      const contact = await verifySignupEmailToken("contact-token-placeholder");
      expect(contact).toEqual({ kind: "contact", contactId: "contact-1" });
      expect(
        panelErrorMessage(
          new SapApiError(403, "dollar_amounts_disabled", "disabled"),
        ),
      ).toContain("Dollar amounts are disabled");
    } finally {
      sap.restore();
    }
  });
});
