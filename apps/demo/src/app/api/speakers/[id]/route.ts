import { NextResponse } from "next/server";
import { deleteSpeakerRow, updateSpeakerSampleCount } from "@/lib/db/runs";
import { speakerPatchSchema } from "@/lib/schemas";

export const dynamic = "force-dynamic";

export async function PATCH(
  request: Request,
  context: { params: Promise<{ id: string }> },
) {
  const { id } = await context.params;
  const parsed = speakerPatchSchema.safeParse(
    await request.json().catch(() => null),
  );
  if (!parsed.success) {
    return NextResponse.json(
      { error: "Invalid speaker update", details: parsed.error.flatten() },
      { status: 400 },
    );
  }
  const speaker = await updateSpeakerSampleCount(id, parsed.data.sampleCount);
  if (!speaker)
    return NextResponse.json({ error: "Speaker not found" }, { status: 404 });
  return NextResponse.json({ speaker });
}

export async function DELETE(
  _request: Request,
  context: { params: Promise<{ id: string }> },
) {
  const { id } = await context.params;
  await deleteSpeakerRow(id);
  return NextResponse.json({ ok: true });
}
