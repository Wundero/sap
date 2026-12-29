import { buildPolicy, type RunConfig } from "@/lib/domain";
import { ApiError, patchRun, startRunHeartbeat, submitJob } from "./api";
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

/** SAP already has the work; keep the run non-terminal so reconciliation can finish it. */
async function recordTrackingError(runId: string, error: unknown): Promise<void> {
  await patchRun(runId, {
    error: errorText(error),
    event: {
      type: "bookkeeping_error",
      data: { message: errorText(error) },
    },
  }).catch(() => undefined);
}

/** Record-then-process: finalize through the reliable recordings upload path. */
export async function uploadClipRun(options: {
  run: RunDto;
  config: RunConfig;
  sap: BrowserSap;
  blob: Blob;
  durationMs?: number;
}): Promise<void> {
  const { run, config, sap, blob } = options;
  const stopHeartbeat = startRunHeartbeat(run.id);
  let uploader: ReturnType<BrowserSap["recordings"]["createUploader"]> | null =
    null;
  try {
    const durationMs = (await probeAudioDuration(blob)) ?? options.durationMs;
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
    try {
      await uploader.finalize();
    } catch (error) {
      // Finalization may have reached SAP before the response was lost. Leave
      // the non-terminal run for reconciliation instead of failing it.
      await recordTrackingError(run.id, error);
      return;
    }

    // SAP has finalized the work. A lost bookkeeping PATCH must not fail the
    // run; server reconciliation handles a run left in uploading with an id.
    await patchRun(run.id, {
      status: "processing",
      submittedAt: new Date().toISOString(),
      metrics:
        durationMs !== undefined
          ? { handling: { finalAudioMs: durationMs } }
          : undefined,
      event: { type: "upload_finalized", data: { recordingId: snapshot.id } },
    }).catch(() => undefined);
  } catch (error) {
    // A failure before finalize completed means SAP has no finalized work.
    await markFailed(run.id, error);
  } finally {
    stopHeartbeat();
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
  const stopHeartbeat = startRunHeartbeat(run.id);
  let uploaded = false;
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

    const audio = await sap.jobs.uploadAudio(file, {
      mediaType: file.type || "application/octet-stream",
    });
    uploaded = true;
    await patchRun(run.id, {
      sapRecordingId: audio.recording_id,
      metrics: baseMetrics,
      event: {
        type: "uploaded",
        data: { audioId: audio.id, recordingId: audio.recording_id },
      },
    }).catch(() => undefined);
    await submitJob(run.id, {
      audioId: audio.id,
      recordingId: audio.recording_id,
      metrics: baseMetrics,
    });
  } catch (error) {
    // Before upload there is no SAP work. After upload, a lost submit response
    // may still have created the job, so only an explicit server 502 proves no
    // job exists; otherwise leave the run for reconciliation.
    if (!uploaded || (error instanceof ApiError && error.status === 502)) {
      await markFailed(run.id, error);
    } else {
      await recordTrackingError(run.id, error);
    }
  } finally {
    stopHeartbeat();
  }
}
