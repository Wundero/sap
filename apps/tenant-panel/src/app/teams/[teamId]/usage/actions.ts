"use server";

import { revalidatePath } from "next/cache";
import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { requireSessionUser } from "@/lib/server/session";
import {
  formString,
  panelErrorMessage,
  requireTeamSap,
} from "@/lib/server/panel-api";
import type { ActionResult } from "@/lib/types";

export async function updateAppLimitAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const dimension = formString(formData, "dimension");
  const userRef = formString(formData, "userRef");
  const limitRaw = formString(formData, "limitValue");
  if (!appId) return { ok: false, message: "Select an app first." };
  if (!dimension) return { ok: false, message: "Enter a quota dimension." };
  const limitValue = Number(limitRaw);
  if (!Number.isInteger(limitValue) || limitValue < -1) {
    return {
      ok: false,
      message: "Limit must be -1 for unlimited (when allowed) or an integer >= 0.",
    };
  }
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    await client.apps.updateLimit(appId, {
      dimension,
      limit_value: limitValue,
      user_ref: userRef || null,
    });
    revalidatePath(`/teams/${teamId}/usage`);
    return { ok: true, message: `Updated ${dimension} limit.` };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}
