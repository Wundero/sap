import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";

const url =
  process.env.ADMIN_DATABASE_URL ??
  "postgres://admin:admin@localhost:55434/admin";
const client = postgres(url, { max: 1, onnotice: () => undefined });
try {
  await migrate(drizzle(client), {
    migrationsFolder: process.env.ADMIN_MIGRATIONS_DIR ?? "drizzle",
  });
  console.log("admin panel database migrations applied");
} finally {
  await client.end({ timeout: 5 });
}
