"use server";

import type { CreatedManagedKey, ManagedApp } from "@sam-audio/server-sdk";
import { createTenantSapClient } from "@/lib/server/sap";
import { assertServerActionOrigin } from "@/lib/server/request-origin";
import { requireSessionUser } from "@/lib/server/session";
import {
  formString,
  panelErrorMessage,
  requireTeamSap,
} from "@/lib/server/panel-api";
import type { ActionResult } from "@/lib/types";

const MAX_QUICK_START_BYTES = 25 * 1024 * 1024;

interface UtteranceLike {
  text?: unknown;
  speaker?: { name?: unknown } | null;
  start_ms?: unknown;
}

function extractTranscriptLines(transcript: unknown): string[] {
  if (!transcript || typeof transcript !== "object") return [];
  const record = transcript as { utterances?: unknown };
  if (!Array.isArray(record.utterances)) return [];
  const lines: string[] = [];
  for (const item of record.utterances as UtteranceLike[]) {
    if (!item || typeof item !== "object" || typeof item.text !== "string") {
      continue;
    }
    const speaker =
      item.speaker && typeof item.speaker.name === "string"
        ? `${item.speaker.name}: `
        : "";
    const start =
      typeof item.start_ms === "number"
        ? `[${(item.start_ms / 1000).toFixed(1)}s] `
        : "";
    lines.push(`${start}${speaker}${item.text}`.trim());
  }
  return lines;
}

export async function runQuickStartAction(
  _state: ActionResult | null,
  formData: FormData,
): Promise<ActionResult> {
  await assertServerActionOrigin();
  const user = await requireSessionUser();
  const teamId = formString(formData, "teamId");
  const appName = formString(formData, "appName") || "Quick start app";
  const language = formString(formData, "language") || "en";
  const audio = formData.get("audio");
  if (!audio || typeof audio === "string") {
    return { ok: false, message: "Choose a short audio file to transcribe." };
  }
  const bytes = new Uint8Array(await audio.arrayBuffer());
  if (bytes.byteLength === 0) {
    return { ok: false, message: "The audio file is empty." };
  }
  if (bytes.byteLength > MAX_QUICK_START_BYTES) {
    return {
      ok: false,
      message: "Quick start accepts audio files up to 25 MB.",
    };
  }

  let createdApp: ManagedApp;
  let createdKey: CreatedManagedKey;
  try {
    const context = await requireTeamSap(user.id, teamId, "manage_apps");
    createdApp = await context.client.apps.create({ name: appName });
    createdKey = await context.client.apps.createKey(createdApp.id, {
      role: "member",
      scopes: ["audio:write", "jobs:read", "metrics:read"],
    });
  } catch (error) {
    return { ok: false, message: panelErrorMessage(error) };
  }

  const secret = {
    label: "App API key (shown once)",
    value: createdKey.key,
  };
  const baseFields = [
    { label: "App id", value: createdApp.id },
    { label: "Key id", value: createdKey.id },
  ];

  try {
    const appClient = createTenantSapClient(createdKey.key);
    const uploaded = await appClient.audio.upload(bytes, {
      contentType: audio.type || "application/octet-stream",
    });
    const job = await appClient.jobs.create({
      audio_id: uploaded.id,
      policy: language ? { language } : {},
    });

    let jobStatus = "queued";
    let jobError: string | null = null;
    let lines: string[] = [];
    for (let attempt = 0; attempt < 25; attempt += 1) {
      const current = await appClient.jobs.get(job.id);
      jobStatus = current.status;
      jobError = current.error;
      lines = extractTranscriptLines(current.result);
      if (lines.length === 0 && current.status === "succeeded") {
        try {
          const transcript = await appClient.recordings.transcript(
            uploaded.recording_id,
          );
          for (const part of transcript.parts) {
            lines = extractTranscriptLines(part.transcript);
            if (lines.length > 0) break;
          }
        } catch {
          // Recording transcript is a best-effort fallback after a job result.
        }
      }
      if (current.status === "succeeded" || current.status === "failed") break;
      await new Promise((resolve) => setTimeout(resolve, 1200));
    }

    const fields = [
      ...baseFields,
      { label: "Recording id", value: uploaded.recording_id },
      { label: "Job id", value: job.id },
      { label: "Job status", value: jobStatus },
    ];

    if (jobStatus === "failed") {
      return {
        ok: false,
        message: jobError
          ? `Transcription failed: ${jobError}`
          : "Transcription failed.",
        secret,
        fields,
      };
    }
    if (lines.length > 0) {
      return {
        ok: true,
        message:
          "Transcript ready. The key below is shown once; save it if you want to run the API steps yourself.",
        secret,
        fields,
        lines,
      };
    }
    return {
      ok: true,
      message:
        "Audio uploaded and the transcription job was accepted, but the transcript is not ready yet. Use the key shown once with the code steps below to check its status.",
      secret,
      fields,
    };
  } catch (error) {
    return {
      ok: false,
      message: `The app and key were created, but the upload or transcription step failed: ${panelErrorMessage(error)}`,
      secret,
      fields: baseFields,
    };
  }
}
