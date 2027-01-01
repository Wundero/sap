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

export async function setTenantLimitAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const rawLimit = formString(formData, "limitUsd");
  const reason = formString(formData, "reason");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    const limit = rawLimit === "" ? null : rawLimit;
    await client.spend.setLimit({
      limit_usd: limit,
      ...(reason ? { reason } : {}),
    });
    revalidatePath(`/teams/${teamId}/budget`);
    return {
      ok: true,
      message:
        limit === null
          ? "Removed the tenant spend limit."
          : `Set the tenant spend limit to $${limit}.`,
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function removeTenantLimitAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    await client.spend.removeLimit();
    revalidatePath(`/teams/${teamId}/budget`);
    return { ok: true, message: "Removed the tenant spend limit." };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function setBudgetAlertsAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const rawAmounts = formString(formData, "alertAmounts");
  const reason = formString(formData, "reason");
  const amounts = rawAmounts
    .split(/[,\s]+/)
    .map((value) => value.trim())
    .filter(Boolean);
  if (amounts.length === 0) {
    return { ok: false, message: "Enter at least one alert amount." };
  }
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    await client.spend.setAlerts({
      alert_amounts_usd: amounts,
      ...(reason ? { reason } : {}),
    });
    revalidatePath(`/teams/${teamId}/budget`);
    return {
      ok: true,
      message: `Saved ${amounts.length} budget alert amount(s).`,
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}
