import { join } from "node:path";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import {
  createFirstOwner,
  invitePanelMember,
} from "../../src/lib/server/access";
import { closeDb, getDb } from "../../src/lib/server/db";

const url =
  process.env.ADMIN_DATABASE_URL ??
  "postgres://admin:admin@localhost:55434/admin";
const client = postgres(url, { max: 1, onnotice: () => undefined });
await migrate(drizzle(client), {
  migrationsFolder: join(import.meta.dir, "..", "..", "drizzle"),
});
await client.end({ timeout: 5 });

process.env.ADMIN_DATABASE_URL = url;
await getDb().execute(
  sql`TRUNCATE TABLE panel_invite, panel_member, session, account, verification, rate_limit, sso_provider, "user" CASCADE`,
);
const issuer = process.env.ADMIN_OIDC_ISSUER ?? "http://127.0.0.1:8091";
await createFirstOwner(getDb(), {
  issuer,
  subject: "owner-1",
  email: "owner@example.test",
});
await invitePanelMember(getDb(), {
  issuer: `${issuer}/saml`,
  subject: "owner-1",
  email: "owner@example.test",
  role: "owner",
});
for (const [subject, email, role] of [
  ["viewer-1", "viewer@example.test", "viewer"],
  ["billing-1", "billing@example.test", "billing"],
  ["operator-1", "operator@example.test", "operator"],
] as const) {
  await invitePanelMember(getDb(), {
    issuer,
    subject,
    email,
    role,
  });
}
await closeDb();
console.log("browser test database seeded");
