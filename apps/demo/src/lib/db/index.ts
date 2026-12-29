import { drizzle, type PostgresJsDatabase } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "./schema";

export type Database = PostgresJsDatabase<typeof schema>;

let client: ReturnType<typeof postgres> | null = null;
let database: Database | null = null;

export function databaseUrl(): string {
  const url =
    process.env.DATABASE_URL ?? "postgres://demo:demo@localhost:55432/demo";
  return url;
}

export function getDb(): Database {
  if (database !== null) return database;
  client = postgres(databaseUrl(), { max: 5, onnotice: () => undefined });
  database = drizzle(client, { schema });
  return database;
}

export async function closeDb(): Promise<void> {
  if (client !== null) await client.end({ timeout: 5 });
  client = null;
  database = null;
}
