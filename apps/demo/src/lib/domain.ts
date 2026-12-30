import { z } from "zod";
import type { TranscribePolicy } from "@sam-audio/client-sdk";

export const RUN_MODES = ["live", "record-upload", "file-upload"] as const;
export type RunMode = (typeof RUN_MODES)[number];

export const DRAFT_SOURCES = ["server", "local", "none"] as const;
export type DraftSource = (typeof DRAFT_SOURCES)[number];

export const RUN_STATUSES = [
  "preparing",
  "recording",
  "uploading",
  "queued",
  "processing",
  "ready",
  "partial",
  "failed",
  "cancelled",
] as const;
export type RunStatus = (typeof RUN_STATUSES)[number];

export const TERMINAL_STATUSES: readonly RunStatus[] = [
  "ready",
  "partial",
  "failed",
  "cancelled",
];

export interface RunConfig {
  mode: RunMode;
  draftSource: DraftSource;
  localModelId?: string;
  language?: string;
  minSpeakers?: number;
  maxSpeakers?: number;
  speakerIds: string[];
  speakerMatchThreshold?: number;
}

export const runConfigSchema = z.object({
  mode: z.enum(RUN_MODES),
  draftSource: z.enum(DRAFT_SOURCES),
  localModelId: z.string().trim().min(1).max(128).optional(),
  language: z.string().trim().min(1).max(32).optional(),
  minSpeakers: z.number().int().min(1).max(32).optional(),
  maxSpeakers: z.number().int().min(1).max(32).optional(),
  speakerIds: z.array(z.string().min(1).max(512)).max(100).default([]),
  speakerMatchThreshold: z.number().min(0).max(1).optional(),
});

export type ValidationResult =
  | { ok: true; value: RunConfig }
  | { ok: false; errors: Record<string, string> };

export function validateRunConfig(
  input: RunConfig,
  availableSpeakerIds: readonly string[],
): ValidationResult {
  const parsed = runConfigSchema.safeParse(input);
  const errors: Record<string, string> = {};
  if (!parsed.success) {
    for (const issue of parsed.error.issues) {
      const key = issue.path.join(".") || "config";
      errors[key] ??= issue.message;
    }
    return { ok: false, errors };
  }

  const value = parsed.data;
  if (value.mode === "live") {
    if (value.draftSource === "none") {
      errors.draftSource = "Live runs need server or local drafts";
    }
    if (value.draftSource === "local" && !value.localModelId) {
      errors.localModelId = "Choose an on-device model";
    }
  } else {
    if (value.draftSource !== "none") {
      errors.draftSource = "Live drafts are only available for live runs";
    }
    if (value.localModelId) {
      errors.localModelId = "On-device models only draft live runs";
    }
  }

  const available = new Set(availableSpeakerIds);
  if (value.speakerIds.some((id) => !available.has(id))) {
    errors.speakerIds = "One or more selected speakers no longer exist";
  }
  if (
    value.minSpeakers !== undefined &&
    value.maxSpeakers !== undefined &&
    value.minSpeakers > value.maxSpeakers
  ) {
    errors.maxSpeakers = "Maximum speakers must be at least the minimum";
  }

  if (Object.keys(errors).length > 0) return { ok: false, errors };

  return {
    ok: true,
    value: {
      mode: value.mode,
      draftSource: value.draftSource,
      ...(value.localModelId ? { localModelId: value.localModelId } : {}),
      ...(value.language ? { language: value.language } : {}),
      ...(value.minSpeakers !== undefined
        ? { minSpeakers: value.minSpeakers }
        : {}),
      ...(value.maxSpeakers !== undefined
        ? { maxSpeakers: value.maxSpeakers }
        : {}),
      speakerIds: [...new Set(value.speakerIds)],
      ...(value.speakerMatchThreshold !== undefined &&
      value.speakerIds.length > 0
        ? { speakerMatchThreshold: value.speakerMatchThreshold }
        : {}),
    },
  };
}

export function buildPolicy(config: RunConfig): TranscribePolicy {
  const policy: TranscribePolicy = {};
  if (config.language) policy.language = config.language;
  if (config.minSpeakers !== undefined)
    policy.min_speakers = config.minSpeakers;
  if (config.maxSpeakers !== undefined)
    policy.max_speakers = config.maxSpeakers;
  if (config.speakerIds.length > 0) {
    policy.speaker_ids = [...config.speakerIds];
    if (config.speakerMatchThreshold !== undefined) {
      policy.speaker_match_threshold = config.speakerMatchThreshold;
    }
  }
  return policy;
}

export function isTerminal(status: RunStatus): boolean {
  return TERMINAL_STATUSES.includes(status);
}

export function isRunMode(value: string): value is RunMode {
  return (RUN_MODES as readonly string[]).includes(value);
}

export function isRunStatus(value: string): value is RunStatus {
  return (RUN_STATUSES as readonly string[]).includes(value);
}

export const MODE_LABELS: Record<RunMode, string> = {
  live: "Live",
  "record-upload": "Record then process",
  "file-upload": "Upload file",
};

export const STATUS_LABELS: Record<RunStatus, string> = {
  preparing: "Preparing",
  recording: "Recording",
  uploading: "Uploading",
  queued: "Queued",
  processing: "Processing",
  ready: "Ready",
  partial: "Partial",
  failed: "Failed",
  cancelled: "Cancelled",
};
