import { NextResponse } from "next/server";
import { sapEnv, sapGateway } from "@/lib/server/sap";

export const dynamic = "force-dynamic";

export async function GET() {
  const { baseUrl, apiKey } = sapEnv();
  try {
    const health = await sapGateway.getHealth();
    return NextResponse.json({
      ok: true,
      sapBaseUrl: baseUrl,
      authConfigured: apiKey.length > 0,
      status: health.status ?? "ok",
    });
  } catch (error) {
    return NextResponse.json({
      ok: false,
      sapBaseUrl: baseUrl,
      authConfigured: apiKey.length > 0,
      error: error instanceof Error ? error.message : String(error),
    });
  }
}
