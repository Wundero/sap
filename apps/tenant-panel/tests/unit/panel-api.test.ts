import { describe, expect, test } from "bun:test";
import { SapApiError } from "@sam-audio/server-sdk";
import {
  panelErrorMessage,
  parseCommaList,
  parseOptionalNonNegativeInt,
  parseOptionalUtcDateTime,
} from "../../src/lib/server/panel-api";
import {
  parseReportQuery,
  reportSearchParams,
} from "../../src/lib/server/reporting";

describe("tenant panel form helpers", () => {
  test("parses UTC datetimes and non-negative integers", () => {
    expect(parseOptionalUtcDateTime("2026-12-31T10:30")).toBe(
      "2026-12-31T10:30:00.000Z",
    );
    expect(parseOptionalUtcDateTime("")).toBeNull();
    expect(() => parseOptionalUtcDateTime("not-a-date")).toThrow(
      "valid date",
    );
    expect(parseOptionalNonNegativeInt(" 5 ", "Overlap")).toBe(5);
    expect(parseOptionalNonNegativeInt("", "Overlap")).toBeNull();
    expect(() => parseOptionalNonNegativeInt("-1", "Max uses")).toThrow(
      "non-negative",
    );
    expect(parseCommaList("a, b,,c")).toEqual(["a", "b", "c"]);
  });

  test("maps SAP dollar-disabled and rate-limit errors to panel messages", () => {
    expect(
      panelErrorMessage(new SapApiError(403, "dollar_amounts_disabled", "x")),
    ).toContain("Dollar amounts are disabled");
    expect(panelErrorMessage(new SapApiError(429, "rate_limited", "x"))).toContain(
      "Rate limit",
    );
    expect(panelErrorMessage(new SapApiError(404, "not_found", "x"))).toContain(
      "not found in this team",
    );
  });
});

describe("tenant panel reporting query parsing", () => {
  test("parses filters, groups and steps and preserves search params", () => {
    const params = {
      view: "costs",
      from: "2026-12-01T00:00",
      to: "2027-01-01T00:00:00Z",
      step: "month",
      group_by: ["app", "recording"],
      app_id: "app-1",
      adjustments_only: "1",
      limit: "25",
      cursor: "next",
    };
    const parsed = parseReportQuery(params);
    expect(parsed.view).toBe("costs");
    expect(parsed.step).toBe("month");
    expect(parsed.groupBy).toEqual(["app", "recording"]);
    expect(parsed.query.from).toBe("2026-12-01T00:00:00.000Z");
    expect(parsed.query.to).toBe("2027-01-01T00:00:00Z");
    expect(parsed.query.adjustmentsOnly).toBe(true);
    expect(parsed.query.limit).toBe(25);
    expect(parsed.query.cursor).toBe("next");
    const search = reportSearchParams(params);
    expect(search.get("view")).toBe("costs");
    expect(search.getAll("group_by")).toEqual(["app", "recording"]);
  });

  test("defaults invalid step and empty groups safely", () => {
    const parsed = parseReportQuery({
      step: "year",
      group_by: "bogus",
      limit: "5000",
    });
    expect(parsed.view).toBe("usage");
    expect(parsed.step).toBe("day");
    expect(parsed.query.groupBy).toEqual(["time"]);
    expect(parsed.query.limit).toBe(100);
  });
});
