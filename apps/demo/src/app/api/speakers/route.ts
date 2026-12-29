import { NextResponse } from "next/server";
import { listSpeakers, upsertSpeaker } from "@/lib/db/runs";
import { speakerMetaSchema } from "@/lib/schemas";

export const dynamic = "force-dynamic";

export async function GET() {
  return NextResponse.json({ speakers: await listSpeakers() });
}

export async function POST(request: Request) {
  const parsed = speakerMetaSchema.safeParse(
    await request.json().catch(() => null),
  );
  if (!parsed.success) {
    return NextResponse.json(
      { error: "Invalid speaker", details: parsed.error.flatten() },
      { status: 400 },
    );
  }
  const speaker = await upsertSpeaker(parsed.data);
  return NextResponse.json({ speaker }, { status: 201 });
}
