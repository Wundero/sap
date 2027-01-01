"use server";

import { revalidatePath } from "next/cache";
import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { requireSessionUser } from "@/lib/server/session";
import {
  formChecked,
  formString,
  panelErrorMessage,
  requireTeamSap,
} from "@/lib/server/panel-api";
import type { ActionResult } from "@/lib/types";

export async function createContactAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const purpose = formString(formData, "purpose");
  const address = formString(formData, "address");
  if (!["billing", "security", "general"].includes(purpose)) {
    return { ok: false, message: "Choose a contact purpose." };
  }
  if (!address) return { ok: false, message: "Enter an email address." };
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    await client.contacts.create({
      purpose: purpose as "billing" | "security" | "general",
      address,
    });
    revalidatePath(`/teams/${teamId}/contacts`);
    return {
      ok: true,
      message:
        "Contact added. A verification message was queued if email is configured.",
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function deleteContactAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const contactId = formString(formData, "contactId");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    await client.contacts.delete(contactId);
    revalidatePath(`/teams/${teamId}/contacts`);
    return { ok: true, message: "Contact deleted." };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function resendContactVerificationAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const contactId = formString(formData, "contactId");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    const accepted = await client.contacts.resendVerification(contactId);
    revalidatePath(`/teams/${teamId}/contacts`);
    return {
      ok: true,
      message: accepted.accepted
        ? "Verification resend accepted within the address limits."
        : "Verification resend was not accepted.",
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function updateContactPreferencesAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const contactId = formString(formData, "contactId");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_billing");
    await client.contacts.updatePreferences(contactId, {
      budget_alert: formChecked(formData, "budgetAlert"),
      credential_created: formChecked(formData, "credentialCreated"),
      credential_expiring: formChecked(formData, "credentialExpiring"),
    });
    revalidatePath(`/teams/${teamId}/contacts`);
    return { ok: true, message: "Message preferences saved." };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}
