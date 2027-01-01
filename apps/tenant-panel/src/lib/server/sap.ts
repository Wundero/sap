import "server-only";

import { createSapClient } from "@sam-audio/server-sdk";
import { readTenantEnv } from "./env";

export type SapFetch = NonNullable<
  Parameters<typeof createSapClient>[0]["fetch"]
>;

export function createUnassignedSapClient(
  options: { fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
) {
  const env = readTenantEnv(options.env);
  return createSapClient({
    baseUrl: env.sapBaseUrl,
    credential: "public",
    fetch: options.fetchImpl,
  });
}

export function createTenantSapClient(
  credential: string,
  options: { fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
) {
  const env = readTenantEnv(options.env);
  return createSapClient({
    baseUrl: env.sapBaseUrl,
    credential,
    fetch: options.fetchImpl,
  });
}
