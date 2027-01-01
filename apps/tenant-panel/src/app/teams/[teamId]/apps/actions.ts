"use server";

import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { requireSessionUser } from "@/lib/server/session";
import {
  formChecked,
  formString,
  panelErrorMessage,
  parseOptionalNonNegativeInt,
  parseOptionalUtcDateTime,
  requireTeamSap,
} from "@/lib/server/panel-api";
import type { ActionResult } from "@/lib/types";

export async function createAppAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const name = formString(formData, "name");
  if (!name) return { ok: false, message: "Enter an app name." };
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const app = await client.apps.create({ name });
    revalidatePath(`/teams/${teamId}/apps`);
    return { ok: true, message: `Created app “${app.name}”.` };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function updateAppAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const name = formString(formData, "name");
  const expectedVersion = Number(formString(formData, "expectedVersion"));
  if (!name) return { ok: false, message: "Enter an app name." };
  if (!Number.isInteger(expectedVersion) || expectedVersion < 0) {
    return { ok: false, message: "Refresh the page and try again." };
  }
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    await client.apps.update(appId, { name, expected_version: expectedVersion });
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return { ok: true, message: "App renamed." };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function deleteAppAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const confirm = formString(formData, "confirm");
  if (confirm !== appId) {
    return { ok: false, message: "Type the exact app id to confirm deletion." };
  }
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    await client.apps.delete(appId, { confirm });
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
  revalidatePath(`/teams/${teamId}/apps`);
  redirect(`/teams/${encodeURIComponent(teamId)}/apps?deleted=1`);
}

export async function createKeyAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const role = formString(formData, "role");
  if (role !== "member" && role !== "viewer") {
    return { ok: false, message: "Choose a key role." };
  }
  try {
    const scopes = role === "member" ? formData.getAll("scopes").map(String) : [];
    const expiresAt = parseOptionalUtcDateTime(formString(formData, "expiresAt"));
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const created = await client.apps.createKey(appId, {
      role,
      scopes,
      expires_at: expiresAt,
    });
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: "API key created.",
      secret: { label: "API key", value: created.key },
      fields: [{ label: "Key id", value: created.id }],
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function rotateKeyAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const keyId = formString(formData, "keyId");
  try {
    const overlap = parseOptionalNonNegativeInt(
      formString(formData, "overlapSeconds"),
      "Overlap seconds",
    );
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const rotated = await client.apps.rotateKey(
      appId,
      keyId,
      overlap === null ? {} : { overlap_seconds: overlap },
    );
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: "API key rotated. The previous key expires after the overlap.",
      secret: { label: "New API key", value: rotated.key },
      fields: [{ label: "Key id", value: rotated.id }],
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function revokeKeyAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const keyId = formString(formData, "keyId");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    await client.apps.revokeKey(appId, keyId);
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return { ok: true, message: "API key revoked." };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

function parseJwkJson(raw: string) {
  if (!raw.trim()) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("JWK must be valid JSON");
  }
  const list = Array.isArray(parsed) ? parsed : [parsed];
  return list.map((entry) => {
    const record = entry as Record<string, unknown>;
    if (
      !record ||
      typeof record !== "object" ||
      typeof record.kid !== "string" ||
      typeof record.alg !== "string" ||
      !record.jwk ||
      typeof record.jwk !== "object"
    ) {
      throw new Error("Each JWK needs kid, alg and a public jwk object");
    }
    return {
      kid: record.kid,
      alg: record.alg,
      jwk: record.jwk as Record<string, unknown>,
    };
  });
}

function parseAlgorithmList(raw: string): string[] {
  return raw
    .split(/[,\s]+/)
    .map((value) => value.trim())
    .filter(Boolean);
}

function parseSubjectPatterns(raw: string): string[] {
  return raw
    .split(/[\n,]+/)
    .map((value) => value.trim())
    .filter(Boolean);
}

export async function createOAuthClientAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const name = formString(formData, "name");
  const clientType = formString(formData, "clientType");
  if (!name) return { ok: false, message: "Enter a client name." };
  if (
    clientType !== "secret" &&
    clientType !== "private_key_jwt" &&
    clientType !== "workload" &&
    clientType !== "aws_role"
  ) {
    return { ok: false, message: "Choose a client type." };
  }
  try {
    const allowedScopes = formData.getAll("scopes").map(String).filter(Boolean);
    const base = {
      name,
      client_type: clientType as
        | "secret"
        | "private_key_jwt"
        | "workload"
        | "aws_role",
      allowed_scopes: allowedScopes,
    };
    let input;
    if (clientType === "secret") {
      input = base;
    } else if (clientType === "private_key_jwt") {
      const jwks = parseJwkJson(formString(formData, "jwksJson"));
      const jwksUrl = formString(formData, "jwksUrl");
      if ((jwks === null) === !jwksUrl) {
        return {
          ok: false,
          message: "Provide either a JWKS URL or a JSON JWK set, not both.",
        };
      }
      input = {
        ...base,
        allowed_algorithms: parseAlgorithmList(
          formString(formData, "allowedAlgorithms"),
        ),
        ...(jwks ? { jwks } : { jwks_url: jwksUrl }),
      };
    } else if (clientType === "workload") {
      const jwksUrl = formString(formData, "jwksUrl");
      const issuer = formString(formData, "workloadIssuer");
      const audience = formString(formData, "workloadAudience");
      if (!jwksUrl || !issuer || !audience) {
        return {
          ok: false,
          message: "Workload clients need a JWKS URL, issuer and audience.",
        };
      }
      input = {
        ...base,
        allowed_algorithms: parseAlgorithmList(
          formString(formData, "allowedAlgorithms"),
        ),
        jwks_url: jwksUrl,
        workload_issuer: issuer,
        workload_audience: audience,
        workload_subject_patterns: parseSubjectPatterns(
          formString(formData, "workloadSubjects"),
        ),
      };
    } else {
      const arn = formString(formData, "awsRoleArn");
      if (!arn) return { ok: false, message: "Enter an IAM role ARN." };
      input = { ...base, aws_role_arn: arn };
    }
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const created = await client.apps.createOAuthClient(appId, input);
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: `OAuth client “${created.client.name}” created.`,
      secret: created.secret
        ? { label: "OAuth client secret", value: created.secret }
        : null,
      fields: [{ label: "Client id", value: created.client.id }],
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function rotateOAuthClientAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const clientId = formString(formData, "clientId");
  try {
    const overlap = parseOptionalNonNegativeInt(
      formString(formData, "overlapSeconds"),
      "Overlap seconds",
    );
    const jwkList = parseJwkJson(formString(formData, "jwkJson"));
    const jwk = jwkList?.[0] ?? null;
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const rotated = await client.apps.rotateOAuthClient(appId, clientId, {
      ...(overlap === null ? {} : { overlap_seconds: overlap }),
      ...(jwk ? { jwk } : {}),
    });
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: "OAuth client credential rotated.",
      secret: rotated.secret
        ? { label: "New OAuth client secret", value: rotated.secret }
        : null,
      fields: rotated.key
        ? [{ label: "Signing key", value: `${rotated.key.kid} (${rotated.key.alg})` }]
        : undefined,
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function revokeOAuthClientAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const clientId = formString(formData, "clientId");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    await client.apps.revokeOAuthClient(appId, clientId);
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return { ok: true, message: "OAuth client revoked." };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function createRegistrationTokenAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  try {
    const allowedClientTypes = formData
      .getAll("allowedClientTypes")
      .map(String)
      .filter(Boolean) as Array<
      "secret" | "private_key_jwt" | "workload" | "aws_role"
    >;
    if (allowedClientTypes.length === 0) {
      return { ok: false, message: "Select at least one allowed client type." };
    }
    const expiresAt = parseOptionalUtcDateTime(formString(formData, "expiresAt"));
    const maxUses = parseOptionalNonNegativeInt(
      formString(formData, "maxUses"),
      "Max uses",
    );
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const created = await client.apps.createRegistrationToken(appId, {
      name: formString(formData, "name") || undefined,
      allowed_scopes: formData.getAll("scopes").map(String).filter(Boolean),
      allowed_client_types: allowedClientTypes,
      ...(expiresAt ? { expires_at: expiresAt } : {}),
      ...(maxUses === null ? {} : { max_uses: maxUses }),
    });
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: "Registration token created.",
      secret: {
        label: "OAuth registration token",
        value: created.registration_token,
      },
      fields: [{ label: "Token id", value: created.token.id }],
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function revokeRegistrationTokenAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const tokenId = formString(formData, "tokenId");
  const revokeClients = formChecked(formData, "revokeClients");
  try {
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const result = await client.apps.revokeRegistrationToken(
      appId,
      tokenId,
      { revokeClients },
    );
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: `Registration token revoked${
        result.clients_revoked
          ? ` and ${result.clients_revoked} client(s) revoked`
          : ""
      }.`,
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}

export async function approveMetadataDocumentAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appId = formString(formData, "appId");
  const url = formString(formData, "url");
  if (!url) return { ok: false, message: "Enter a metadata document URL." };
  try {
    const allowedScopes = formData.getAll("scopes").map(String).filter(Boolean);
    const allowedClientTypes = formData
      .getAll("allowedClientTypes")
      .map(String)
      .filter(Boolean) as Array<
      "secret" | "private_key_jwt" | "workload" | "aws_role"
    >;
    const name = formString(formData, "name");
    const { client } = await requireTeamSap(user.id, teamId, "manage_apps");
    const approved = await client.apps.approveClientMetadataDocument(appId, {
      url,
      name: name || null,
      allowed_scopes: allowedScopes.length > 0 ? allowedScopes : null,
      allowed_client_types:
        allowedClientTypes.length > 0 ? allowedClientTypes : null,
    });
    revalidatePath(`/teams/${teamId}/apps/${appId}`);
    return {
      ok: true,
      message: `Approved metadata-document client “${approved.name}”.`,
      fields: [{ label: "Client id", value: approved.id }],
    };
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }
}
