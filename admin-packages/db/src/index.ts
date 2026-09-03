import { env } from "@sap-admin/env/server";
import { drizzle } from "drizzle-orm/node-postgres";
import { sql } from "drizzle-orm";

import * as schema from "./schema";

export function createDb() {
  return drizzle(env.DATABASE_URL, { schema });
}

export const db = createDb();

export async function ping() {
  await db.execute(sql`SELECT 1`);
}
