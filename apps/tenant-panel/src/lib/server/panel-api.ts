import "server-only";

import { SapApiError } from "@sam-audio/server-sdk";
import { getDb } from "./db";
import { createTenantSapClient, type SapFetch } from "./sap";
import {
  requireTeamMembership,
  requireTeamRole,
  teamCredential,
  type TeamMembership,
} from "./teams";

export type TeamAction = "view" | "manage_team" | "manage_apps" | "manage_billing";

export interface TeamSapContext {
  membership: TeamMembership;
  client: ReturnType<typeof createTenantSapClient>;
}

export async function requireTeamSap(
  userId: string,
  teamId: string,
  action: TeamAction = "view",
  options: { fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
): Promise<TeamSapContext> {
  const db = getDb();
  const membership =
    action === "view"
      ? await requireTeamMembership(db, userId, teamId)
      : await requireTeamRole(db, userId, teamId, action);
  const credential = await teamCredential(db, teamId);
  return {
    membership,
    client: createTenantSapClient(credential, options),
  };
}

export function panelErrorMessage(error: unknown): string {
  if (error instanceof SapApiError) {
    if (error.code === "dollar_amounts_disabled") {
      return "Dollar amounts are disabled on this deployment; use the usage report instead.";
    }
    if (error.status === 429 || error.code === "rate_limited") {
      return "Rate limit reached. Try again later.";
    }
    if (error.status === 403) {
      return "The tenant credential is not permitted to perform this action.";
    }
    if (error.status === 404) {
      return "Resource not found in this team.";
    }
    if (error.status === 409) {
      return error.message || "Conflict: refresh the page and try again.";
    }
    if (error.status === 503) {
      return error.message || "This feature is not configured on the SAP deployment.";
    }
    return error.message || `SAP API returned HTTP ${error.status}.`;
  }
  if (error instanceof Error) return error.message;
  return "Action failed";
}

export function formString(formData: FormData, key: string): string {
  return String(formData.get(key) ?? "").trim();
}

export function formChecked(formData: FormData, key: string): boolean {
  const value = formData.get(key);
  return value === "on" || value === "true" || value === "1";
}

export function formStringList(formData: FormData, key: string): string[] {
  return formData
    .getAll(key)
    .map((value) => String(value).trim())
    .filter(Boolean);
}

export function parseCommaList(value: string): string[] {
  return value
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean);
}

export function parseOptionalUtcDateTime(value: string): string | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const candidate = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/.test(trimmed)
    ? `${trimmed}:00Z`
    : /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}$/.test(trimmed)
      ? `${trimmed}Z`
      : trimmed;
  const date = new Date(candidate);
  if (Number.isNaN(date.getTime())) {
    throw new Error("Enter a valid date and time");
  }
  return date.toISOString();
}

export function parseOptionalNonNegativeInt(
  value: string,
  field: string,
): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const parsed = Number(trimmed);
  if (!Number.isInteger(parsed) || parsed < 0) {
    throw new Error(`${field} must be a non-negative integer`);
  }
  return parsed;
}
