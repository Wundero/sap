import { NextResponse } from "next/server";
import { builtInModels } from "@sam-audio/client-sdk";
import { sapEnv } from "@/lib/server/sap";

export const dynamic = "force-dynamic";

export function GET() {
  const { baseUrl, apiKey } = sapEnv();
  const models = builtInModels().map((model) => ({
    id: model.id,
    name: model.name,
    languages: model.languages,
    sizeBytes: model.sizeBytes,
    streaming: model.capabilities.streaming,
  }));
  return NextResponse.json(
    { sapBaseUrl: baseUrl, sapApiKey: apiKey, models },
    { headers: { "Cache-Control": "no-store" } },
  );
}
