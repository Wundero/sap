import { auth } from "@sap-admin/auth";
import { db } from "@sap-admin/db";
import type { FetchCreateContextFnOptions } from "@trpc/server/adapters/fetch";

/**
 * tRPC request context. Resolves the better-auth session from the request
 * headers and exposes the shared Postgres Drizzle instance.
 */
export async function createContext(opts: FetchCreateContextFnOptions) {
  const session = await auth.api.getSession({ headers: opts.req.headers });

  return {
    db,
    user: session?.user ?? null,
    session: session?.session ?? null,
  };
}

export type Context = Awaited<ReturnType<typeof createContext>>;
