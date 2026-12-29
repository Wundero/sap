import { createSapClient, type TranscribePolicy } from "@sam-audio/server-sdk";
import { addRunEvent, getRun, saveReconciledRun, updateRunProgress } from "../db/runs";
import type { RunRow } from "../db/schema";
import { reconcileRun, type SapGateway } from "./reconcile";

export interface SapEnv {
  baseUrl: string;
  apiKey: string;
}

export function sapEnv(): SapEnv {
  return {
    baseUrl: (process.env.SAP_BASE_URL ?? "http://localhost:8080").replace(/\/+$/, ""),
    apiKey: process.env.SAP_API_KEY ?? "",
  };
}

function client() {
  const { baseUrl, apiKey } = sapEnv();
  return createSapClient({ baseUrl, credential: apiKey, timeoutMs: 15_000, retry: { maxAttempts: 2 } });
}

export const sapGateway: SapGateway = {
  async createJob(audioId: string, policy: TranscribePolicy) {
    const created = await client().jobs.create({ audio_id: audioId, policy });
    return { id: created.id };
  },
  getRecording(id) {
    return client().recordings.get(id);
  },
  getTranscript(id) {
    return client().recordings.transcript(id);
  },
  getJob(id) {
    return client().jobs.get(id);
  },
  async getHealth() {
    const result = await client().request<{ status?: string }>("GET", "/health");
    return { ok: true, status: result.status ?? "ok" };
  },
};

export function isReconcilable(run: Pick<RunRow, "status">): boolean {
  return run.status === "queued" || run.status === "processing";
}

/** Reconcile one saved run with SAP, recording transitions and preserving errors. */
export async function reconcileStoredRun(
  run: RunRow,
  gateway: SapGateway = sapGateway,
): Promise<RunRow> {
  const result = await reconcileRun(run, gateway);
  if (result.changed) {
    await saveReconciledRun(run.id, {
      status: result.status,
      ...(result.transcript !== undefined ? { transcript: result.transcript } : {}),
      ...(result.error !== undefined ? { error: result.error } : {}),
      ...(result.completedAt !== undefined ? { completedAt: result.completedAt } : {}),
    });
  } else if (result.error !== undefined && result.error !== run.error) {
    await updateRunProgress(run.id, { error: result.error });
  }

  for (const event of result.events) {
    if (event.type === "sync_error" && run.error === result.error) continue;
    await addRunEvent(run.id, { type: event.type, at: event.at, data: event.data });
  }
  return (await getRun(run.id)) ?? run;
}
