import "server-only";

import type { ReportGroup, ReportStep, UsageQuery } from "@sam-audio/server-sdk";
import { REPORT_GROUPS, REPORT_STEPS } from "../constants";

export type ReportView = "usage" | "costs";

export interface ParsedReportQuery {
  view: ReportView;
  query: UsageQuery;
  groupBy: ReportGroup[];
  step: ReportStep;
}

type SearchParamsRecord = Record<string, string | string[] | undefined>;

function first(
  params: SearchParamsRecord,
  key: string,
): string | undefined {
  const value = params[key];
  if (Array.isArray(value)) return value[0];
  return value;
}

function all(params: SearchParamsRecord, key: string): string[] {
  const value = params[key];
  if (Array.isArray(value)) return value;
  return value ? [value] : [];
}

function normalizeTime(value: string | undefined): string | undefined {
  const trimmed = value?.trim();
  if (!trimmed) return undefined;
  if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/.test(trimmed)) {
    return new Date(`${trimmed}:00Z`).toISOString();
  }
  if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}$/.test(trimmed)) {
    return new Date(`${trimmed}Z`).toISOString();
  }
  return trimmed;
}

export function parseReportQuery(
  params: SearchParamsRecord,
): ParsedReportQuery {
  const view: ReportView = first(params, "view") === "costs" ? "costs" : "usage";
  const stepRaw = first(params, "step");
  const step: ReportStep = (REPORT_STEPS as readonly string[]).includes(
    stepRaw ?? "",
  )
    ? (stepRaw as ReportStep)
    : "day";
  const requestedGroups = all(params, "group_by").filter(
    (group): group is ReportGroup =>
      (REPORT_GROUPS as readonly string[]).includes(group),
  );
  const groupBy: ReportGroup[] =
    requestedGroups.length > 0 ? requestedGroups : ["time"];
  const limitRaw = first(params, "limit");
  const limitParsed = limitRaw ? Number(limitRaw) : NaN;
  const limit =
    Number.isInteger(limitParsed) && limitParsed >= 1 && limitParsed <= 1000
      ? limitParsed
      : 100;
  const adjustmentsRaw = first(params, "adjustments_only");
  const query: UsageQuery = {
    from: normalizeTime(first(params, "from")),
    to: normalizeTime(first(params, "to")),
    recordedFrom: normalizeTime(first(params, "recorded_from")),
    recordedTo: normalizeTime(first(params, "recorded_to")),
    appId: first(params, "app_id") || undefined,
    userId: first(params, "user_id") || undefined,
    userReference: first(params, "user_reference") || undefined,
    recordingId: first(params, "recording_id") || undefined,
    resourceType: first(params, "resource_type") || undefined,
    operation: first(params, "operation") || undefined,
    adjustmentsOnly:
      adjustmentsRaw === "1" || adjustmentsRaw === "true" ? true : undefined,
    step,
    groupBy,
    limit,
    cursor: first(params, "cursor") || undefined,
  };
  return { view, query, groupBy, step };
}

export function reportSearchParams(params: SearchParamsRecord): URLSearchParams {
  const search = new URLSearchParams();
  const entries: Array<[string, string]> = [];
  for (const [key, value] of Object.entries(params)) {
    if (Array.isArray(value)) {
      for (const item of value) entries.push([key, item]);
    } else if (value !== undefined) {
      entries.push([key, value]);
    }
  }
  for (const [key, value] of entries) {
    if (value !== "") search.append(key, value);
  }
  return search;
}
