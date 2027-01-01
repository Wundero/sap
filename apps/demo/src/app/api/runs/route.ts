import { NextResponse } from "next/server";
import { z } from "zod";
import {
  addRunEvent,
  createRun,
  failStaleRuns,
  listRuns,
  listSpeakers,
} from "@/lib/db/runs";
import {
  runConfigSchema,
  validateRunConfig,
  type RunConfig,
} from "@/lib/domain";
import { isReconcilable, reconcileStoredRun } from "@/lib/server/sap";

export const dynamic = "force-dynamic";

const createRunSchema = z.object({
  title: z.string().trim().max(120).optional(),
  config: runConfigSchema,
});

export async function GET() {
  const initial = await listRuns();
  const active = initial.filter(isReconcilable);
  if (active.length > 0) {
    await Promise.all(
      active.map((run) => reconcileStoredRun(run).catch(() => run)),
    );
  }
  // Reconcile first so SAP-finalized work is never swept as abandoned.
  await failStaleRuns();
  const runs = await listRuns();
  return NextResponse.json({ runs });
}

export async function POST(request: Request) {
  const parsed = createRunSchema.safeParse(
    await request.json().catch(() => null),
  );
  if (!parsed.success) {
    return NextResponse.json(
      { error: "Invalid run configuration", details: parsed.error.flatten() },
      { status: 400 },
    );
  }

  const speakers = await listSpeakers();
  const validated = validateRunConfig(
    parsed.data.config as RunConfig,
    speakers.map((speaker) => speaker.id),
  );
  if (!validated.ok) {
    return NextResponse.json(
      { error: "Invalid run configuration", errors: validated.errors },
      { status: 400 },
    );
  }

  const run = await createRun({
    title: parsed.data.title || undefined,
    config: validated.value,
  });
  await addRunEvent(run.id, { type: "created", data: { mode: run.mode } });
  return NextResponse.json({ run }, { status: 201 });
}
