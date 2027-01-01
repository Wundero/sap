import "server-only";

import { headers } from "next/headers";
import { readTenantEnv } from "./env";
import { assertSameOrigin } from "./origin";

export async function assertServerActionOrigin(): Promise<void> {
  const requestHeaders = await headers();
  assertSameOrigin(
    { method: "POST", headers: requestHeaders },
    readTenantEnv().baseUrl,
  );
}
