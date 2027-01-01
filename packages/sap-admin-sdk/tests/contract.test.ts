import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

import { createAdminClient, operations } from "../src/index";
import { createGeneratedClient } from "../src/generated";

const snapshot = JSON.parse(
  readFileSync(new URL("../openapi/admin.json", import.meta.url), "utf8"),
) as {
  paths: Record<string, Record<string, { operationId?: string } | undefined>>;
};

function snapshotOperationIds(): string[] {
  const ids: string[] = [];
  for (const item of Object.values(snapshot.paths)) {
    for (const operation of Object.values(item)) {
      if (operation?.operationId) ids.push(operation.operationId);
    }
  }
  return ids.sort();
}

describe("generated typed admin client", () => {
  test("covers every admin OpenAPI operation and no public operation", () => {
    expect(Object.keys(operations).sort()).toEqual(snapshotOperationIds());
    expect(operations.listTenants.method).toBe("GET");
    expect(operations.createTenant.method).toBe("POST");
    expect(operations.listAdminAudit.path).toBe("/v1/admin/audit");
    expect(operations.listAdminJobs.method).toBe("GET");
    expect(operations.promoteAdminModel.path).toBe(
      "/v1/admin/models/{model_id}/promote",
    );
    expect(operations.getAdminClusterState.path).toBe("/v1/admin/cluster");
    expect(operations.listAdminUsage.path).toBe("/v1/admin/usage");
    expect(operations.listAdminCosts.method).toBe("GET");
    expect(operations.listAdminMachineCosts.path).toBe("/v1/admin/costs/machines");
    expect(operations.listAdminOverheadCosts.path).toBe("/v1/admin/costs/overhead");
    expect(operations.getAdminPerformance.path).toBe("/v1/admin/performance");
    expect(operations.createTenantInvite.method).toBe("POST");
    expect(operations.listTenantInvites.path).toBe("/v1/admin/tenant-invites");
    expect(operations.revokeTenantInvite.method).toBe("DELETE");
    expect(operations.approveTenantSignup.path).toBe(
      "/v1/admin/tenants/{tenant_id}/approve",
    );
    expect(operations.rejectTenantSignup.path).toBe(
      "/v1/admin/tenants/{tenant_id}/reject",
    );
    expect(Object.keys(operations)).not.toContain("createJob");
    expect(Object.keys(operations)).not.toContain("listRecordings");
  });

  test("passes bearer credential and reported actor without exposing them in the URL", async () => {
    const seen: Array<{ url: string; auth: string | null; actor: string | null }> = [];
    const client = createAdminClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_panel_secret",
      actor: "person-123",
      fetch: async (input, init) => {
        const headers = new Headers(init?.headers);
        seen.push({
          url: String(input),
          auth: headers.get("authorization"),
          actor: headers.get("x-sap-actor"),
        });
        return new Response(JSON.stringify({ tenants: [], next_cursor: null }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      },
    });
    const tenants = await client.listTenants({ query: { limit: 5 } });
    expect(tenants.tenants).toEqual([]);
    expect(seen).toEqual([
      {
        url: "https://sap.example.com/v1/admin/tenants?limit=5",
        auth: "Bearer sapk_panel_secret",
        actor: "person-123",
      },
    ]);

    let calls = 0;
    const plain = createGeneratedClient({
      baseUrl: "https://sap.example.com",
      fetch: async () => {
        calls++;
        return new Response(JSON.stringify({ credentials: [], next_cursor: null }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      },
    });
    await plain.listAdminCredentials();
    expect(calls).toBe(1);
  });

  test("sends typed JSON request bodies for admin mutations", async () => {
    let captured: { url?: string; method?: string; body?: string; contentType?: string | null } = {};
    const client = createAdminClient({
      baseUrl: "https://sap.example.com",
      credential: "panel-secret",
      actor: "person-1",
      fetch: async (input, init) => {
        const headers = new Headers(init?.headers);
        captured = {
          url: String(input),
          method: init?.method,
          body: typeof init?.body === "string" ? init.body : undefined,
          contentType: headers.get("content-type"),
        };
        return new Response(
          JSON.stringify({ id: "tenant-1", state: "active" }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      },
    });
    const created = await client.createTenant({
      body: { name: "Example", state: "active" },
    });
    expect(created.id).toBe("tenant-1");
    expect(captured.url).toBe("https://sap.example.com/v1/admin/tenants");
    expect(captured.method).toBe("POST");
    expect(captured.contentType).toBe("application/json");
    expect(JSON.parse(captured.body ?? "{}")).toEqual({
      name: "Example",
      state: "active",
    });
  });
});
