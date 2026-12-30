import { and, asc, desc, eq, inArray, isNull, lt } from "drizzle-orm";
import { mergeMetrics, type CostRates, type MetricsPatch } from "../analytics";
import type { RunConfig, RunStatus } from "../domain";
import { getDb } from "./index";
import {
  runEvents,
  runs,
  settings,
  speakers,
  type RunEventRow,
  type RunRow,
  type SpeakerRow,
} from "./schema";

export const DEFAULT_COST_RATES: CostRates = {
  currency: "USD",
  finalAudioMinute: null,
  liveAudioMinute: null,
  localDraftMinute: null,
};

const COST_RATES_KEY = "cost_rates";

export interface CreateRunInput {
  title?: string;
  config: RunConfig;
  status?: RunStatus;
}

export interface RunProgressPatch {
  status?: RunStatus;
  sapRecordingId?: string;
  sapJobId?: string;
  sapAudioId?: string;
  metrics?: MetricsPatch;
  error?: string | null;
  submittedAt?: Date;
  completedAt?: Date | null;
}

export async function createRun(input: CreateRunInput): Promise<RunRow> {
  const [row] = await getDb()
    .insert(runs)
    .values({
      title: input.title ?? null,
      mode: input.config.mode,
      config: input.config,
      status: input.status ?? "preparing",
      metrics: {},
      updatedAt: new Date(),
    })
    .returning();
  if (!row) throw new Error("failed to create run");
  return row;
}

export async function getRun(id: string): Promise<RunRow | undefined> {
  const [row] = await getDb()
    .select()
    .from(runs)
    .where(eq(runs.id, id))
    .limit(1);
  return row;
}

export async function listRuns(limit = 100): Promise<RunRow[]> {
  return getDb().select().from(runs).orderBy(desc(runs.createdAt)).limit(limit);
}

export async function updateRunProgress(
  id: string,
  patch: RunProgressPatch,
): Promise<RunRow | undefined> {
  const current = await getRun(id);
  if (!current) return undefined;

  const values: Partial<typeof runs.$inferInsert> = { updatedAt: new Date() };
  if (patch.status !== undefined) values.status = patch.status;
  if (patch.sapRecordingId !== undefined)
    values.sapRecordingId = patch.sapRecordingId;
  if (patch.sapJobId !== undefined) values.sapJobId = patch.sapJobId;
  if (patch.sapAudioId !== undefined) values.sapAudioId = patch.sapAudioId;
  if (patch.metrics !== undefined)
    values.metrics = mergeMetrics(current.metrics, patch.metrics);
  if (patch.error !== undefined) values.error = patch.error;
  if (patch.submittedAt !== undefined) values.submittedAt = patch.submittedAt;
  if (patch.completedAt !== undefined) values.completedAt = patch.completedAt;

  const [row] = await getDb()
    .update(runs)
    .set(values)
    .where(eq(runs.id, id))
    .returning();
  return row;
}

export interface ReconciledPatch {
  status: RunStatus;
  transcript?: unknown;
  error?: string | null;
  completedAt?: Date | null;
  metrics?: MetricsPatch;
}

export async function saveReconciledRun(
  id: string,
  patch: ReconciledPatch,
): Promise<RunRow | undefined> {
  const current = await getRun(id);
  if (!current) return undefined;
  const values: Partial<typeof runs.$inferInsert> = {
    status: patch.status,
    updatedAt: new Date(),
  };
  if (patch.transcript !== undefined) values.transcript = patch.transcript;
  if (patch.error !== undefined) values.error = patch.error;
  if (patch.completedAt !== undefined) values.completedAt = patch.completedAt;
  if (patch.metrics !== undefined)
    values.metrics = mergeMetrics(current.metrics, patch.metrics);
  const [row] = await getDb()
    .update(runs)
    .set(values)
    .where(eq(runs.id, id))
    .returning();
  return row;
}

export interface NewRunEvent {
  type: string;
  at?: Date | string;
  data?: Record<string, unknown>;
}

export async function addRunEvent(
  runId: string,
  event: NewRunEvent,
): Promise<RunEventRow> {
  const at = event.at === undefined ? new Date() : new Date(event.at);
  const [row] = await getDb()
    .insert(runEvents)
    .values({
      runId,
      type: event.type,
      at: Number.isNaN(at.getTime()) ? new Date() : at,
      data: event.data ?? {},
    })
    .returning();
  if (!row) throw new Error("failed to add run event");
  return row;
}

export async function getRunEvents(runId: string): Promise<RunEventRow[]> {
  return getDb()
    .select()
    .from(runEvents)
    .where(eq(runEvents.runId, runId))
    .orderBy(asc(runEvents.at), asc(runEvents.id));
}

export async function deleteRun(id: string): Promise<void> {
  await getDb().delete(runs).where(eq(runs.id, id));
}

/**
 * A browser-only capture/upload that never reached an SAP job is abandoned once
 * it has been silent for long enough that no ordinary run could still be active.
 */
export async function failStaleRuns(
  maxAgeMs = 30 * 60 * 1000,
): Promise<number> {
  const now = new Date();
  const cutoff = new Date(now.getTime() - maxAgeMs);
  const stale = await getDb()
    .select()
    .from(runs)
    .where(
      and(
        inArray(runs.status, ["preparing", "recording", "uploading"]),
        isNull(runs.sapJobId),
        lt(runs.updatedAt, cutoff),
      ),
    );
  for (const run of stale) {
    const message =
      "Browser capture or upload was interrupted before submission";
    await getDb()
      .update(runs)
      .set({
        status: "failed",
        error: message,
        completedAt: now,
        updatedAt: now,
      })
      .where(eq(runs.id, run.id));
    await addRunEvent(run.id, {
      type: "failed",
      at: now,
      data: { reason: "stale_before_submission" },
    });
  }
  return stale.length;
}

export async function getSettings(): Promise<CostRates> {
  const [row] = await getDb()
    .select()
    .from(settings)
    .where(eq(settings.key, COST_RATES_KEY))
    .limit(1);
  if (!row) return { ...DEFAULT_COST_RATES };
  const value = row.value as Partial<CostRates>;
  return {
    currency:
      typeof value.currency === "string" && value.currency.length === 3
        ? value.currency
        : "USD",
    finalAudioMinute:
      typeof value.finalAudioMinute === "number"
        ? value.finalAudioMinute
        : null,
    liveAudioMinute:
      typeof value.liveAudioMinute === "number" ? value.liveAudioMinute : null,
    localDraftMinute:
      typeof value.localDraftMinute === "number"
        ? value.localDraftMinute
        : null,
  };
}

export async function saveSettings(rates: CostRates): Promise<CostRates> {
  await getDb()
    .insert(settings)
    .values({ key: COST_RATES_KEY, value: rates })
    .onConflictDoUpdate({ target: settings.key, set: { value: rates } });
  return rates;
}

export interface SpeakerMeta {
  id: string;
  externalId: string;
  displayName?: string | null;
  candidateNames?: string[];
  sampleCount?: number;
}

export async function upsertSpeaker(meta: SpeakerMeta): Promise<SpeakerRow> {
  const now = new Date();
  const values = {
    id: meta.id,
    externalId: meta.externalId,
    displayName: meta.displayName ?? null,
    candidateNames: meta.candidateNames ?? [],
    sampleCount: meta.sampleCount ?? 0,
    updatedAt: now,
  };
  const [row] = await getDb()
    .insert(speakers)
    .values(values)
    .onConflictDoUpdate({
      target: speakers.id,
      set: {
        externalId: values.externalId,
        displayName: values.displayName,
        candidateNames: values.candidateNames,
        updatedAt: now,
        ...(meta.sampleCount !== undefined
          ? { sampleCount: meta.sampleCount }
          : {}),
      },
    })
    .returning();
  if (!row) throw new Error("failed to save speaker");
  return row;
}

export async function listSpeakers(): Promise<SpeakerRow[]> {
  return getDb()
    .select()
    .from(speakers)
    .orderBy(asc(speakers.displayName), asc(speakers.createdAt));
}

export async function deleteSpeakerRow(id: string): Promise<void> {
  await getDb().delete(speakers).where(eq(speakers.id, id));
}

export async function updateSpeakerSampleCount(
  id: string,
  sampleCount: number,
): Promise<SpeakerRow | undefined> {
  const [row] = await getDb()
    .update(speakers)
    .set({ sampleCount, updatedAt: new Date() })
    .where(eq(speakers.id, id))
    .returning();
  return row;
}
