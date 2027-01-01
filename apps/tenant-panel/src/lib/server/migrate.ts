import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";

const url =
  process.env.TENANT_DATABASE_URL ??
  "postgres://tenant:tenant@localhost:55435/tenant";
const client = postgres(url, { max: 1, onnotice: () => undefined });
try {
  await migrate(drizzle(client), {
    migrationsFolder: process.env.TENANT_MIGRATIONS_DIR ?? "drizzle",
  });
  console.log("tenant panel database migrations applied");
} finally {
  await client.end({ timeout: 5 });
}
