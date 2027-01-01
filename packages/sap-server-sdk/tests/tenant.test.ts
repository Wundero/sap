import { describe, expect, test } from "bun:test";

import { createSapClient } from "../src/index";

function json(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

describe("tenant app management client", () => {
  test("covers app CRUD, keys, OAuth clients, limits, and history with typed paths", async () => {
    const calls: Array<{ url: string; method: string; headers: Headers; body: unknown }> = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com/",
      credential: "sapk_tenant",
      retry: { baseDelayMs: 0 },
      fetch: async (input, init) => {
        calls.push({
          url: String(input),
          method: init?.method ?? "GET",
          headers: new Headers(init?.headers),
          body: init?.body,
        });
        return json({});
      },
    });

    await client.apps.list({ limit: 5, cursor: "c1" });
    await client.apps.create({ name: "app-one" });
    await client.apps.get("app/1");
    await client.apps.update("app-1", { name: "renamed", expected_version: 2 });
    await client.apps.deletionImpact("app-1");
    await client.apps.delete("app-1", { confirm: "app-1" });
    await client.apps.listKeys("app-1", { limit: 10 });
    await client.apps.getKey("app-1", "key-1");
    await client.apps.createKey("app-1", { role: "member", scopes: ["audio:write"] });
    await client.apps.rotateKey("app-1", "key-1", { overlap_seconds: 0 });
    await client.apps.revokeKey("app-1", "key-1");
    await client.apps.listOAuthClients("app-1", { limit: 2 });
    await client.apps.getOAuthClient("app-1", "client-1");
    await client.apps.createOAuthClient("app-1", {
      name: "client",
      client_type: "secret",
      allowed_scopes: ["jobs:read"],
    });
    await client.apps.rotateOAuthClient("app-1", "client-1", { overlap_seconds: 3600 });
    await client.apps.revokeOAuthClient("app-1", "client-1");
    await client.apps.destinations("app-1", { limit: 1, cursor: "local" });
    await client.apps.speakerSources("app-1");
    await client.apps.updateLimit("app-1", {
      dimension: "concurrent_jobs",
      limit_value: 2,
      expected_limit_value: 4,
    });
    await client.limits.get({ appId: "app-1", userRef: "alice" });
    await client.managementHistory.list({ limit: 20, cursor: "10" });

    expect(calls[0]?.url).toBe("https://sap.example.com/v1/apps?limit=5&cursor=c1");
    expect(calls[1]?.url).toBe("https://sap.example.com/v1/apps");
    expect(calls[1]?.method).toBe("POST");
    expect(calls[1]?.headers.get("idempotency-key")).toBeTruthy();
    const createBody = JSON.parse(String(calls[1]?.body)) as Record<string, unknown>;
    expect(createBody).toEqual({ name: "app-one" });
    expect(calls[2]?.url).toBe("https://sap.example.com/v1/apps/app%2F1");
    expect(calls[3]?.method).toBe("PATCH");
    expect(calls[5]?.method).toBe("DELETE");
    expect(JSON.parse(String(calls[5]?.body))).toEqual({ confirm: "app-1" });
    expect(calls[8]?.method).toBe("POST");
    expect(calls[8]?.headers.get("idempotency-key")).toBeTruthy();
    expect(calls[9]?.url).toBe("https://sap.example.com/v1/apps/app-1/keys/key-1/rotate");
    expect(calls[11]?.url).toBe(
      "https://sap.example.com/v1/apps/app-1/oauth-clients?limit=2",
    );
    expect(calls[13]?.headers.get("idempotency-key")).toBeTruthy();
    expect(calls[16]?.url).toBe(
      "https://sap.example.com/v1/apps/app-1/destinations?limit=1&cursor=local",
    );
    expect(calls[18]?.method).toBe("PUT");
    expect(calls[18]?.url).toBe("https://sap.example.com/v1/apps/app-1/limits");
    const limitBody = JSON.parse(String(calls[18]?.body)) as Record<string, unknown>;
    expect(limitBody).toEqual({
      dimension: "concurrent_jobs",
      limit_value: 2,
      expected_limit_value: 4,
    });
    expect(calls[19]?.url).toBe(
      "https://sap.example.com/v1/limits?app_id=app-1&user_ref=alice",
    );
    expect(calls[20]?.url).toBe(
      "https://sap.example.com/v1/management-history?limit=20&cursor=10",
    );
  });

  test("covers registration tokens and metadata document approval", async () => {
    const calls: Array<{ url: string; method: string; body: unknown }> = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_tenant",
      retry: { baseDelayMs: 0 },
      fetch: async (input, init) => {
        calls.push({
          url: String(input),
          method: init?.method ?? "GET",
          body: init?.body,
        });
        return json({});
      },
    });

    await client.apps.listRegistrationTokens("app-1", { limit: 5, cursor: "t1" });
    await client.apps.getRegistrationToken("app-1", "token-1");
    await client.apps.createRegistrationToken("app-1", {
      allowed_scopes: ["jobs:read"],
      allowed_client_types: ["secret"],
      max_uses: 2,
    });
    await client.apps.revokeRegistrationToken("app-1", "token-1", {
      revokeClients: true,
    });
    await client.apps.approveClientMetadataDocument("app-1", {
      url: "https://client.example/metadata.json",
      allowed_scopes: ["jobs:read"],
      allowed_client_types: ["private_key_jwt"],
    });

    expect(calls[0]?.url).toBe(
      "https://sap.example.com/v1/apps/app-1/registration-tokens?limit=5&cursor=t1",
    );
    expect(calls[1]?.url).toBe(
      "https://sap.example.com/v1/apps/app-1/registration-tokens/token-1",
    );
    expect(calls[2]?.method).toBe("POST");
    expect(JSON.parse(String(calls[2]?.body))).toMatchObject({
      allowed_scopes: ["jobs:read"],
      allowed_client_types: ["secret"],
      max_uses: 2,
    });
    expect(calls[3]?.method).toBe("DELETE");
    expect(calls[3]?.url).toBe(
      "https://sap.example.com/v1/apps/app-1/registration-tokens/token-1?revoke_clients=true",
    );
    expect(calls[4]?.url).toBe(
      "https://sap.example.com/v1/apps/app-1/oauth-client-metadata",
    );
  });
});
