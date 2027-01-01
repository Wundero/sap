import { NextResponse } from "next/server";
import { buildCsvQuery, canAccessExport, isExportKind } from "@/lib/reporting";
import { resolvePanelSession } from "@/lib/server/session";
import { describeAdminError, fetchReportCsv } from "@/lib/server/reporting";

export const dynamic = "force-dynamic";

const noStore = { "Cache-Control": "no-store" };

export async function GET(
  request: Request,
  context: { params: Promise<{ kind: string }> },
): Promise<Response> {
  const { kind } = await context.params;
  if (!isExportKind(kind)) {
    return NextResponse.json({ error: "not_found" }, { status: 404, headers: noStore });
  }
  const state = await resolvePanelSession(request.headers);
  if (state.status === "unauthenticated") {
    return NextResponse.json({ error: "unauthenticated" }, { status: 401, headers: noStore });
  }
  if (state.status === "denied") {
    return NextResponse.json({ error: state.reason }, { status: 403, headers: noStore });
  }
  if (!canAccessExport(state.role, kind)) {
    return NextResponse.json({ error: "forbidden" }, { status: 403, headers: noStore });
  }
  const query = buildCsvQuery(kind, new URL(request.url).searchParams);
  try {
    const upstream = await fetchReportCsv(state, kind, query);
    return new Response(upstream.body, {
      status: 200,
      headers: {
        ...noStore,
        "content-type":
          upstream.headers.get("content-type") ?? "text/csv; charset=utf-8",
        "content-disposition":
          upstream.headers.get("content-disposition") ??
          `attachment; filename="${kind}.csv"`,
      },
    });
  } catch (error) {
    return new Response(describeAdminError(error), {
      status: 502,
      headers: { ...noStore, "content-type": "text/plain; charset=utf-8" },
    });
  }
}
