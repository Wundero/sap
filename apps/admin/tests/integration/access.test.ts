import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { join } from "node:path";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import {
  authorizeSignIn,
  createFirstOwner,
  FirstOwnerAlreadyExistsError,
  invitePanelMember,
  removePanelMember,
} from "../../src/lib/server/access";
import { closeDb, getDb } from "../../src/lib/server/db";
import { panelMember, session as sessionTable, user as userTable } from "../../src/lib/server/schema";

const databaseUrl =
  process.env.ADMIN_TEST_DATABASE_URL ?? process.env.TEST_DATABASE_URL;
const describeDb = databaseUrl ? describe : describe.skip;

const groupRoles = {
  "sap-admins": "owner" as const,
  "sap-ops": "operator" as const,
};

describeDb("admin panel access store", () => {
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
  });

  beforeEach(async () => {
    await getDb().execute(
      sql`TRUNCATE TABLE panel_invite, panel_member, session, account, verification, rate_limit, sso_provider, "user" CASCADE`,
    );
  });

  afterAll(async () => {
    await closeDb();
  });

  test("first owner is created once and matched at sign-in by identity", async () => {
    const owner = await createFirstOwner(getDb(), {
      issuer: "https://idp.example",
      subject: "owner-1",
      email: "owner@example.test",
    });
    expect(owner.role).toBe("owner");
    expect(owner.source).toBe("first_owner");

    await expect(
      createFirstOwner(getDb(), {
        issuer: "https://idp.example",
        subject: "owner-2",
        email: "second@example.test",
      }),
    ).rejects.toThrow(FirstOwnerAlreadyExistsError);

    const decision = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "owner-1",
      email: "owner@example.test",
      groups: [],
      mfa: false,
      requireMfa: false,
      groupRoles: {},
    });
    expect(decision.allowed).toBe(true);
    if (decision.allowed) expect(decision.role).toBe("owner");
  });

  test("denies a signed-in outsider and allows invites and company groups", async () => {
    const denied = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "outsider-1",
      email: "outsider@example.test",
      groups: ["contractors"],
      mfa: false,
      requireMfa: false,
      groupRoles,
    });
    expect(denied).toEqual({ allowed: false, code: "not_authorized" });

    await invitePanelMember(getDb(), {
      email: "invitee@example.test",
      role: "billing",
    });
    const invited = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "invitee-1",
      email: "Invitee@Example.test",
      groups: [],
      mfa: false,
      requireMfa: false,
      groupRoles,
    });
    expect(invited.allowed).toBe(true);
    if (invited.allowed) {
      expect(invited.role).toBe("billing");
      expect(invited.member.source).toBe("invite");
    }

    const grouped = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "operator-1",
      email: "operator@example.test",
      groups: ["sap-ops"],
      mfa: false,
      requireMfa: false,
      groupRoles,
    });
    expect(grouped.allowed).toBe(true);
    if (grouped.allowed) expect(grouped.role).toBe("operator");
  });

  test("requires second-factor claims when the deployment requires MFA", async () => {
    const denied = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "owner-1",
      email: "owner@example.test",
      groups: ["sap-admins"],
      mfa: false,
      requireMfa: true,
      groupRoles,
    });
    expect(denied).toEqual({ allowed: false, code: "mfa_required" });

    const allowed = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "owner-1",
      email: "owner@example.test",
      groups: ["sap-admins"],
      mfa: true,
      requireMfa: true,
      groupRoles,
    });
    expect(allowed.allowed).toBe(true);
    if (allowed.allowed) {
      expect(allowed.member.mfaVerified).toBe(true);
      expect(allowed.member.mfaVerifiedAt).not.toBeNull();
    }
  });

  test("removing a member revokes access and ends their sessions immediately", async () => {
    await getDb().insert(userTable).values({
      id: "user-1",
      name: "Owner",
      email: "owner@example.test",
      emailVerified: true,
      createdAt: new Date(),
      updatedAt: new Date(),
    });
    await getDb().insert(panelMember).values({
      issuer: "https://idp.example",
      subject: "owner-1",
      email: "owner@example.test",
      userId: "user-1",
      role: "owner",
      source: "group",
      status: "active",
      groups: ["sap-admins"],
    });
    await getDb().insert(sessionTable).values({
      id: "session-1",
      userId: "user-1",
      token: "token-1",
      expiresAt: new Date(Date.now() + 60_000),
      createdAt: new Date(),
      updatedAt: new Date(),
    });

    const result = await removePanelMember(getDb(), {
      email: "owner@example.test",
    });
    expect(result.membersRevoked).toBe(1);
    expect(result.sessionsDeleted).toBe(1);

    const remaining = await getDb().select().from(sessionTable);
    expect(remaining).toHaveLength(0);

    const denied = await authorizeSignIn(getDb(), {
      issuer: "https://idp.example",
      subject: "owner-1",
      email: "owner@example.test",
      groups: ["sap-admins"],
      mfa: false,
      requireMfa: false,
      groupRoles,
    });
    expect(denied).toEqual({ allowed: false, code: "access_revoked" });

    const sameEmailDifferentIdentity = await authorizeSignIn(getDb(), {
      issuer: "https://other-idp.example",
      subject: "owner-1",
      email: "owner@example.test",
      groups: ["sap-admins"],
      mfa: false,
      requireMfa: false,
      groupRoles,
    });
    expect(sameEmailDifferentIdentity).toEqual({
      allowed: false,
      code: "access_revoked",
    });
  });
});
