"use server";

import { redirect } from "next/navigation";
import { getDb } from "@/lib/server/db";
import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { requireSessionUser } from "@/lib/server/session";
import { acceptTeamInvite } from "@/lib/server/teams";

export async function acceptInviteAction(formData: FormData): Promise<void> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const token = String(formData.get("token") ?? "").trim();
  let teamId: string | null = null;
  try {
    const result = await acceptTeamInvite(getDb(), {
      token,
      userId: user.id,
      email: user.email,
      emailVerified: user.emailVerified,
    });
    teamId = result.teamId;
  } catch (error) {
    const message = error instanceof Error ? error.message : "Invite failed";
    redirect(
      `/team/invites?token=${encodeURIComponent(token)}&error=${encodeURIComponent(message)}`,
    );
  }
  redirect(`/teams/${encodeURIComponent(teamId)}`);
}
