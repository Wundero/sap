"use server";

import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { formString, panelErrorMessage } from "@/lib/server/panel-api";
import { createUnassignedSapClient } from "@/lib/server/sap";
import type { ActionResult } from "@/lib/types";

export async function unsubscribeAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const token = formString(formData, "token");
  if (!token) return { ok: false, message: "This unsubscribe link is missing a token." };
  try {
    const client = createUnassignedSapClient();
    await client.email.unsubscribe(token);
    return {
      ok: true,
      message:
        "This address has been unsubscribed from that optional message type.",
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}
