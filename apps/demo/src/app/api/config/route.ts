import { NextResponse } from "next/server";
import { builtInModels } from "@sam-audio/client-sdk";
import { BROWSER_MODEL_IDS } from "@/lib/models";
import { sapEnv } from "@/lib/server/sap";

export const dynamic = "force-dynamic";

export function GET() {
  const { browserUrl, apiKey } = sapEnv();
  const models = builtInModels()
    .filter((model) =>
      (BROWSER_MODEL_IDS as readonly string[]).includes(model.id),
    )
    .map((model) => ({
      id: model.id,
      name: model.name,
      languages: model.languages,
      sizeBytes: model.sizeBytes,
      streaming: model.capabilities.streaming,
    }));
  return NextResponse.json(
    { sapBaseUrl: browserUrl, sapApiKey: apiKey, models },
    { headers: { "Cache-Control": "no-store" } },
  );
}
