import { drizzle, type PostgresJsDatabase } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "./schema";

export type TenantDatabase = PostgresJsDatabase<typeof schema>;

let client: ReturnType<typeof postgres> | null = null;
let database: TenantDatabase | null = null;
let databaseUrlUsed: string | null = null;

export function tenantDatabaseUrl(): string {
  return (
    process.env.TENANT_DATABASE_URL ??
    "postgres://tenant:tenant@localhost:55435/tenant"
  );
}

export function getDb(): TenantDatabase {
  const url = tenantDatabaseUrl();
  if (database !== null && databaseUrlUsed === url) return database;
  if (client !== null) void client.end({ timeout: 1 });
  client = postgres(url, { max: 5, onnotice: () => undefined });
  database = drizzle(client, { schema });
  databaseUrlUsed = url;
  return database;
}

export async function closeDb(): Promise<void> {
  if (client !== null) await client.end({ timeout: 5 });
  client = null;
  database = null;
  databaseUrlUsed = null;
}

export { schema };
