import "server-only";

import { redirect } from "next/navigation";
import { getPanelSession, type AuthorizedPanelSession } from "./session";

/** Resolve the signed-in panel session for a page, redirecting to the existing shell. */
export async function requirePageSession(): Promise<AuthorizedPanelSession> {
  const state = await getPanelSession();
  if (state.status === "unauthenticated") redirect("/sign-in");
  if (state.status === "denied") redirect(`/denied?reason=${state.reason}`);
  return state;
}
