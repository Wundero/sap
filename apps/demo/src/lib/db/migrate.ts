import { drizzle } from "drizzle-orm/postgres-js";
import { migrate } from "drizzle-orm/postgres-js/migrator";
import postgres from "postgres";
import { databaseUrl } from "./index";

const client = postgres(databaseUrl(), { max: 1, onnotice: () => undefined });
try {
  await migrate(drizzle(client), { migrationsFolder: "drizzle" });
  console.log("demo database migrations applied");
} finally {
  await client.end({ timeout: 5 });
}
