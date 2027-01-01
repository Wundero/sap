"use server";

import { redirect } from "next/navigation";
import type { components } from "@sam-audio/admin-sdk";
import {
  RESET_UNITS,
  canManageCredentials,
  canWriteSettings,
  canWriteTenants,
  parseSettingInput,
  type ActionState,
  type MutationAction,
  type SettingsValidation,
  type SettingInputKind,
} from "../../operations";
import { createPanelAdminClient } from "../admin-client";
import {
  ActionInputError,
  actionContext,
  actionError,
  boolField,
  listField,
  numberField,
  optionalTextField,
  redirectPathWithNotice,
  requireConfirmed,
  returnTo,
  revalidatePanel,
  textField,
  validationOf,
} from "../action-helpers";

function scopeList(formData: FormData): string[] {
  return formData
    .getAll("scopes")
    .filter((value): value is string => typeof value === "string")
    .map((value) => value.trim())
    .filter(Boolean);
}

export const updateSpendDefaultsAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/defaults");
  try {
    requireConfirmed(formData);
    const adminLimit = optionalTextField(formData, "admin_limit_usd", 64) ?? null;
    const tenantLimit = optionalTextField(formData, "tenant_limit_usd", 64) ?? null;
    const unit = textField(formData, "period_unit", { required: true, max: 16 });
    if (!(RESET_UNITS as readonly string[]).includes(unit)) {
      throw new ActionInputError("period_unit must be day, week, or month");
    }
    const length = numberField(formData, "period_length", {
      required: true,
      min: 1,
      max: 10_000,
    })!;
    const startDate = optionalTextField(formData, "period_start_date", 10);
    if (startDate && !/^\d{4}-\d{2}-\d{2}$/.test(startDate)) {
      throw new ActionInputError("period_start_date must be YYYY-MM-DD");
    }
    const alertAmounts = listField(formData, "alert_amounts_usd");
    const applyExisting = boolField(formData, "apply_to_existing");
    const reason = optionalTextField(formData, "reason", 512);
    await createPanelAdminClient(ctx.session).updateAdminSpendDefaults({
      body: {
        admin_limit_usd: adminLimit,
        tenant_limit_usd: tenantLimit,
        period_unit: unit as components["schemas"]["ResetUnit"],
        period_length: length,
        ...(startDate ? { period_start_date: startDate } : {}),
        alert_amounts_usd: alertAmounts,
        apply_to_existing: applyExisting,
        ...(reason ? { reason } : {}),
      },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(
    redirectPathWithNotice(
      back,
      "Updated spend defaults. New tenants inherit them; existing tenants are only updated when 'apply to existing' was checked.",
    ),
  );
};

export const clearEmailSuppressionAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/email");
  try {
    requireConfirmed(formData);
    const addressHash = textField(formData, "address_hash", { required: true, max: 256 });
    await createPanelAdminClient(ctx.session).clearAdminEmailSuppression({
      path: { address_hash: addressHash },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Cleared bounce/complaint suppression. Future enqueues to that hash are allowed."));
};

export const promoteModelAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/models");
  let message = "";
  try {
    requireConfirmed(formData);
    const modelId = textField(formData, "model_id", { required: true, max: 128 });
    const manifest = textField(formData, "manifest", { required: true, max: 262_144 });
    const result = await createPanelAdminClient(ctx.session).promoteAdminModel({
      path: { model_id: modelId },
      body: { manifest },
    });
    message = `Promoted ${result.model_id} to ${result.active_version} (${result.active_checksum}).${
      result.retired_version
        ? ` Retired ${result.retired_version} (${result.retired_checksum ?? "unknown checksum"}).`
        : ""
    }`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const rollbackModelAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/models");
  let message = "";
  try {
    requireConfirmed(formData);
    const modelId = textField(formData, "model_id", { required: true, max: 128 });
    const result = await createPanelAdminClient(ctx.session).rollbackAdminModel({
      path: { model_id: modelId },
    });
    message = `Rolled back ${result.model_id} to ${result.active_version} (${result.active_checksum}).${
      result.retired_version
        ? ` Retired ${result.retired_version} (${result.retired_checksum ?? "unknown checksum"}).`
        : ""
    }`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

function buildSettingsPatch(formData: FormData): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  for (const [name, raw] of formData.entries()) {
    if (!name.startsWith("setting:") || typeof raw !== "string") continue;
    const key = name.slice("setting:".length);
    const kindRaw = formData.get(`kind:${key}`);
    const kind: SettingInputKind =
      kindRaw === "boolean" ||
      kindRaw === "number" ||
      kindRaw === "string" ||
      kindRaw === "json"
        ? kindRaw
        : "json";
    try {
      patch[key] = parseSettingInput(kind, raw);
    } catch (error) {
      throw new ActionInputError(
        `Setting "${key}": ${error instanceof Error ? error.message : "invalid value"}`,
      );
    }
  }
  if (Object.keys(patch).length === 0) {
    throw new ActionInputError("No editable settings were submitted.");
  }
  return patch;
}

export const settingsAction: MutationAction = async (_prev, formData): Promise<ActionState> => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/settings");
  const intent = textField(formData, "intent", { max: 16 });
  let redirectNotice = "";
  try {
    const settings = buildSettingsPatch(formData);
    const reason = optionalTextField(formData, "reason", 512);
    if (intent === "preview") {
      const result = await createPanelAdminClient(ctx.session).previewSettings({
        body: { settings, ...(reason ? { reason } : {}) },
      });
      return {
        ok: true,
        validation: validationOf(result) as SettingsValidation | undefined,
        message: "Preview generated. Nothing has been saved yet.",
      };
    }
    if (intent !== "save") {
      throw new ActionInputError("Unknown settings action");
    }
    requireConfirmed(formData);
    if (!reason) throw new ActionInputError("A reason is required for settings changes");
    const expectedVersion = numberField(formData, "expected_version", {
      required: true,
      min: 0,
    })!;
    const saved = await createPanelAdminClient(ctx.session).saveSettings({
      body: {
        expected_version: expectedVersion,
        reason,
        settings,
      },
    });
    redirectNotice = `Saved settings version ${saved.version}.${
      saved.applied
        ? " Applied to nodes within the propagation bound (~10s)."
        : ` Apply pending: ${saved.apply_error ?? "node has not applied it yet"}.`
    }`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, redirectNotice));
};

export const restoreSettingsAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/settings");
  let message = "";
  try {
    requireConfirmed(formData);
    const version = numberField(formData, "version", { required: true, min: 1 })!;
    const expectedVersion = numberField(formData, "expected_version", {
      required: true,
      min: 0,
    })!;
    const reason = textField(formData, "reason", { required: true, max: 512 });
    const saved = await createPanelAdminClient(ctx.session).restoreSettings({
      path: { version },
      body: { expected_version: expectedVersion, reason },
    });
    message = `Restored version ${version} as new version ${saved.version}.${
      saved.applied
        ? " Applied to nodes within the propagation bound (~10s)."
        : ` Apply pending: ${saved.apply_error ?? "node has not applied it yet"}.`
    }`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const createAdminCredentialAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canManageCredentials);
  if (!ctx.ok) return ctx.state;
  try {
    requireConfirmed(formData);
    const scopes = scopeList(formData);
    if (scopes.length === 0) {
      throw new ActionInputError("Choose at least one admin scope");
    }
    if (scopes.includes("full") && scopes.length > 1) {
      throw new ActionInputError("full scope cannot be combined with other scopes");
    }
    const expiresAt = optionalTextField(formData, "expires_at", 64);
    const result = await createPanelAdminClient(ctx.session).createAdminCredential({
      body: {
        scopes,
        ...(expiresAt ? { expires_at: expiresAt } : {}),
      },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Created admin credential ${result.id} with scopes ${scopes.join(", ")}.`,
      secret: {
        label: "New admin credential secret (shown once)",
        value: result.key,
      },
    };
  } catch (error) {
    return actionError(error);
  }
};

export const updateAdminCredentialAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canManageCredentials);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/admin-access");
  try {
    requireConfirmed(formData);
    const keyId = textField(formData, "key_id", { required: true, max: 100 });
    const updateScopes = boolField(formData, "update_scopes");
    const scopes = updateScopes ? scopeList(formData) : undefined;
    if (scopes) {
      if (scopes.length === 0) throw new ActionInputError("Choose at least one admin scope");
      if (scopes.includes("full") && scopes.length > 1) {
        throw new ActionInputError("full scope cannot be combined with other scopes");
      }
    }
    const expiresAt = optionalTextField(formData, "expires_at", 64);
    if (!scopes && !expiresAt) {
      throw new ActionInputError("Provide updated scopes or an expiry");
    }
    await createPanelAdminClient(ctx.session).updateAdminCredential({
      path: { key_id: keyId },
      body: {
        ...(scopes ? { scopes } : {}),
        ...(expiresAt ? { expires_at: expiresAt } : {}),
      },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Updated admin credential scopes/expiry."));
};

export const revokeAdminCredentialAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canManageCredentials);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/admin-access");
  try {
    requireConfirmed(formData);
    const keyId = textField(formData, "key_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).revokeAdminCredential({
      path: { key_id: keyId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Revoked admin credential."));
};

export const rotateAdminCredentialAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canManageCredentials);
  if (!ctx.ok) return ctx.state;
  try {
    requireConfirmed(formData);
    const keyId = textField(formData, "key_id", { required: true, max: 100 });
    const overlap = numberField(formData, "overlap_seconds", {
      min: 0,
      max: 31_536_000,
      fallback: 3600,
    })!;
    const result = await createPanelAdminClient(ctx.session).rotateAdminCredential({
      path: { key_id: keyId },
      body: { overlap_seconds: overlap },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Rotated admin credential; new key ${result.id}. Previous key remains valid for ${overlap}s.`,
      secret: {
        label: "Replacement admin credential secret (shown once)",
        value: result.key,
      },
    };
  } catch (error) {
    return actionError(error);
  }
};
