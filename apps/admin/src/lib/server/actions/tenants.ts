"use server";

import type { components } from "@sam-audio/admin-sdk";
import { redirect } from "next/navigation";
import {
  APP_SCOPES,
  COMPLIANCE_LEVELS,
  OAUTH_CLIENT_TYPES,
  QUOTA_DIMENSIONS,
  RESET_UNITS,
  SPEND_RESET_PERIODS,
  canWriteSettings,
  canWriteTenants,
  isTenantState,
  withMessage,
  type MutationAction,
} from "../../operations";
import { createPanelAdminClient } from "../admin-client";
import {
  ActionInputError,
  actionContext,
  actionError,
  boolField,
  keyValuesField,
  listField,
  numberField,
  optionalTextField,
  redirectPathWithNotice,
  requireConfirmed,
  returnTo,
  revalidatePanel,
  textField,
} from "../action-helpers";
function parseJsonArray(raw: string): unknown[] | undefined {
  if (!raw) return undefined;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new ActionInputError("JWKs must be a JSON array");
  }
  if (!Array.isArray(parsed)) {
    throw new ActionInputError("JWKs must be a JSON array");
  }
  return parsed;
}

function parseJwkObject(raw: string): components["schemas"]["OAuthJwkInput"] | undefined {
  if (!raw) return undefined;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new ActionInputError("JWK must be a JSON object");
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new ActionInputError("JWK must be a JSON object");
  }
  return parsed as components["schemas"]["OAuthJwkInput"];
}

export const createTenantAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  let createdId = "";
  let createdState = "";
  try {
    const name = textField(formData, "name", { required: true, max: 200 });
    const stateRaw = textField(formData, "state", { max: 32 });
    if (stateRaw && (!isTenantState(stateRaw) || stateRaw === "deleting")) {
      throw new ActionInputError("Invalid tenant state");
    }
    const result = await createPanelAdminClient(ctx.session).createTenant({
      body: {
        name,
        ...(stateRaw ? { state: stateRaw as components["schemas"]["TenantState"] } : {}),
      },
    });
    createdId = result.id;
    createdState = result.state;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(
    withMessage(
      `/tenants/${createdId}`,
      "notice",
      `Created tenant ${createdId} (${createdState}). New tenants inherit current spend and quota defaults.`,
    ),
  );
};

export const createTenantInviteAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  try {
    const email = textField(formData, "email", { required: true, max: 320 });
    const expires = numberField(formData, "expires_in_seconds", {
      min: 60,
      max: 7_776_000,
    });
    const spendLimit = optionalTextField(formData, "spend_limit_usd", 64);
    const markup = numberField(formData, "markup_bps", { min: 0, max: 100_000 });
    const compliance = optionalTextField(formData, "compliance_level", 32);
    if (
      compliance &&
      !(COMPLIANCE_LEVELS as readonly string[]).includes(compliance)
    ) {
      throw new ActionInputError("Invalid compliance level");
    }
    const limits = keyValuesField(formData, "limits");
    const result = await createPanelAdminClient(ctx.session).createTenantInvite({
      body: {
        email,
        ...(expires !== undefined ? { expires_in_seconds: expires } : {}),
        ...(spendLimit ? { spend_limit_usd: spendLimit } : {}),
        ...(markup !== undefined ? { markup_bps: markup } : {}),
        ...(compliance ? { compliance_level: compliance } : {}),
        ...(Object.keys(limits).length > 0 ? { limits } : {}),
      },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Created invite ${result.invite.id}; expires ${result.invite.expires_at}.`,
      secret: { label: "Tenant invite token (shown once)", value: result.token },
    };
  } catch (error) {
    return actionError(error);
  }
};

export const revokeTenantInviteAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const inviteId = textField(formData, "invite_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).revokeTenantInvite({
      path: { invite_id: inviteId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Revoked tenant invite."));
};

export const updateTenantNameAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 200 });
    await createPanelAdminClient(ctx.session).updateTenant({
      path: { tenant_id: tenantId },
      body: { name },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Updated tenant name."));
};

export const approveTenantAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).approveTenantSignup({
      path: { tenant_id: tenantId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(
    redirectPathWithNotice(
      back,
      "Approved sign-up. The tenant is active and receives the approval notice.",
    ),
  );
};

export const rejectTenantAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).rejectTenantSignup({
      path: { tenant_id: tenantId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Rejected sign-up and sent the rejection notice."));
};

export const suspendTenantAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).suspendTenant({
      path: { tenant_id: tenantId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(
    redirectPathWithNotice(
      back,
      "Suspended tenant. Live sessions close, authentication and new work are blocked.",
    ),
  );
};

export const activateTenantAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).activateTenant({
      path: { tenant_id: tenantId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Activated tenant."));
};

export const deleteTenantAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).deleteTenant({
      path: { tenant_id: tenantId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Tenant deletion started; apps, credentials and content are removed."));
};

export const saveTenantSettingsAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const limits = keyValuesField(formData, "limits");
    const retention = keyValuesField(formData, "retention");
    for (const [key, value] of Object.entries(limits)) {
      if (value < -1) throw new ActionInputError(`Limit for "${key}" must be -1 or greater`);
    }
    for (const [key, value] of Object.entries(retention)) {
      if (value < 0) throw new ActionInputError(`Retention for "${key}" must not be negative`);
    }
    const allowedModels = listField(formData, "allowed_models");
    const spendPeriod = optionalTextField(formData, "spend_reset_period", 32);
    if (spendPeriod && !(SPEND_RESET_PERIODS as readonly string[]).includes(spendPeriod)) {
      throw new ActionInputError("Invalid spend reset period");
    }
    const markup = numberField(formData, "markup_bps", { min: 0, max: 100_000 });
    const compliance = optionalTextField(formData, "compliance_level", 32);
    if (compliance && !(COMPLIANCE_LEVELS as readonly string[]).includes(compliance)) {
      throw new ActionInputError("Invalid compliance level");
    }
    const reason = optionalTextField(formData, "reason", 512);
    await createPanelAdminClient(ctx.session).putTenantSettings({
      path: { tenant_id: tenantId },
      body: {
        limits,
        retention,
        allowed_models: allowedModels,
        ...(spendPeriod ? { spend_reset_period: spendPeriod } : {}),
        ...(markup !== undefined ? { markup_bps: markup } : {}),
        ...(compliance ? { compliance_level: compliance } : {}),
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
      "Saved tenant overrides. Loosening compliance requires owner permission and a reason.",
    ),
  );
};

export const deleteTenantSettingsAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).deleteTenantSettings({
      path: { tenant_id: tenantId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Deleted tenant overrides; tenant reverts to deployment defaults."));
};

export const setTenantSpendLimitAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const limit = optionalTextField(formData, "limit_usd", 64) ?? null;
    const reason = optionalTextField(formData, "reason", 512);
    await createPanelAdminClient(ctx.session).setAdminSpendLimit({
      path: { tenant_id: tenantId },
      body: { limit_usd: limit, ...(reason ? { reason } : {}) },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Updated admin spend maximum. It applies immediately to new work; accepted work finishes."));
};

export const setTenantSpendPeriodAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const unit = textField(formData, "unit", { required: true, max: 16 });
    if (!(RESET_UNITS as readonly string[]).includes(unit)) {
      throw new ActionInputError("Reset unit must be day, week, or month");
    }
    const length = numberField(formData, "length", { required: true, min: 1, max: 10_000 })!;
    const startDate = optionalTextField(formData, "start_date", 10);
    if (startDate && !/^\d{4}-\d{2}-\d{2}$/.test(startDate)) {
      throw new ActionInputError("start_date must be YYYY-MM-DD");
    }
    const startNow = boolField(formData, "start_new_period_now");
    const reason = optionalTextField(formData, "reason", 512);
    await createPanelAdminClient(ctx.session).setAdminSpendPeriod({
      path: { tenant_id: tenantId },
      body: {
        unit: unit as components["schemas"]["ResetUnit"],
        length,
        ...(startDate ? { start_date: startDate } : {}),
        start_new_period_now: startNow,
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
      "Updated spend reset period. It applies at the next reset unless a new period was started now.",
    ),
  );
};

export const setTenantBudgetAlertsAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const amounts = listField(formData, "alert_amounts_usd");
    if (amounts.length === 0) throw new ActionInputError("Enter at least one alert amount");
    const reason = optionalTextField(formData, "reason", 512);
    await createPanelAdminClient(ctx.session).setAdminBudgetAlerts({
      path: { tenant_id: tenantId },
      body: { alert_amounts_usd: amounts, ...(reason ? { reason } : {}) },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Updated budget alert amounts."));
};

export const createTenantKeyAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  try {
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const scopes = listField(formData, "scopes");
    const expiresAt = optionalTextField(formData, "expires_at", 64);
    const result = await createPanelAdminClient(ctx.session).createTenantKey({
      path: { tenant_id: tenantId },
      body: {
        role: "tenant_admin",
        scopes,
        ...(expiresAt ? { expires_at: expiresAt } : {}),
      },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Created tenant key ${result.id}.`,
      secret: { label: "Tenant API key (shown once)", value: result.key },
    };
  } catch (error) {
    return actionError(error);
  }
};

export const createAppKeyAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  try {
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const role = textField(formData, "role", { required: true, max: 16 });
    if (role !== "member" && role !== "viewer") {
      throw new ActionInputError("App key role must be member or viewer");
    }
    const scopes = listField(formData, "scopes");
    if (role === "viewer" && scopes.length > 0) {
      throw new ActionInputError("Viewer keys do not take scopes");
    }
    const expiresAt = optionalTextField(formData, "expires_at", 64);
    const result = await createPanelAdminClient(ctx.session).createAppKey({
      path: { app_id: appId },
      body: {
        role,
        scopes,
        ...(expiresAt ? { expires_at: expiresAt } : {}),
      },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Created app key ${result.id}.`,
      secret: { label: "App API key (shown once)", value: result.key },
    };
  } catch (error) {
    return actionError(error);
  }
};

export const rotateKeyAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  try {
    requireConfirmed(formData);
    const keyId = textField(formData, "key_id", { required: true, max: 100 });
    const overlap = numberField(formData, "overlap_seconds", {
      min: 0,
      max: 31_536_000,
      fallback: 3600,
    })!;
    const result = await createPanelAdminClient(ctx.session).rotateKey({
      path: { key_id: keyId },
      body: { overlap_seconds: overlap },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Rotated key ${result.id}; the previous key stays valid for ${overlap}s.`,
      secret: { label: "Replacement API key (shown once)", value: result.key },
    };
  } catch (error) {
    return actionError(error);
  }
};

export const revokeKeyAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const keyId = textField(formData, "key_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).revokeKey({
      path: { key_id: keyId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Revoked API key and closed bound recording credentials."));
};

export const createTenantAppAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  let message = "";
  try {
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 200 });
    const result = await createPanelAdminClient(ctx.session).createApp({
      body: { tenant_id: tenantId, name },
    });
    message = `Created app ${result.id} (principal ${result.principal_id}). Names are never shown.`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const updateAppNameAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 200 });
    await createPanelAdminClient(ctx.session).updateApp({
      path: { app_id: appId },
      body: { name },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Renamed app; app names are never displayed in the panel."));
};

export const deleteAppAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).deleteApp({
      path: { app_id: appId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Deleted empty app and its credentials."));
};

export const createOAuthClientAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  try {
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 200 });
    const clientType = textField(formData, "client_type", { required: true, max: 32 });
    if (!(OAUTH_CLIENT_TYPES as readonly string[]).includes(clientType)) {
      throw new ActionInputError("Invalid OAuth client type");
    }
    const allowedScopes = listField(formData, "allowed_scopes");
    const allowedAlgorithms = listField(formData, "allowed_algorithms");
    const jwks = parseJsonArray(textField(formData, "jwks", { max: 16_384 }));
    const jwksUrl = optionalTextField(formData, "jwks_url", 1024);
    const workloadIssuer = optionalTextField(formData, "workload_issuer", 1024);
    const workloadAudience = optionalTextField(formData, "workload_audience", 1024);
    const patterns = listField(formData, "workload_subject_patterns");
    const awsRoleArn = optionalTextField(formData, "aws_role_arn", 2048);
    const result = await createPanelAdminClient(ctx.session).createOAuthClient({
      body: {
        app_id: appId,
        name,
        client_type: clientType as components["schemas"]["OAuthClientKind"],
        allowed_scopes: allowedScopes.filter((scope) =>
          (APP_SCOPES as readonly string[]).includes(scope),
        ),
        allowed_algorithms: allowedAlgorithms,
        ...(jwks ? { jwks: jwks as components["schemas"]["OAuthJwkInput"][] } : {}),
        ...(jwksUrl ? { jwks_url: jwksUrl } : {}),
        ...(workloadIssuer ? { workload_issuer: workloadIssuer } : {}),
        ...(workloadAudience ? { workload_audience: workloadAudience } : {}),
        ...(patterns.length > 0 ? { workload_subject_patterns: patterns } : {}),
        ...(awsRoleArn ? { aws_role_arn: awsRoleArn } : {}),
      },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Created OAuth client ${result.client.id} for app ${result.client.app_id}.`,
      ...(result.secret
        ? { secret: { label: "OAuth client secret (shown once)", value: result.secret } }
        : {}),
    };
  } catch (error) {
    return actionError(error);
  }
};

export const rotateOAuthClientAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  try {
    requireConfirmed(formData);
    const clientId = textField(formData, "client_id", { required: true, max: 100 });
    const overlap = numberField(formData, "overlap_seconds", {
      min: 0,
      max: 31_536_000,
      fallback: 3600,
    })!;
    const jwk = parseJwkObject(textField(formData, "jwk", { max: 16_384 }));
    const result = await createPanelAdminClient(ctx.session).rotateOAuthClient({
      path: { client_id: clientId },
      body: { overlap_seconds: overlap, ...(jwk ? { jwk } : {}) },
    });
    revalidatePanel();
    return {
      ok: true,
      message: `Rotated OAuth client ${result.client.id}; overlap ${overlap}s.`,
      ...(result.secret
        ? { secret: { label: "Replacement OAuth client secret (shown once)", value: result.secret } }
        : {}),
    };
  } catch (error) {
    return actionError(error);
  }
};

export const revokeOAuthClientAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const clientId = textField(formData, "client_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).revokeOAuthClient({
      path: { client_id: clientId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Revoked OAuth client."));
};

export const setQuotaAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  let message = "";
  try {
    const tenantId = textField(formData, "tenant_id", { required: true, max: 100 });
    const appId = optionalTextField(formData, "app_id", 100);
    const dimension = textField(formData, "dimension", { required: true, max: 64 });
    if (!(QUOTA_DIMENSIONS as readonly string[]).includes(dimension)) {
      throw new ActionInputError("Unknown quota dimension");
    }
    const limitValue = numberField(formData, "limit_value", { required: true, min: -1 })!;
    const result = await createPanelAdminClient(ctx.session).setQuota({
      body: {
        tenant_id: tenantId,
        ...(appId ? { app_id: appId } : {}),
        dimension,
        limit_value: limitValue,
      },
    });
    message = `Saved quota policy ${result.id}.`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const updateQuotaAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    const policyId = textField(formData, "policy_id", { required: true, max: 100 });
    const limitValue = numberField(formData, "limit_value", { required: true, min: -1 })!;
    await createPanelAdminClient(ctx.session).updateQuota({
      path: { policy_id: policyId },
      body: { limit_value: limitValue },
    });
    revalidatePanel();
    redirect(redirectPathWithNotice(back, "Updated quota policy."));
  } catch (error) {
    return actionError(error);
  }
};

export const deleteQuotaAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteTenants);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const policyId = textField(formData, "policy_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).deleteQuota({
      path: { policy_id: policyId },
    });
    revalidatePanel();
    redirect(redirectPathWithNotice(back, "Deleted quota policy."));
  } catch (error) {
    return actionError(error);
  }
};

export const allowDestinationAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  let message = "";
  try {
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 128 });
    await createPanelAdminClient(ctx.session).allowDestination({
      path: { app_id: appId },
      body: { name },
    });
    message = `Allowed storage destination ${name}.`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const removeDestinationAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 128 });
    await createPanelAdminClient(ctx.session).deleteDestination({
      path: { app_id: appId, name },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, `Removed storage permission ${name}.`));
};

export const allowSpeakerSourceAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  let message = "";
  try {
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 128 });
    await createPanelAdminClient(ctx.session).allowSpeakerSource({
      path: { app_id: appId },
      body: { name },
    });
    message = `Allowed speaker source ${name}.`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const removeSpeakerSourceAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const name = textField(formData, "name", { required: true, max: 128 });
    await createPanelAdminClient(ctx.session).deleteSpeakerSource({
      path: { app_id: appId, name },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, `Removed speaker source permission ${name}.`));
};

export const bindOidcIdentityAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  let message = "";
  try {
    const appId = textField(formData, "app_id", { required: true, max: 100 });
    const issuer = textField(formData, "issuer", { required: true, max: 512 });
    const subject = textField(formData, "subject", { required: true, max: 512 });
    const role = textField(formData, "role", { required: true, max: 16 });
    if (role !== "member" && role !== "viewer") {
      throw new ActionInputError("OIDC identity role must be member or viewer");
    }
    const scopes = listField(formData, "scopes");
    if (role === "viewer" && scopes.length > 0) {
      throw new ActionInputError("Viewer identities do not take scopes");
    }
    const result = await createPanelAdminClient(ctx.session).bindOidcIdentity({
      body: { app_id: appId, issuer, subject, role, scopes },
    });
    message = `Bound OIDC identity ${result.id}; subject is not shown again.`;
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, message));
};

export const updateOidcIdentityAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    const identityId = textField(formData, "identity_id", { required: true, max: 100 });
    const role = optionalTextField(formData, "role", 16);
    if (role && role !== "member" && role !== "viewer") {
      throw new ActionInputError("OIDC identity role must be member or viewer");
    }
    const disabledMode = optionalTextField(formData, "disabled", 16);
    const updateScopes = boolField(formData, "set_scopes");
    const scopes = updateScopes ? listField(formData, "scopes") : undefined;
    if (role === "viewer" && scopes && scopes.length > 0) {
      throw new ActionInputError("Viewer identities do not take scopes");
    }
    await createPanelAdminClient(ctx.session).updateOidcIdentity({
      path: { identity_id: identityId },
      body: {
        ...(role ? { role: role as "member" | "viewer" } : {}),
        ...(disabledMode === "true"
          ? { disabled: true }
          : disabledMode === "false"
            ? { disabled: false }
            : {}),
        ...(updateScopes ? { scopes } : {}),
      },
    });
    revalidatePanel();
    redirect(redirectPathWithNotice(back, "Updated OIDC identity mapping."));
  } catch (error) {
    return actionError(error);
  }
};

export const deleteOidcIdentityAction: MutationAction = async (_prev, formData) => {
  const ctx = await actionContext(canWriteSettings);
  if (!ctx.ok) return ctx.state;
  const back = returnTo(formData, "/tenants");
  try {
    requireConfirmed(formData);
    const identityId = textField(formData, "identity_id", { required: true, max: 100 });
    await createPanelAdminClient(ctx.session).deleteOidcIdentity({
      path: { identity_id: identityId },
    });
    revalidatePanel();
  } catch (error) {
    return actionError(error);
  }
  redirect(redirectPathWithNotice(back, "Deleted OIDC identity mapping."));
};


