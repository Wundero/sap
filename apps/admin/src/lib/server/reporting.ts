import "server-only";

import { operations } from "@sam-audio/admin-sdk";
import { EXPORT_OPERATIONS, type ExportKind } from "../reporting";
import { adminAuthHeaders } from "./admin-client-core";
import { readCredentialMap } from "./credentials-policy";
import { readAdminEnv } from "./env";
import type { AuthorizedPanelSession } from "./session";

export type Loaded<T> =
  | { ok: true; data: T }
  | { ok: false; error: string };

export function describeAdminError(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  const status = /HTTP (\d{3})/.exec(message)?.[1];
  if (status === "401" || status === "403") {
    return "Your panel role is not authorized for this report. The admin API enforces access.";
  }
  if (status === "400") {
    return "The admin API rejected these filters. Check the values and try again.";
  }
  if (/fetch failed|ECONNREFUSED|ENOTFOUND/i.test(message)) {
    return "Could not reach the SAP admin API. Try again.";
  }
  return "Could not load this report from the SAP admin API. Try again.";
}

export async function loadReport<T>(loader: () => Promise<T>): Promise<Loaded<T>> {
  try {
    return { ok: true, data: await loader() };
  } catch (error) {
    return { ok: false, error: describeAdminError(error) };
  }
}

export async function loadAllReport<
  P extends { next_cursor?: string | null },
  T,
>(
  load: (cursor: string | undefined) => Promise<P>,
  pick: (page: P) => T[],
): Promise<Loaded<T[]>> {
  try {
    const items: T[] = [];
    let cursor: string | undefined;
    for (let page = 0; page < 1000; page += 1) {
      const result = await load(cursor);
      items.push(...pick(result));
      const next = result.next_cursor ?? null;
      if (!next) return { ok: true, data: items };
      if (next === cursor) throw new Error("Pagination cursor did not advance");
      cursor = next;
    }
    throw new Error("Too many result pages");
  } catch (error) {
    return { ok: false, error: describeAdminError(error) };
  }
}

/**
 * Download CSV through the same role-scoped credential and reported actor as
 * the generated admin client. The generated JSON client cannot parse text/csv.
 */
export async function fetchReportCsv(
  session: AuthorizedPanelSession,
  kind: ExportKind,
  query: URLSearchParams,
  options: { fetchImpl?: typeof fetch; env?: NodeJS.ProcessEnv } = {},
): Promise<Response> {
  const env = readAdminEnv(options.env);
  const headers = adminAuthHeaders({
    credentials: readCredentialMap(options.env),
    role: session.role,
    actor: session.subject,
  });
  const operation = operations[EXPORT_OPERATIONS[kind]];
  const search = query.toString();
  const url = `${env.sapBaseUrl.replace(/\/+$/, "")}${operation.path}${search ? `?${search}` : ""}`;
  const fetchImpl = options.fetchImpl ?? fetch;
  const response = await fetchImpl(url, {
    method: "GET",
    headers,
    cache: "no-store",
  });
  if (!response.ok) {
    void response.body?.cancel().catch(() => undefined);
    throw new Error(`SAP returned HTTP ${response.status}`);
  }
  return response;
}
