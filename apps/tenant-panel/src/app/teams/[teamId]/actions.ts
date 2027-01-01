"use server";

import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import { getDb } from "@/lib/server/db";
import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { requireSessionUser } from "@/lib/server/session";
import {
  createTeamInvite,
  removeTeamMember,
  updateTeamMemberRole,
} from "@/lib/server/teams";

function errorRedirect(teamId: string, error: unknown): never {
  const message = error instanceof Error ? error.message : "Action failed";
  redirect(
    `/teams/${encodeURIComponent(teamId)}?error=${encodeURIComponent(message)}`,
  );
}

export async function inviteTeamMemberAction(formData: FormData): Promise<void> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = String(formData.get("teamId") ?? "").trim();
  const email = String(formData.get("email") ?? "").trim();
  const role = String(formData.get("role") ?? "").trim();
  try {
    await createTeamInvite(getDb(), {
      teamId,
      actorUserId: user.id,
      email,
      role,
    });
  } catch (error) {
    errorRedirect(teamId, error);
  }
  revalidatePath(`/teams/${teamId}`);
  redirect(`/teams/${encodeURIComponent(teamId)}?invited=1`);
}

export async function removeTeamMemberAction(formData: FormData): Promise<void> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = String(formData.get("teamId") ?? "").trim();
  const memberId = String(formData.get("memberId") ?? "").trim();
  try {
    await removeTeamMember(getDb(), {
      teamId,
      actorUserId: user.id,
      memberId,
    });
  } catch (error) {
    errorRedirect(teamId, error);
  }
  revalidatePath(`/teams/${teamId}`);
  redirect(`/teams/${encodeURIComponent(teamId)}`);
}

export async function updateTeamMemberRoleAction(formData: FormData): Promise<void> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = String(formData.get("teamId") ?? "").trim();
  const memberId = String(formData.get("memberId") ?? "").trim();
  const role = String(formData.get("role") ?? "").trim();
  try {
    await updateTeamMemberRole(getDb(), {
      teamId,
      actorUserId: user.id,
      memberId,
      role,
    });
  } catch (error) {
    errorRedirect(teamId, error);
  }
  revalidatePath(`/teams/${teamId}`);
  redirect(`/teams/${encodeURIComponent(teamId)}`);
}
