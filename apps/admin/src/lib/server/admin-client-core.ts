import "server-only";

import {
  createAdminClient,
  type GeneratedClient,
  type GeneratedClientOptions,
} from "@sam-audio/admin-sdk";
import type { PanelRole } from "../roles";
import {
  selectAdminCredential,
  type CredentialMap,
} from "./credentials-policy";

export type AdminFetch = NonNullable<GeneratedClientOptions["fetch"]>;

export interface AdminClientConfig {
  baseUrl: string;
  credentials: CredentialMap;
  role: PanelRole;
  actor: string;
  fetchImpl?: AdminFetch;
}

export interface AdminAuthHeadersConfig {
  credentials: CredentialMap;
  role: PanelRole;
  actor: string;
}

/**
 * Server-only role-scoped auth headers for raw downloads (CSV) that the JSON
 * generated client cannot return. Uses the same credential selection and
 * reported-actor validation as the generated client seam.
 */
export function adminAuthHeaders(config: AdminAuthHeadersConfig): HeadersInit {
  const credential = selectAdminCredential(config.role, config.credentials);
  const actor = config.actor.trim();
  if (!actor || actor.length > 512) throw new Error("invalid reported actor");
  return {
    authorization: `Bearer ${credential}`,
    "x-sap-actor": actor,
  };
}

/**
 * Server-only seam over the generated admin SDK. Selects the credential for
 * the signed-in panel role and reports the signed-in subject as the actor on
 * every request; neither value may reach the browser.
 */
export function createAdminClientForRole(
  config: AdminClientConfig,
): GeneratedClient {
  const credential = selectAdminCredential(config.role, config.credentials);
  return createAdminClient({
    baseUrl: config.baseUrl,
    credential,
    actor: config.actor,
    fetch: config.fetchImpl,
  });
}
