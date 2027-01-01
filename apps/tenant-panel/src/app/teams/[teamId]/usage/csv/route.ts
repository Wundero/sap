import { NextResponse } from "next/server";
import { getDb } from "@/lib/server/db";
import { panelErrorMessage, requireTeamSap } from "@/lib/server/panel-api";
import { parseReportQuery } from "@/lib/server/reporting";
import { resolveSession } from "@/lib/server/session";
import { getTeamMembership } from "@/lib/server/teams";

export const dynamic = "force-dynamic";

export async function GET(
  request: Request,
  context: { params: Promise<{ teamId: string }> },
) {
  const user = await resolveSession(request.headers);
  if (!user) {
    return NextResponse.json({ error: "unauthorized" }, { status: 401 });
  }
  const { teamId } = await context.params;
  const membership = await getTeamMembership(getDb(), user.id, teamId);
  if (!membership) {
    return NextResponse.json({ error: "not found" }, { status: 404 });
  }
  const url = new URL(request.url);
  const record: Record<string, string | string[]> = {};
  for (const key of new Set(url.searchParams.keys())) {
    const values = url.searchParams.getAll(key);
    record[key] = values.length > 1 ? values : values[0]!;
  }
  const { view, query } = parseReportQuery(record);
  try {
    const { client } = await requireTeamSap(user.id, teamId, "view");
    const response =
      view === "costs"
        ? await client.reporting.costsCsv(query)
        : await client.reporting.usageCsv(query);
    return new Response(await response.text(), {
      status: 200,
      headers: {
        "content-type":
          response.headers.get("content-type") ?? "text/csv; charset=utf-8",
        "content-disposition":
          response.headers.get("content-disposition") ??
          `attachment; filename="${view}.csv"`,
        ...(response.headers.get("x-sap-next-cursor")
          ? { "x-sap-next-cursor": response.headers.get("x-sap-next-cursor")! }
          : {}),
        "cache-control": "no-store",
      },
    });
  } catch (error) {
    return NextResponse.json(
      { error: panelErrorMessage(error) },
      { status: 502 },
    );
  }
}
