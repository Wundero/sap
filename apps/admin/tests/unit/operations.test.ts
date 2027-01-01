import { describe, expect, test } from "bun:test";
import {
  canDangerousSettings,
  canManageCredentials,
  canReadOperations,
  canWriteSettings,
  canWriteTenants,
  emailHref,
  formatKeyValueNumbers,
  formatSettingInput,
  isLockedSetting,
  modelsHref,
  parseEmailFilters,
  parseKeyValueNumbers,
  parseModelFilters,
  parseSettingInput,
  parseTenantFilters,
  sanitizeReturnPath,
  settingInputKind,
  settingsHref,
  sumDecimalStrings,
  tenantListHref,
  withMessage,
} from "../../src/lib/operations";
import { PANEL_ROLES } from "../../src/lib/roles";

describe("operations role capabilities", () => {
  test("matches the role-to-scope matrix while the API stays authoritative", () => {
    expect(PANEL_ROLES.map((role) => canReadOperations(role))).toEqual([
      true,
      true,
      true,
      true,
    ]);
    expect(canWriteTenants("viewer")).toBe(false);
    expect(canWriteTenants("billing")).toBe(false);
    expect(canWriteTenants("operator")).toBe(true);
    expect(canWriteTenants("owner")).toBe(true);
    expect(canWriteSettings("viewer")).toBe(false);
    expect(canWriteSettings("billing")).toBe(false);
    expect(canWriteSettings("operator")).toBe(true);
    expect(canWriteSettings("owner")).toBe(true);
    expect(canManageCredentials("operator")).toBe(false);
    expect(canManageCredentials("owner")).toBe(true);
    expect(canDangerousSettings("operator")).toBe(false);
    expect(canDangerousSettings("owner")).toBe(true);
  });
});

describe("operations URL and redirect guards", () => {
  test("sanitizes return paths and preserves filters with notices", () => {
    expect(sanitizeReturnPath("/tenants/abc?state=active")).toBe(
      "/tenants/abc?state=active",
    );
    expect(sanitizeReturnPath("https://evil.example/x")).toBe("/");
    expect(sanitizeReturnPath("//evil.example/x")).toBe("/");
    expect(sanitizeReturnPath("/\\evil")).toBe("/");
    expect(sanitizeReturnPath("/ok\nlocation: evil")).toBe("/");
    expect(sanitizeReturnPath(undefined, "/tenants")).toBe("/tenants");
    expect(withMessage("/settings?before=5", "notice", "saved")).toBe(
      "/settings?before=5&notice=saved",
    );
    expect(withMessage("/email?tenant_id=t&notice=old", "error", "bad")).toBe(
      "/email?tenant_id=t&error=bad",
    );
  });

  test("parses and rebuilds filters for shareable URLs", () => {
    const tenantFilters = parseTenantFilters({ state: "pending", limit: "25" });
    expect(tenantFilters).toEqual({ state: "pending", limit: 25 });
    expect(tenantListHref(tenantFilters, "cursor-1")).toBe(
      "/tenants?state=pending&limit=25&cursor=cursor-1",
    );
    expect(parseTenantFilters({ state: "bogus" }).state).toBe("");

    const emailFilters = parseEmailFilters({
      tenant_id: "t-1",
      message_type: "verification",
      after: "2026-03-01T00:00:00Z",
    });
    expect(emailHref(emailFilters)).toBe(
      "/email?tenant_id=t-1&message_type=verification&after=2026-03-01T00%3A00%3A00Z",
    );

    const modelFilters = parseModelFilters({
      model_id: "whisper-large",
      model_version: "v4",
      outcome: "failed",
      eval_cursor: "e1",
      limit: "500",
    });
    expect(modelFilters.outcome).toBe("failed");
    expect(modelFilters.limit).toBe(200);
    expect(modelsHref(modelFilters)).toContain("eval_cursor=e1");
    expect(modelsHref(modelFilters, { shadowCursor: "s1" })).toContain(
      "shadow_cursor=s1",
    );
    expect(settingsHref({ version: "3", before: "10" })).toBe(
      "/settings?version=3&before=10",
    );
  });
});

describe("settings and input parsing", () => {
  test("treats locked prefixes like the server and parses typed inputs", () => {
    expect(isLockedSetting(["compliance", "worker.qa_flag_threshold"], "compliance.loosest_level")).toBe(true);
    expect(isLockedSetting(["worker"], "worker.concurrency")).toBe(true);
    expect(isLockedSetting(["worker"], "workerish.value")).toBe(false);

    expect(settingInputKind(true)).toBe("boolean");
    expect(settingInputKind(2)).toBe("number");
    expect(settingInputKind("invite")).toBe("string");
    expect(settingInputKind({ model: "x" })).toBe("json");
    expect(formatSettingInput({ model: "x" }, "json")).toBe(
      '{\n  "model": "x"\n}',
    );
    expect(parseSettingInput("json", '[{"weight":0.9}]')).toEqual([
      { weight: 0.9 },
    ]);
    expect(parseSettingInput("boolean", "false")).toBe(false);
    expect(parseSettingInput("number", "0.7")).toBe(0.7);
    expect(() => parseSettingInput("json", "{bad")).toThrow("Invalid JSON");
    expect(() => parseSettingInput("number", "NaN")).toThrow("finite number");
  });

  test("parses key=value lines and adds decimal strings exactly", () => {
    const parsed = parseKeyValueNumbers(
      "concurrent_jobs=2\nuploaded_bytes_month=1048576\n",
    );
    expect(parsed).toEqual({
      concurrent_jobs: 2,
      uploaded_bytes_month: 1048576,
    });
    expect(formatKeyValueNumbers(parsed)).toBe(
      "concurrent_jobs=2\nuploaded_bytes_month=1048576",
    );
    expect(() => parseKeyValueNumbers("invalid")).toThrow("key=value");
    expect(() => parseKeyValueNumbers("x=1.5")).toThrow("integer");

    expect(sumDecimalStrings(["0.1", "0.2"])).toBe("0.3");
    expect(sumDecimalStrings(["12.3400", "0.0500", "1"])).toBe("13.39");
    expect(sumDecimalStrings(["", "1"])).toBe("—");
  });
});
