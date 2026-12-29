import {
  AudioCapture,
  PcmAudioCapture,
  mimeTypeForCodec,
} from "@sam-audio/client-sdk";

export const CAPTURE_CANCELLED = "Capture cancelled";

export class ClipRecorder {
  private stream: MediaStream | null = null;
  private capture: AudioCapture | null = null;
  private chunks: Blob[] = [];
  private cancelled = false;

  async start(): Promise<void> {
    if (this.capture) return;
    this.cancelled = false;
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    if (this.cancelled) {
      stream.getTracks().forEach((track) => track.stop());
      throw new Error(CAPTURE_CANCELLED);
    }
    this.stream = stream;
    this.chunks = [];
    const capture = new AudioCapture(
      stream,
      (chunk) => this.chunks.push(chunk),
      { timesliceMs: 250, mimeType: mimeTypeForCodec("opus") },
    );
    this.capture = capture;
    try {
      await capture.start();
    } catch (error) {
      if (this.capture === capture) this.capture = null;
      stream.getTracks().forEach((track) => track.stop());
      if (this.stream === stream) this.stream = null;
      throw error;
    }
    if (this.cancelled) {
      try {
        await capture.stop();
      } catch {
        // Capture was cancelled while MediaRecorder was starting.
      }
      stream.getTracks().forEach((track) => track.stop());
      if (this.capture === capture) this.capture = null;
      if (this.stream === stream) this.stream = null;
      throw new Error(CAPTURE_CANCELLED);
    }
  }

  get mimeType(): string {
    return this.capture?.mimeType || "audio/webm";
  }

  async stop(): Promise<Blob> {
    const capture = this.capture;
    if (!capture) throw new Error("Capture has not started");
    this.capture = null;
    try {
      const finalChunks = await capture.stop();
      return new Blob([...this.chunks, ...finalChunks], {
        type: capture.mimeType || this.chunks[0]?.type || "audio/webm",
      });
    } finally {
      this.stream?.getTracks().forEach((track) => track.stop());
      this.stream = null;
    }
  }

  async cancel(): Promise<void> {
    this.cancelled = true;
    try {
      if (this.capture) await this.capture.stop();
    } catch {
      // Best-effort stop while cancelling.
    }
    this.capture = null;
    this.stream?.getTracks().forEach((track) => track.stop());
    this.stream = null;
    this.chunks = [];
  }
}

/** Capture 16 kHz mono PCM and return a WAV; used for speaker snippets. */
export class WavRecorder {
  private stream: MediaStream | null = null;
  private capture: PcmAudioCapture | null = null;
  private chunks: Float32Array[] = [];

  async start(): Promise<void> {
    if (this.capture) return;
    this.stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    this.chunks = [];
    const capture = new PcmAudioCapture(
      this.stream,
      (frame) => this.chunks.push(frame.samples.slice()),
      { frameMs: 100 },
    );
    this.capture = capture;
    try {
      await capture.start();
    } catch (error) {
      this.capture = null;
      this.stream?.getTracks().forEach((track) => track.stop());
      this.stream = null;
      throw error;
    }
  }

  async stop(): Promise<Blob> {
    const capture = this.capture;
    if (!capture) throw new Error("Capture has not started");
    await capture.stop();
    this.capture = null;
    this.stream?.getTracks().forEach((track) => track.stop());
    this.stream = null;
    const total = this.chunks.reduce((sum, chunk) => sum + chunk.length, 0);
    const samples = new Float32Array(total);
    let offset = 0;
    for (const chunk of this.chunks) {
      samples.set(chunk, offset);
      offset += chunk.length;
    }
    this.chunks = [];
    return encodeWav(samples, 16_000);
  }

  async cancel(): Promise<void> {
    try {
      if (this.capture) await this.capture.stop();
    } catch {
      // Best-effort stop while cancelling.
    }
    this.capture = null;
    this.stream?.getTracks().forEach((track) => track.stop());
    this.stream = null;
    this.chunks = [];
  }
}

export function encodeWav(samples: Float32Array, sampleRate: number): Blob {
  const buffer = new ArrayBuffer(44 + samples.length * 2);
  const view = new DataView(buffer);
  const writeString = (offset: number, text: string) => {
    for (let index = 0; index < text.length; index++) {
      view.setUint8(offset + index, text.charCodeAt(index));
    }
  };
  writeString(0, "RIFF");
  view.setUint32(4, 36 + samples.length * 2, true);
  writeString(8, "WAVE");
  writeString(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeString(36, "data");
  view.setUint32(40, samples.length * 2, true);
  for (let index = 0; index < samples.length; index++) {
    const sample = Math.max(-1, Math.min(1, samples[index] ?? 0));
    view.setInt16(
      44 + index * 2,
      sample < 0 ? sample * 0x8000 : sample * 0x7fff,
      true,
    );
  }
  return new Blob([buffer], { type: "audio/wav" });
}

/** Read media duration through the browser's metadata parser. */
export async function probeAudioDuration(
  blob: Blob,
): Promise<number | undefined> {
  const url = URL.createObjectURL(blob);
  try {
    return await new Promise<number | undefined>((resolve) => {
      const audio = new Audio();
      const timer = window.setTimeout(() => resolve(undefined), 5000);
      const finish = (value: number | undefined) => {
        window.clearTimeout(timer);
        resolve(value);
      };
      audio.preload = "metadata";
      audio.onloadedmetadata = () => {
        finish(
          Number.isFinite(audio.duration)
            ? Math.round(audio.duration * 1000)
            : undefined,
        );
      };
      audio.onerror = () => finish(undefined);
      audio.src = url;
    });
  } finally {
    URL.revokeObjectURL(url);
  }
}
