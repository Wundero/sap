import { z } from "zod";

export const metricsPatchSchema = z
  .object({
    audio: z
      .object({
        durationMs: z.number().finite().nonnegative().optional(),
        bytes: z.number().int().nonnegative().optional(),
        channels: z.number().int().min(1).max(64).optional(),
        mediaType: z.string().max(128).optional(),
      })
      .strict()
      .optional(),
    handling: z
      .object({
        finalAudioMs: z.number().finite().nonnegative().optional(),
        serverLiveAudioMs: z.number().finite().nonnegative().optional(),
        localDraftAudioMs: z.number().finite().nonnegative().optional(),
      })
      .strict()
      .optional(),
    localDraft: z
      .object({
        modelId: z.string().max(128).optional(),
        loadMs: z.number().finite().nonnegative().optional(),
        fallbackAt: z.string().max(64).optional(),
        fallbackReason: z.string().max(2000).optional(),
        draftCount: z.number().int().nonnegative().optional(),
        lastDraftAt: z.string().max(64).optional(),
      })
      .strict()
      .optional(),
  })
  .strict();

export const runProgressPatchSchema = z
  .object({
    status: z
      .enum(["recording", "uploading", "processing", "failed", "cancelled"])
      .optional(),
    sapRecordingId: z.uuid().optional(),
    sapJobId: z.uuid().optional(),
    metrics: metricsPatchSchema.optional(),
    error: z.string().max(4000).nullable().optional(),
    submittedAt: z.coerce.date().optional(),
    event: z
      .object({
        type: z.string().trim().min(1).max(80),
        at: z.coerce.date().optional(),
        data: z.record(z.string(), z.unknown()).optional(),
      })
      .optional(),
  })
  .strict();

export const createJobSchema = z
  .object({
    audioId: z.uuid(),
    recordingId: z.uuid().optional(),
    metrics: metricsPatchSchema.optional(),
  })
  .strict();

const rate = z.number().finite().min(0).nullable();

export const costRatesSchema = z
  .object({
    currency: z
      .string()
      .trim()
      .length(3)
      .transform((value) => value.toUpperCase()),
    finalAudioMinute: rate,
    liveAudioMinute: rate,
    localDraftMinute: rate,
  })
  .strict();

export const speakerMetaSchema = z
  .object({
    id: z.uuid(),
    externalId: z.string().trim().min(1).max(512),
    displayName: z.string().trim().min(1).max(128).nullable().optional(),
    candidateNames: z
      .array(z.string().trim().min(1).max(128))
      .max(128)
      .optional(),
    sampleCount: z.number().int().nonnegative().optional(),
  })
  .strict();

export const speakerPatchSchema = z
  .object({
    sampleCount: z.number().int().nonnegative(),
  })
  .strict();
