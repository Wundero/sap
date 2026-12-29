import { createSapClient, type TranscribePolicy } from "@sam-audio/server-sdk";
import {
  addRunEvent,
  getRun,
  saveReconciledRun,
  updateRunProgress,
} from "../db/runs";
import type { RunRow } from "../db/schema";
import { reconcileRun, type SapGateway } from "./reconcile";

export interface SapEnv {
  baseUrl: string;
  browserUrl: string;
  apiKey: string;
}

export function sapEnv(): SapEnv {
  const baseUrl = (process.env.SAP_BASE_URL ?? "http://localhost:8080").replace(
    /\/+$/,
    "",
  );
  return {
    baseUrl,
    browserUrl: (process.env.SAP_BROWSER_URL ?? baseUrl).replace(/\/+$/, ""),
    apiKey: process.env.SAP_API_KEY ?? "",
  };
}

function client() {
  const { baseUrl, apiKey } = sapEnv();
  return createSapClient({
    baseUrl,
    credential: apiKey,
    timeoutMs: 15_000,
    retry: { maxAttempts: 2 },
  });
}

export const sapGateway: SapGateway = {
  async createJob(audioId: string, policy: TranscribePolicy, idempotencyKey?: string) {
    const created = await client().jobs.create(
      { audio_id: audioId, policy },
      idempotencyKey ? { idempotencyKey } : {},
    );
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
    const response = await client().requestRaw("GET", "/health");
    if (!response.ok)
      throw new Error(`SAP health failed with HTTP ${response.status}`);
    const text = (await response.text()).trim();
    return { ok: true, status: text || "ok" };
  },
};

export function isReconcilable(
  run: Pick<RunRow, "status" | "sapRecordingId">,
): boolean {
  if (run.status === "queued" || run.status === "processing") return true;
  // A tab can disappear after SAP finalized but before the client PATCHed processing.
  return (
    (run.status === "recording" || run.status === "uploading") &&
    run.sapRecordingId !== null
  );
}

const inFlight = new Map<string, Promise<RunRow>>();

/** Reconcile one saved run with SAP, recording transitions and preserving errors. */
export function reconcileStoredRun(
  run: RunRow,
  gateway: SapGateway = sapGateway,
): Promise<RunRow> {
  const existing = inFlight.get(run.id);
  if (existing) return existing;

  const task = (async () => {
    // Another request may have finalized the run before this call acquired the slot.
    const current = (await getRun(run.id)) ?? run;
    if (!isReconcilable(current)) return current;

    const result = await reconcileRun(current, gateway);
    if (result.changed) {
      await saveReconciledRun(current.id, {
        status: result.status,
        ...(result.transcript !== undefined
          ? { transcript: result.transcript }
          : {}),
        ...(result.error !== undefined ? { error: result.error } : {}),
        ...(result.completedAt !== undefined
          ? { completedAt: result.completedAt }
          : {}),
      });
    } else if (result.error !== undefined && result.error !== current.error) {
      await updateRunProgress(current.id, { error: result.error });
    }

    for (const event of result.events) {
      if (event.type === "sync_error" && current.error === result.error)
        continue;
      await addRunEvent(current.id, {
        type: event.type,
        at: event.at,
        data: event.data,
      });
    }
    return (await getRun(current.id)) ?? current;
  })();

  const clear = () => {
    if (inFlight.get(run.id) === task) inFlight.delete(run.id);
  };
  inFlight.set(run.id, task);
  void task.then(clear, clear);
  return task;
}
