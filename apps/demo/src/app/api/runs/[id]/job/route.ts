import { NextResponse } from "next/server";
import {
  addRunEvent,
  getRun,
  getRunEvents,
  updateRunProgress,
} from "@/lib/db/runs";
import { buildPolicy, isTerminal } from "@/lib/domain";
import { createJobSchema } from "@/lib/schemas";
import { sapGateway } from "@/lib/server/sap";

export const dynamic = "force-dynamic";

export async function POST(
  request: Request,
  context: { params: Promise<{ id: string }> },
) {
  const { id } = await context.params;
  const run = await getRun(id);
  if (!run)
    return NextResponse.json({ error: "Run not found" }, { status: 404 });
  if (isTerminal(run.status)) {
    return NextResponse.json(
      { error: "Run is already complete" },
      { status: 409 },
    );
  }

  const parsed = createJobSchema.safeParse(
    await request.json().catch(() => null),
  );
  if (!parsed.success) {
    return NextResponse.json(
      { error: "Invalid job submission", details: parsed.error.flatten() },
      { status: 400 },
    );
  }
  const { audioId, recordingId, metrics } = parsed.data;

  if (run.sapJobId) {
    if (run.sapAudioId !== audioId) {
      return NextResponse.json(
        { error: "Run already has a job for different audio" },
        { status: 409 },
      );
    }
    return NextResponse.json({ run, events: await getRunEvents(id) });
  }

  let jobId: string;
  try {
    const created = await sapGateway.createJob(
      audioId,
      buildPolicy(run.config),
      `run-${id}`,
    );
    jobId = created.id;
  } catch (error) {
    return NextResponse.json(
      {
        error:
          error instanceof Error ? error.message : "Failed to create SAP job",
      },
      { status: 502 },
    );
  }

  const updated = await updateRunProgress(id, {
    status: "queued",
    sapJobId: jobId,
    sapAudioId: audioId,
    ...(recordingId ? { sapRecordingId: recordingId } : {}),
    ...(metrics ? { metrics } : {}),
    submittedAt: new Date(),
  });
  await addRunEvent(id, { type: "submitted", data: { jobId, audioId } });
  return NextResponse.json({ run: updated, events: await getRunEvents(id) });
}
