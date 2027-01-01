import { join } from "node:path";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import { encryptCredential } from "../../src/lib/server/crypto";
import { closeDb, getDb } from "../../src/lib/server/db";
import {
  team,
  teamMember,
  user,
} from "../../src/lib/server/schema";

const url =
  process.env.TENANT_DATABASE_URL ??
  "postgres://tenant:tenant@localhost:55435/tenant";
const encryptionKey =
  process.env.TENANT_ENCRYPTION_KEY ??
  "test-encryption-key-placeholder-at-least-32-chars";

const client = postgres(url, { max: 1, onnotice: () => undefined });
await migrate(drizzle(client), {
  migrationsFolder: join(import.meta.dir, "..", "..", "drizzle"),
});
await client.end({ timeout: 5 });

process.env.TENANT_DATABASE_URL = url;
const db = getDb();
await db.execute(
  sql`TRUNCATE TABLE team_invite, team_member, pending_team, signup_intent, team, session, account, verification, rate_limit, "user" CASCADE`,
);

const now = new Date();
await db.insert(user).values([
  {
    id: "user-owner",
    name: "Owner Example",
    email: "owner@example.test",
    emailVerified: true,
    createdAt: now,
    updatedAt: now,
  },
  {
    id: "user-developer",
    name: "Developer Example",
    email: "developer@example.test",
    emailVerified: true,
    createdAt: now,
    updatedAt: now,
  },
  {
    id: "user-billing",
    name: "Billing Example",
    email: "billing@example.test",
    emailVerified: true,
    createdAt: now,
    updatedAt: now,
  },
  {
    id: "user-outsider",
    name: "Outsider Example",
    email: "outsider@example.test",
    emailVerified: true,
    createdAt: now,
    updatedAt: now,
  },
]);

await db.insert(team).values([
  {
    id: "team-a",
    name: "Team A",
    tenantId: "tenant-a",
    credentialEncrypted: encryptCredential(
      "tenant-credential-a-placeholder",
      encryptionKey,
    ),
  },
  {
    id: "team-b",
    name: "Team B",
    tenantId: "tenant-b",
    credentialEncrypted: encryptCredential(
      "tenant-credential-b-placeholder",
      encryptionKey,
    ),
  },
]);

await db.insert(teamMember).values([
  { teamId: "team-a", userId: "user-owner", role: "owner" },
  { teamId: "team-a", userId: "user-developer", role: "developer" },
  { teamId: "team-a", userId: "user-billing", role: "billing" },
  { teamId: "team-b", userId: "user-outsider", role: "owner" },
]);

await closeDb();
console.log("tenant panel browser test database seeded");
