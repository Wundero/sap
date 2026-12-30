import { NextResponse } from "next/server";
import {
  addRunEvent,
  failStaleRuns,
  getRun,
  getRunEvents,
  updateRunProgress,
  type RunProgressPatch,
} from "@/lib/db/runs";
import { isTerminal } from "@/lib/domain";
import { runProgressPatchSchema } from "@/lib/schemas";
import { isReconcilable, reconcileStoredRun } from "@/lib/server/sap";

export const dynamic = "force-dynamic";

export async function GET(
  _request: Request,
  context: { params: Promise<{ id: string }> },
) {
  const { id } = await context.params;
  let run = await getRun(id);
  if (!run)
    return NextResponse.json({ error: "Run not found" }, { status: 404 });
  if (isReconcilable(run)) {
    run = await reconcileStoredRun(run).catch(() => run);
  }
  await failStaleRuns();
  run = (await getRun(id)) ?? run;
  return NextResponse.json({ run, events: await getRunEvents(id) });
}

export async function PATCH(
  request: Request,
  context: { params: Promise<{ id: string }> },
) {
  const { id } = await context.params;
  const current = await getRun(id);
  if (!current)
    return NextResponse.json({ error: "Run not found" }, { status: 404 });

  const parsed = runProgressPatchSchema.safeParse(
    await request.json().catch(() => null),
  );
  if (!parsed.success) {
    return NextResponse.json(
      { error: "Invalid run update", details: parsed.error.flatten() },
      { status: 400 },
    );
  }
  if (isTerminal(current.status)) {
    return NextResponse.json(
      { error: "Run is already complete" },
      { status: 409 },
    );
  }

  const body = parsed.data;
  const acceptedBySap =
    current.sapJobId !== null ||
    current.status === "queued" ||
    current.status === "processing";
  if (
    acceptedBySap &&
    (body.status === "failed" || body.status === "cancelled")
  ) {
    return NextResponse.json(
      {
        error:
          "SAP already accepted this work; it cannot be failed or cancelled from the browser",
      },
      { status: 409 },
    );
  }

  const patch: RunProgressPatch = {};
  if (body.status !== undefined) patch.status = body.status;
  if (body.sapRecordingId !== undefined)
    patch.sapRecordingId = body.sapRecordingId;
  if (body.sapJobId !== undefined) patch.sapJobId = body.sapJobId;
  if (body.metrics !== undefined) patch.metrics = body.metrics;
  if (body.error !== undefined) patch.error = body.error;
  if (body.submittedAt !== undefined) patch.submittedAt = body.submittedAt;
  if (
    body.status === "processing" &&
    current.submittedAt === null &&
    patch.submittedAt === undefined
  ) {
    patch.submittedAt = new Date();
  }
  if (
    (body.status === "failed" || body.status === "cancelled") &&
    current.completedAt === null
  ) {
    patch.completedAt = new Date();
  }

  const run = await updateRunProgress(id, patch);
  if (!run)
    return NextResponse.json({ error: "Run not found" }, { status: 404 });

  if (body.event) {
    await addRunEvent(id, {
      type: body.event.type,
      at: body.event.at,
      data: body.event.data,
    });
  } else if (body.status) {
    await addRunEvent(id, { type: `client_${body.status}`, data: {} });
  }

  return NextResponse.json({ run, events: await getRunEvents(id) });
}
