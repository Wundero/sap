/** Voice adapter for sap-server transcription through upload recordings. */

import type {
  RecordingsClient,
  RecordingSnapshot,
  TranscribePolicy,
} from "./recordings";
import { isTranscript, type Transcript } from "./transcript";
import { hex, sha256 } from "./upload-frame";
import { VoiceSessionError } from "./voice-types";
import type {
  VoiceTranscriber,
  VoiceTranscriptionResult,
  VoiceTranscriberAudio,
  VoiceTranscribeOptions,
} from "./voice-types";

export interface ServerVoiceTranscriberOptions {
  title?: string;
  destination?: string;
  policy?: TranscribePolicy;
  draftMode?: "server" | "client";
  /** Delete the temporary upload recording after its transcript (or error). Default true. */
  deleteAfterTranscription?: boolean;
  /** Poll interval for the final transcript. Default 100 ms. */
  pollIntervalMs?: number;
  /** Maximum wait for the final transcript. Default 120 s. */
  timeoutMs?: number;
}

interface NormalizedAudio {
  samples: Float32Array;
  sampleRate: number;
}

function normalizeAudio(audio: VoiceTranscriberAudio): NormalizedAudio {
  if (audio instanceof Float32Array) {
    return { samples: audio, sampleRate: 16_000 };
  }
  const sampleRate = audio.sampleRate ?? 16_000;
  if (!Number.isFinite(sampleRate) || sampleRate <= 0) {
    throw new Error(`invalid audio sample rate: ${sampleRate}`);
  }
  return { samples: audio.samples, sampleRate };
}

function encodeWav(samples: Float32Array, sampleRate: number): Uint8Array {
  const dataBytes = samples.length * 2;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);
  const writeAscii = (offset: number, value: string): void => {
    for (let index = 0; index < value.length; index++) {
      view.setUint8(offset + index, value.charCodeAt(index));
    }
  };
  writeAscii(0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(8, "WAVE");
  writeAscii(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeAscii(36, "data");
  view.setUint32(40, dataBytes, true);
  const output = new Int16Array(buffer, 44, samples.length);
  for (let index = 0; index < samples.length; index++) {
    const sample = Math.max(-1, Math.min(1, samples[index] ?? 0));
    output[index] = sample < 0 ? Math.round(sample * 0x8000) : Math.round(sample * 0x7fff);
  }
  return new Uint8Array(buffer);
}

function transcriptText(value: unknown): string | null {
  if (!isTranscript(value)) return null;
  const text = transcriptToString(value);
  return text.length > 0 ? text : null;
}

function transcriptToString(transcript: Transcript): string {
  return transcript.utterances
    .map((utterance) => utterance.text)
    .join(" ")
    .trim();
}

function finalTranscriptFrom(snapshot: RecordingSnapshot): string | null {
  const parts = Array.isArray(snapshot.parts) ? snapshot.parts : [];
  for (const part of parts) {
    const transcript = (part as { transcript?: unknown }).transcript;
    if (isTranscript(transcript) && transcript.status === "final") {
      return transcriptToString(transcript);
    }
  }
  return null;
}

function transcriptionFailure(snapshot: RecordingSnapshot): string | null {
  const parts = Array.isArray(snapshot.parts) ? snapshot.parts : [];
  const failedPart = parts.find((part) => {
    const record = part as { status?: unknown; job_status?: unknown };
    return record.status === "failed" || record.job_status === "failed";
  });
  if (failedPart === undefined && snapshot.status !== "failed") return null;
  const jobId = (failedPart as { job_id?: unknown } | undefined)?.job_id;
  return typeof jobId === "string"
    ? `server transcription failed (job ${jobId})`
    : "server transcription failed";
}

function abortError(signal?: AbortSignal): unknown {
  return signal?.reason !== undefined
    ? signal.reason
    : new DOMException("The operation was aborted.", "AbortError");
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted === true) throw abortError(signal);
}

function delay(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    throwIfAborted(signal);
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, Math.max(0, ms));
    const onAbort = (): void => {
      clearTimeout(timer);
      reject(abortError(signal));
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

async function waitForTranscript(
  client: RecordingsClient,
  id: string,
  options: ServerVoiceTranscriberOptions,
  callOptions: VoiceTranscribeOptions,
): Promise<VoiceTranscriptionResult> {
  const pollMs = Math.max(1, options.pollIntervalMs ?? 100);
  const timeoutMs = Math.max(1, options.timeoutMs ?? 120_000);
  const deadline = Date.now() + timeoutMs;
  let lastPartial = "";
  let lastFinal = "";
  for (;;) {
    throwIfAborted(callOptions.signal);
    const snapshot = await client.get(id);
    throwIfAborted(callOptions.signal);
    const provisional = transcriptText(snapshot.provisional);
    if (provisional !== null && provisional !== lastPartial) {
      lastPartial = provisional;
      callOptions.onUpdate?.({ text: provisional, final: false });
    }
    const final = finalTranscriptFrom(snapshot);
    if (final !== null) {
      if (final !== lastFinal) {
        lastFinal = final;
        callOptions.onUpdate?.({ text: final, final: true });
      }
      return { text: final };
    }
    const failure = transcriptionFailure(snapshot);
    if (failure !== null) {
      throw new VoiceSessionError("transcription-failed", failure, true);
    }
    if (Date.now() >= deadline) {
      throw new Error("server transcription timed out");
    }
    await delay(pollMs, callOptions.signal);
  }
}

/**
 * Transcribe a full utterance on sap-server by uploading a 16-bit PCM WAV,
 * finalizing it, and waiting for the final transcript. The temporary recording
 * is deleted afterwards by default.
 */
export function createServerVoiceTranscriber(
  client: RecordingsClient,
  options: ServerVoiceTranscriberOptions = {},
): VoiceTranscriber {
  return {
    supportsStreaming: false,
    supportsEndOfTurn: false,
    local: false,
    async transcribe(audio, callOptions = {}) {
      const { samples, sampleRate } = normalizeAudio(audio);
      const wav = encodeWav(samples, sampleRate);
      throwIfAborted(callOptions.signal);
      const digest = hex(await sha256(wav));
      throwIfAborted(callOptions.signal);
      const snapshot = await client.create({
        source: "upload",
        ...(options.title === undefined ? {} : { title: options.title }),
        ...(options.destination === undefined
          ? {}
          : { destination: options.destination }),
        media_type: "audio/wav",
        ...(options.policy === undefined ? {} : { policy: options.policy }),
        ...(options.draftMode === undefined ? {} : { draft_mode: options.draftMode }),
        expected_size_bytes: wav.byteLength,
        checksum_sha256: digest,
      });
      const id = snapshot.id;
      let uploader: ReturnType<RecordingsClient["createUploader"]> | null = null;
      let succeeded = false;
      try {
        throwIfAborted(callOptions.signal);
        uploader = client.createUploader(id, {
          bytes: wav,
          checksumSha256: digest,
          ...(callOptions.signal === undefined ? {} : { signal: callOptions.signal }),
        });
        await uploader.start();
        throwIfAborted(callOptions.signal);
        await uploader.finalize();
        uploader.dispose();
        throwIfAborted(callOptions.signal);
        const result = await waitForTranscript(client, id, options, callOptions);
        succeeded = true;
        return result;
      } catch (error) {
        uploader?.dispose();
        throw error;
      } finally {
        if (options.deleteAfterTranscription !== false || !succeeded) {
          try {
            await client.delete(id);
          } catch {
            // Best-effort cleanup of the temporary PTT recording.
          }
        }
      }
    },
  };
}
