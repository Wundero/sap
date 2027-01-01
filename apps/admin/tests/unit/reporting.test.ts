import { describe, expect, test } from "bun:test";
import {
  auditHref,
  buildCsvQuery,
  canAccessExport,
  canUseReporting,
  csvHref,
  formatAuditValue,
  formatSeconds,
  formatUsd,
  indicatorSummary,
  parseAdminAuditFilters,
  parseModelAuditFilters,
  parseUsageCostFilters,
  sanitizeAuditValue,
  usageCostHref,
  visibleModelAuditParameters,
} from "../../src/lib/reporting";
import { PANEL_ROLES } from "../../src/lib/roles";
import { adminAuthHeaders } from "../../src/lib/server/admin-client-core";
import { fetchReportCsv, loadAllReport } from "../../src/lib/server/reporting";

const credentials = {
  viewer: "viewer-secret",
  billing: "billing-secret",
  operator: "operator-secret",
  owner: "owner-secret",
};

function serverEnv(): NodeJS.ProcessEnv {
  return {
    ADMIN_BETTER_AUTH_SECRET: "0123456789abcdef0123456789abcdef",
    ADMIN_BASE_URL: "https://admin.example.test",
    SAP_BASE_URL: "https://sap.example.test",
    SAP_ADMIN_CREDENTIAL_VIEWER: credentials.viewer,
    SAP_ADMIN_CREDENTIAL_BILLING: credentials.billing,
    SAP_ADMIN_CREDENTIAL_OPERATOR: credentials.operator,
    SAP_ADMIN_CREDENTIAL_OWNER: credentials.owner,
  };
}

describe("reporting role capabilities", () => {
  test("every panel role can read and export reporting, while the API remains authority", () => {
    for (const role of PANEL_ROLES) {
      expect(canUseReporting(role, "reports")).toBe(true);
      expect(canUseReporting(role, "audit")).toBe(true);
      for (const kind of ["usage", "costs", "overhead", "machines"] as const) {
        expect(canAccessExport(role, kind)).toBe(true);
      }
    }
  });
});

describe("report URL filters", () => {
  test("parses repeated and comma-separated groups in canonical order", () => {
    const filters = parseUsageCostFilters({
      tenant_id: " tenant-1 ",
      model: "whisper",
      group_by: ["resource_type,tenant", "model", "bogus"],
      step: "hour",
      limit: "900",
      from: "2026-03-01T00:00:00Z",
    });
    expect(filters.tenantId).toBe("tenant-1");
    expect(filters.model).toBe("whisper");
    expect(filters.groups).toEqual(["tenant", "model", "resource_type"]);
    expect(filters.step).toBe("hour");
    expect(filters.limit).toBe(500);
  });

  test("builds shareable URLs and CSV export links", () => {
    const filters = parseUsageCostFilters({
      tenant_id: "tenant-1",
      app_id: "app-1",
      user_id: "user-1",
      recording_id: "rec-1",
      machine: "gpu-1",
      resource_type: "gpu_seconds",
      group_by: ["tenant", "user"],
      step: "day",
    });
    const href = usageCostHref("costs", filters, "cursor-1");
    expect(href).toContain("/usage?");
    expect(href).toContain("view=costs");
    expect(href).toContain("tenant_id=tenant-1");
    expect(href).toContain("group_by=tenant&group_by=user");
    expect(href).toContain("cursor=cursor-1");
    const csv = csvHref("costs", filters);
    expect(csv).toContain("/api/admin/export/costs?");
    expect(csv).toContain("format=csv");
    expect(csv).toContain("group_by=tenant&group_by=user");
    expect(csv).not.toContain("cursor=");
  });

  test("CSV proxy query only keeps allowlisted report filters", () => {
    const source = new URLSearchParams();
    source.set("tenant_id", "tenant-1");
    source.set("model", "whisper");
    source.set("step", "bogus");
    source.set("evil", "drop");
    source.append("group_by", "tenant,evil");
    source.append("group_by", "model");
    source.set("format", "json");
    const query = buildCsvQuery("usage", source);
    expect(query.get("tenant_id")).toBe("tenant-1");
    expect(query.get("model")).toBe("whisper");
    expect(query.get("evil")).toBeNull();
    expect(query.get("step")).toBeNull();
    expect(query.getAll("group_by")).toEqual(["tenant", "model"]);
    expect(query.get("format")).toBe("csv");
    expect(query.get("machine")).toBeNull();
  });

  test("audit filters map time bounds and validate cursors", () => {
    const admin = parseAdminAuditFilters({
      after: "2026-03-01T00:00:00Z",
      before: "2026-04-01T00:00:00Z",
      action: "tenant.update",
      cursor: "42",
    });
    expect(admin.from).toBe("2026-03-01T00:00:00Z");
    expect(admin.to).toBe("2026-04-01T00:00:00Z");
    expect(admin.cursor).toBe(42);
    const href = auditHref("admin", admin);
    expect(href).toContain("after=");
    expect(href).toContain("cursor=42");
    const first = auditHref("admin", admin, { cursor: undefined });
    expect(first).not.toContain("cursor=");

    const model = parseModelAuditFilters({
      override: "true",
      model: "asr",
      cursor: "not-a-number",
    });
    expect(model.override).toBe("true");
    expect(model.cursor).toBeUndefined();
    expect(auditHref("model", model, { cursor: 7 })).toContain("cursor=7");
  });
});

describe("report formatting and markers", () => {
  test("formats exact USD decimals, durations and indicator flags", () => {
    expect(formatUsd("12.3400")).toBe("$12.3400");
    expect(formatUsd("-0.50")).toBe("-$0.50");
    expect(formatSeconds(0.25)).toBe("250ms");
    expect(formatSeconds(90)).toBe("1m 30s");
    expect(
      indicatorSummary({
        estimated: true,
        unpriced: false,
        settling: true,
        estimated_records: 2,
        unpriced_records: 0,
        provisional_records: 1,
      }),
    ).toEqual({ estimated: true, unpriced: false, settling: true });
  });
});

describe("audit privacy guards", () => {
  test("strips names, free text, user references, transcripts and audio from audit values", () => {
    const cleaned = sanitizeAuditValue({
      tenant_id: "tenant-1",
      name: "Secret Tenant",
      app_name: "Secret App Name",
      user_reference: "secret-user-ref",
      transcript: "secret transcript",
      audio_url: "https://audio.example/secret",
      reason: "free text reason",
      draft_hints: ["secret hint"],
      email: "patient@example.test",
      nested: { scopes: ["read_only"], prompt: "secret prompt" },
    });
    expect(cleaned).toEqual({
      tenant_id: "tenant-1",
      nested: { scopes: ["read_only"] },
    });
    const formatted = formatAuditValue({
      name: "Secret Tenant",
      tenant_id: "tenant-1",
    });
    expect(formatted).toContain("tenant-1");
    expect(formatted).not.toContain("Secret Tenant");
  });

  test("keeps only safe model audit parameters", () => {
    const safe = visibleModelAuditParameters({
      language: "en",
      weight: 1,
      draft_hints: ["secret hint"],
      invented_text_removed: {
        prompt_echo: 2,
        subtitle_credit: 1,
        reasons: ["secret reason text"],
      },
      unknown: "secret",
    });
    expect(safe).toEqual({
      language: "en",
      weight: 1,
      invented_text_removed: { prompt_echo: 2, subtitle_credit: 1 },
    });
  });
});

describe("role-scoped raw CSV transport", () => {
  test("builds role auth headers and fails closed on missing credentials", () => {
    const headers = adminAuthHeaders({
      credentials,
      role: "billing",
      actor: "billing-1",
    }) as Record<string, string>;
    expect(headers.authorization).toBe(`Bearer ${credentials.billing}`);
    expect(headers["x-sap-actor"]).toBe("billing-1");
    expect(() =>
      adminAuthHeaders({ credentials: { owner: "owner-secret" }, role: "viewer", actor: "viewer-1" }),
    ).toThrow("No SAP admin credential");
    expect(() =>
      adminAuthHeaders({ credentials, role: "viewer", actor: "   " }),
    ).toThrow("invalid reported actor");
  });

  test("downloads CSV from the generated operation path with role credential and actor", async () => {
    let captured = { url: "", headers: new Headers(), method: "" };
    const response = await fetchReportCsv(
      { role: "viewer", subject: "viewer-1" } as never,
      "usage",
      new URLSearchParams({ tenant_id: "tenant-1", format: "csv" }),
      {
        env: serverEnv(),
        fetchImpl: async (input, init) => {
          captured = {
            url: String(input),
            headers: new Headers(init?.headers),
            method: init?.method ?? "",
          };
          return new Response("bucket_start,amount\n", {
            status: 200,
            headers: {
              "content-type": "text/csv; charset=utf-8",
              "content-disposition": 'attachment; filename="admin-usage.csv"',
            },
          });
        },
      },
    );
    expect(captured.url).toBe(
      "https://sap.example.test/v1/admin/usage?tenant_id=tenant-1&format=csv",
    );
    expect(captured.method).toBe("GET");
    expect(captured.headers.get("authorization")).toBe(`Bearer ${credentials.viewer}`);
    expect(captured.headers.get("x-sap-actor")).toBe("viewer-1");
    expect(await response.text()).toContain("bucket_start");
    expect(
      await fetchReportCsv(
        { role: "viewer", subject: "viewer-1" } as never,
        "costs",
        new URLSearchParams({ format: "csv" }),
        {
          env: serverEnv(),
          fetchImpl: async () => new Response("no", { status: 403 }),
        },
      ).catch((error: Error) => error.message),
    ).toBe("SAP returned HTTP 403");
  });
});

describe("loadAllReport", () => {
  test("collects every page until the cursor is exhausted", async () => {
    const cursors: Array<string | undefined> = [];
    const result = await loadAllReport(
      async (cursor) => {
        cursors.push(cursor);
        if (!cursor) return { items: [1, 2], next_cursor: "page-2" };
        return { items: [3], next_cursor: null };
      },
      (page) => page.items,
    );
    expect(result).toEqual({ ok: true, data: [1, 2, 3] });
    expect(cursors).toEqual([undefined, "page-2"]);
  });
});
