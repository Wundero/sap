import type { RunMetrics } from "@/lib/analytics";
import type { CostRates } from "@/lib/analytics";
import type { RunConfig, RunMode, RunStatus } from "@/lib/domain";

export interface RunDto {
  id: string;
  title: string | null;
  mode: RunMode;
  config: RunConfig;
  status: RunStatus;
  sapRecordingId: string | null;
  sapJobId: string | null;
  sapAudioId: string | null;
  transcript: unknown;
  metrics: RunMetrics;
  error: string | null;
  createdAt: string;
  updatedAt: string;
  submittedAt: string | null;
  completedAt: string | null;
}

export interface RunEventDto {
  id: number;
  runId: string;
  type: string;
  at: string;
  data: Record<string, unknown>;
}

export interface SpeakerDto {
  id: string;
  externalId: string;
  displayName: string | null;
  candidateNames: string[];
  sampleCount: number;
  createdAt: string;
  updatedAt: string;
}

export interface ModelInfo {
  id: string;
  name: string;
  languages: string[];
  sizeBytes?: number;
  streaming: boolean;
}

export interface PublicConfig {
  sapBaseUrl: string;
  sapApiKey: string;
  models: ModelInfo[];
}

export interface HealthDto {
  ok: boolean;
  sapBaseUrl: string;
  authConfigured: boolean;
  status?: string;
  error?: string;
}

export type { CostRates, RunMetrics };
