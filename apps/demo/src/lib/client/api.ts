import type { MetricsPatch, RunMetrics } from "@/lib/analytics";
import type { RunConfig, RunMode } from "@/lib/domain";
import type {
  CostRates,
  HealthDto,
  PublicConfig,
  RunDto,
  RunEventDto,
  SpeakerDto,
} from "./types";

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly details?: unknown,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

export async function api<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, {
    ...init,
    headers: {
      ...(init?.body ? { "Content-Type": "application/json" } : {}),
      ...init?.headers,
    },
    cache: "no-store",
  });
  const body = (await response.json().catch(() => null)) as
    | (T & {
        error?: string;
        errors?: Record<string, string>;
        details?: unknown;
      })
    | null;
  if (!response.ok) {
    throw new ApiError(
      body?.error ?? `Request failed (${response.status})`,
      response.status,
      body,
    );
  }
  return body as T;
}

export interface RunPatch {
  status?: "recording" | "uploading" | "processing" | "failed" | "cancelled";
  sapRecordingId?: string;
  sapJobId?: string;
  metrics?: MetricsPatch;
  error?: string | null;
  submittedAt?: string;
  event?: { type: string; at?: string; data?: Record<string, unknown> };
}

export const getConfig = () => api<PublicConfig>("/api/config");
export const getHealth = () => api<HealthDto>("/api/health");
export const getRuns = () => api<{ runs: RunDto[] }>("/api/runs");
export const getRun = (id: string) =>
  api<{ run: RunDto; events: RunEventDto[] }>(`/api/runs/${id}`);

/** Keep an active browser capture/upload from being swept as abandoned. */
export function startRunHeartbeat(id: string, intervalMs = 15_000): () => void {
  const timer = window.setInterval(() => {
    void patchRun(id, {}).catch(() => undefined);
  }, intervalMs);
  return () => window.clearInterval(timer);
}

export const createRun = (input: { title?: string; config: RunConfig }) =>
  api<{ run: RunDto }>("/api/runs", {
    method: "POST",
    body: JSON.stringify(input),
  });

export const patchRun = (id: string, patch: RunPatch) =>
  api<{ run: RunDto; events: RunEventDto[] }>(`/api/runs/${id}`, {
    method: "PATCH",
    body: JSON.stringify(patch),
  });

export const submitJob = (
  id: string,
  input: { audioId: string; recordingId?: string; metrics?: MetricsPatch },
) =>
  api<{ run: RunDto; events: RunEventDto[] }>(`/api/runs/${id}/job`, {
    method: "POST",
    body: JSON.stringify(input),
  });

export const getRates = () => api<{ rates: CostRates }>("/api/settings");
export const saveRates = (rates: CostRates) =>
  api<{ rates: CostRates }>("/api/settings", {
    method: "PUT",
    body: JSON.stringify(rates),
  });

export const getSpeakers = () =>
  api<{ speakers: SpeakerDto[] }>("/api/speakers");
export const rememberSpeaker = (input: {
  id: string;
  externalId: string;
  displayName?: string | null;
  candidateNames?: string[];
  sampleCount?: number;
}) =>
  api<{ speaker: SpeakerDto }>("/api/speakers", {
    method: "POST",
    body: JSON.stringify(input),
  });
export const updateSpeakerDirectory = (id: string, sampleCount: number) =>
  api<{ speaker: SpeakerDto }>(`/api/speakers/${id}`, {
    method: "PATCH",
    body: JSON.stringify({ sampleCount }),
  });
export const forgetSpeaker = (id: string) =>
  api<{ ok: true }>(`/api/speakers/${id}`, { method: "DELETE" });

export const RUN_MODE_OPTIONS: { value: RunMode; label: string }[] = [
  { value: "live", label: "Live" },
  { value: "record-upload", label: "Record then process" },
  { value: "file-upload", label: "Upload file" },
];

export type { RunMetrics };
