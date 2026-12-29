import type {
  Job,
  Recording,
  RecordingTranscript,
  TranscribePolicy,
} from "@sam-audio/server-sdk";
import { isTerminal, type RunStatus } from "../domain";
import type { RunEventRow, RunRow } from "../db/schema";

export interface SapGateway {
  createJob(audioId: string, policy: TranscribePolicy, idempotencyKey?: string): Promise<{ id: string }>;
  getRecording(id: string): Promise<Recording>;
  getTranscript(id: string): Promise<RecordingTranscript>;
  getJob(id: string): Promise<Job>;
  getHealth(): Promise<{ ok: boolean; status?: string }>;
}

export type ReconcileableRun = Pick<
  RunRow,
  "id" | "status" | "sapRecordingId" | "sapJobId"
>;

export interface ReconcileEvent {
  type: string;
  at: Date;
  data?: Record<string, unknown>;
}

export interface ReconcileResult {
  changed: boolean;
  status: RunStatus;
  transcript?: unknown;
  error?: string | null;
  completedAt?: Date;
  events: ReconcileEvent[];
}

function unchanged(run: ReconcileableRun, error?: string): ReconcileResult {
  return {
    changed: false,
    status: run.status,
    ...(error !== undefined ? { error } : {}),
    events:
      error === undefined
        ? []
        : [{ type: "sync_error", at: new Date(), data: { message: error } }],
  };
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Read authoritative SAP state for a non-terminal run. Terminal runs are never
 * revisited, and a failed SAP read leaves the saved run and snapshot in place.
 */
export async function reconcileRun(
  run: ReconcileableRun,
  gateway: SapGateway,
  now: Date = new Date(),
): Promise<ReconcileResult> {
  if (isTerminal(run.status))
    return { changed: false, status: run.status, events: [] };
  if (!run.sapRecordingId && !run.sapJobId)
    return { changed: false, status: run.status, events: [] };

  try {
    if (run.sapRecordingId) {
      const recording = await gateway.getRecording(run.sapRecordingId);
      if (recording.status === "ready" || recording.status === "partial") {
        const transcript = await gateway.getTranscript(run.sapRecordingId);
        const status: RunStatus =
          recording.status === "ready" ? "ready" : "partial";
        return {
          changed: true,
          status,
          transcript,
          error: null,
          completedAt: now,
          events: [{ type: "final_ready", at: now, data: { status } }],
        };
      }
      if (recording.status === "failed") {
        return {
          changed: true,
          status: "failed",
          error: "SAP final processing failed",
          completedAt: now,
          events: [{ type: "failed", at: now, data: { source: "recording" } }],
        };
      }
      // An active browser capture/upload can be reconciled without advancing it.
      if (recording.status === "recording" && run.status === "recording") {
        return { changed: false, status: run.status, error: null, events: [] };
      }
      if (recording.status === "uploading" && run.status === "uploading") {
        return { changed: false, status: run.status, error: null, events: [] };
      }
      if (run.status === "processing" && recording.status !== "queued") {
        return { changed: false, status: run.status, error: null, events: [] };
      }
      const processing: RunStatus =
        recording.status === "queued" ? "queued" : "processing";
      if (processing === run.status)
        return { changed: false, status: run.status, error: null, events: [] };
      return {
        changed: true,
        status: processing,
        events: [
          {
            type: "processing_observed",
            at: now,
            data: { remoteStatus: recording.status },
          },
        ],
      };
    }

    const job = await gateway.getJob(run.sapJobId as string);
    if (job.status === "failed") {
      return {
        changed: true,
        status: "failed",
        error: job.error ?? "SAP job failed",
        completedAt: now,
        events: [{ type: "failed", at: now, data: { source: "job" } }],
      };
    }
    if (job.status === "succeeded") {
      return {
        changed: run.status !== "ready",
        status: "ready",
        error: "SAP job succeeded without a linked recording transcript",
        completedAt: now,
        events: [
          {
            type: "final_ready",
            at: now,
            data: { status: "ready", transcript: false },
          },
        ],
      };
    }
    const next: RunStatus = job.status === "running" ? "processing" : "queued";
    if (next === run.status)
      return { changed: false, status: run.status, error: null, events: [] };
    return {
      changed: true,
      status: next,
      events: [
        {
          type: "processing_observed",
          at: now,
          data: { remoteStatus: job.status },
        },
      ],
    };
  } catch (error) {
    return unchanged(run, errorMessage(error));
  }
}

export type RunWithEvents = { run: RunRow; events: RunEventRow[] };
