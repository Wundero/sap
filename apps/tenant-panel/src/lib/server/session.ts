import "server-only";

import { headers } from "next/headers";
import { getAuth } from "./auth";
import { getDb } from "./db";
import { claimPendingTeamsForUser } from "./teams";

export interface SessionUser {
  id: string;
  email: string;
  name: string;
  session: { id: string; createdAt: Date; expiresAt: Date };
}

export async function resolveSession(
  requestHeaders: Headers,
): Promise<SessionUser | null> {
  const auth = await getAuth();
  const result = await auth.api.getSession({
    headers: requestHeaders,
    query: { disableCookieCache: true },
  });
  if (!result) return null;
  await claimPendingTeamsForUser(getDb(), result.user.id, result.user.email);
  return {
    id: result.user.id,
    email: result.user.email,
    name: result.user.name,
    session: {
      id: result.session.id,
      createdAt: new Date(result.session.createdAt),
      expiresAt: new Date(result.session.expiresAt),
    },
  };
}

export async function getSessionUser(): Promise<SessionUser | null> {
  return resolveSession(await headers());
}

export async function requireSessionUser(): Promise<SessionUser> {
  const user = await getSessionUser();
  if (!user) throw new Error("Sign in required");
  return user;
}
