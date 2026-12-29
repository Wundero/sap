import { buildPolicy, type RunConfig } from "@/lib/domain";
import { patchRun, submitJob } from "./api";
import { probeAudioDuration } from "./media";
import type { BrowserSap } from "./sap";
import type { RunDto } from "./types";

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function markFailed(runId: string, error: unknown): Promise<void> {
  await patchRun(runId, {
    status: "failed",
    error: errorText(error),
    event: { type: "failed", data: { message: errorText(error) } },
  }).catch(() => undefined);
}

/** Record-then-process: finalize through the reliable recordings upload path. */
export async function uploadClipRun(options: {
  run: RunDto;
  config: RunConfig;
  sap: BrowserSap;
  blob: Blob;
}): Promise<void> {
  const { run, config, sap, blob } = options;
  let uploader: ReturnType<BrowserSap["recordings"]["createUploader"]> | null =
    null;
  try {
    const durationMs = await probeAudioDuration(blob);
    const mediaType = blob.type || "audio/webm";
    const snapshot = await sap.recordings.create({
      source: "upload",
      title: run.title ?? undefined,
      media_type: mediaType,
      expected_size_bytes: blob.size,
      policy: buildPolicy(config),
    });
    await patchRun(run.id, {
      status: "uploading",
      sapRecordingId: snapshot.id,
      metrics: {
        audio: {
          bytes: blob.size,
          channels: 1,
          mediaType,
          ...(durationMs !== undefined ? { durationMs } : {}),
        },
      },
      event: {
        type: "capture_stopped",
        data: { bytes: blob.size, durationMs },
      },
    });

    uploader = sap.recordings.createUploader(snapshot.id, { source: blob });
    await uploader.start();
    await uploader.finalize();
    await patchRun(run.id, {
      status: "processing",
      submittedAt: new Date().toISOString(),
      metrics:
        durationMs !== undefined
          ? { handling: { finalAudioMs: durationMs } }
          : undefined,
      event: { type: "upload_finalized", data: { recordingId: snapshot.id } },
    });
  } catch (error) {
    await markFailed(run.id, error);
  } finally {
    uploader?.dispose();
  }
}

/** Direct file upload: the client uploads audio, then the server SDK creates the job. */
export async function uploadFileRun(options: {
  run: RunDto;
  sap: BrowserSap;
  file: File;
}): Promise<void> {
  const { run, sap, file } = options;
  try {
    const durationMs = await probeAudioDuration(file);
    const baseMetrics = {
      audio: {
        bytes: file.size,
        channels: 1,
        mediaType: file.type || "application/octet-stream",
        ...(durationMs !== undefined ? { durationMs } : {}),
      },
      ...(durationMs !== undefined
        ? { handling: { finalAudioMs: durationMs } }
        : {}),
    };
    await patchRun(run.id, {
      status: "uploading",
      metrics: baseMetrics,
      event: {
        type: "upload_started",
        data: { name: file.name, bytes: file.size },
      },
    }).catch(() => undefined);

    const uploaded = await sap.jobs.uploadAudio(file, {
      mediaType: file.type || "application/octet-stream",
    });
    await patchRun(run.id, {
      sapRecordingId: uploaded.recording_id,
      metrics: baseMetrics,
      event: {
        type: "uploaded",
        data: { audioId: uploaded.id, recordingId: uploaded.recording_id },
      },
    });
    await submitJob(run.id, {
      audioId: uploaded.id,
      recordingId: uploaded.recording_id,
      metrics: baseMetrics,
    });
  } catch (error) {
    await markFailed(run.id, error);
  }
}
