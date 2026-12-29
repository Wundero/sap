import { NextResponse } from "next/server";
import { getSettings, saveSettings } from "@/lib/db/runs";
import { costRatesSchema } from "@/lib/schemas";

export const dynamic = "force-dynamic";

export async function GET() {
  return NextResponse.json({ rates: await getSettings() });
}

export async function PUT(request: Request) {
  const parsed = costRatesSchema.safeParse(
    await request.json().catch(() => null),
  );
  if (!parsed.success) {
    return NextResponse.json(
      { error: "Invalid rates", details: parsed.error.flatten() },
      { status: 400 },
    );
  }
  const rates = await saveSettings(parsed.data);
  return NextResponse.json({ rates });
}
