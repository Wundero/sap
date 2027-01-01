import "server-only";

import type { GeneratedClient } from "@sam-audio/admin-sdk";
import type { PanelRole } from "../roles";
import {
  createAdminClientForRole,
  type AdminFetch,
} from "./admin-client-core";
import { readCredentialMap } from "./credentials-policy";
import { readAdminEnv } from "./env";
import type { AuthorizedPanelSession } from "./session";

export function createServerAdminClient(
  role: PanelRole,
  actor: string,
  options: { fetchImpl?: AdminFetch; env?: NodeJS.ProcessEnv } = {},
): GeneratedClient {
  const env = readAdminEnv(options.env);
  return createAdminClientForRole({
    baseUrl: env.sapBaseUrl,
    credentials: readCredentialMap(options.env),
    role,
    actor,
    fetchImpl: options.fetchImpl,
  });
}

export function createPanelAdminClient(
  session: AuthorizedPanelSession,
  options: { fetchImpl?: AdminFetch; env?: NodeJS.ProcessEnv } = {},
): GeneratedClient {
  return createServerAdminClient(session.role, session.subject, options);
}
