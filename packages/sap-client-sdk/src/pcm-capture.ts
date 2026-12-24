/** Microphone PCM capture for on-device transcription (16 kHz mono frames). */

import type { LocalPcmFrame } from "./local";

const TARGET_SAMPLE_RATE = 16_000;

/** Streaming linear resampler with phase preserved across chunks. */
export class LinearResampler {
  private pending: Float32Array = new Float32Array(0);
  private nextRead = 0;
  private readonly step: number;

  public constructor(inputRate: number, outputRate = TARGET_SAMPLE_RATE) {
    this.step = inputRate / outputRate;
  }

  public process(input: Float32Array): Float32Array {
    if (input.length === 0) return new Float32Array(0);
    const merged = new Float32Array(this.pending.length + input.length);
    merged.set(this.pending);
    merged.set(input, this.pending.length);
    const output: number[] = [];
    while (this.nextRead + 1 < merged.length) {
      const index = Math.floor(this.nextRead);
      const fraction = this.nextRead - index;
      const left = merged[index] ?? 0;
      const right = merged[index + 1] ?? left;
      output.push(left + (right - left) * fraction);
      this.nextRead += this.step;
    }
    const drop = Math.floor(this.nextRead);
    if (drop > 0) {
      this.pending = merged.slice(drop);
      this.nextRead -= drop;
    } else {
      this.pending = merged;
    }
    return Float32Array.from(output);
  }
}

export interface PcmCaptureOptions {
  /** Emitted frame duration in ms. Default 100. */
  frameMs?: number;
  streamId?: number;
  channelIndex?: number;
  onError?: (error: Error) => void;
}

/** Captures a MediaStream into timed 16 kHz mono PCM frames. */
export class PcmAudioCapture {
  private readonly frameMs: number;
  private readonly streamId: number;
  private readonly channelIndex: number;
  private readonly onError?: (error: Error) => void;
  private context: AudioContext | null = null;
  private source: MediaStreamAudioSourceNode | null = null;
  private worklet: AudioWorkletNode | null = null;
  private processor: ScriptProcessorNode | null = null;
  private sink: GainNode | null = null;
  private resampler: LinearResampler | null = null;
  private buffered: number[] = [];
  private emittedSamples = 0;
  private running = false;

  public constructor(
    private readonly stream: MediaStream,
    private readonly onFrame: (frame: LocalPcmFrame) => void,
    options: PcmCaptureOptions = {},
  ) {
    this.frameMs = Math.max(20, options.frameMs ?? 100);
    this.streamId = options.streamId ?? 0;
    this.channelIndex = options.channelIndex ?? 0;
    this.onError = options.onError;
  }

  public async start(): Promise<void> {
    if (this.running) return;
    const AudioCtx = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (AudioCtx === undefined) throw new Error("AudioContext is not supported");
    const context = new AudioCtx();
    this.context = context;
    let workletUrl: string | null = null;
    try {
      await context.resume().catch(() => undefined);
      this.resampler = new LinearResampler(context.sampleRate);
      this.source = context.createMediaStreamSource(this.stream);
      this.sink = context.createGain();
      this.sink.gain.value = 0;

      let connected = false;
      if (typeof AudioWorkletNode !== "undefined" && context.audioWorklet !== undefined) {
        try {
          workletUrl = URL.createObjectURL(
            new Blob(
              [
                `class SapPcmProcessor extends AudioWorkletProcessor {
                  process(inputs) {
                    const channel = inputs[0] && inputs[0][0];
                    if (channel && channel.length > 0) this.port.postMessage(channel.slice());
                    return true;
                  }
                }
                registerProcessor("sap-pcm-processor", SapPcmProcessor);`,
              ],
              { type: "application/javascript" },
            ),
          );
          await context.audioWorklet.addModule(workletUrl);
          const worklet = new AudioWorkletNode(context, "sap-pcm-processor");
          worklet.port.onmessage = (event: MessageEvent) => {
            if (event.data instanceof Float32Array) this.pushSamples(event.data);
          };
          this.source.connect(worklet);
          worklet.connect(this.sink);
          this.sink.connect(context.destination);
          this.worklet = worklet;
          connected = true;
        } catch {
          try {
            this.worklet?.disconnect();
          } catch {
            // Already disconnected.
          }
          this.worklet = null;
        } finally {
          if (workletUrl !== null) URL.revokeObjectURL(workletUrl);
        }
      }
      if (!connected) {
        const processor = context.createScriptProcessor(4096, 1, 1);
        processor.onaudioprocess = (event) => {
          const channel = event.inputBuffer.getChannelData(0);
          this.pushSamples(new Float32Array(channel));
        };
        this.source.connect(processor);
        processor.connect(this.sink);
        this.sink.connect(context.destination);
        this.processor = processor;
      }
      this.running = true;
    } catch (error) {
      await this.teardown(false);
      const failure = error instanceof Error ? error : new Error(String(error));
      this.onError?.(failure);
      throw failure;
    }
  }

  public async stop(): Promise<void> {
    if (!this.running && this.context === null) return;
    this.running = false;
    await this.teardown(true);
  }

  private async teardown(emitRemaining: boolean): Promise<void> {
    try {
      this.worklet?.disconnect();
      this.processor?.disconnect();
      this.source?.disconnect();
      this.sink?.disconnect();
    } catch {
      // Already disconnected.
    }
    if (this.worklet !== null) this.worklet.port.onmessage = null;
    this.worklet = null;
    this.processor = null;
    this.source = null;
    this.sink = null;
    this.resampler = null;
    if (this.buffered.length > 0) {
      if (emitRemaining) {
        const remaining = this.buffered;
        this.buffered = [];
        this.emitFrame(Float32Array.from(remaining));
      } else {
        this.buffered = [];
      }
    }
    const context = this.context;
    this.context = null;
    await context?.close().catch(() => undefined);
  }

  public async pause(): Promise<void> {
    await this.context?.suspend().catch(() => undefined);
  }

  public async resume(): Promise<void> {
    await this.context?.resume().catch(() => undefined);
  }

  private pushSamples(samples: Float32Array): void {
    if (!this.resampler) return;
    const resampled = this.resampler.process(samples);
    const frameSamples = Math.round((TARGET_SAMPLE_RATE * this.frameMs) / 1000);
    for (const sample of resampled) {
      this.buffered.push(sample);
      if (this.buffered.length >= frameSamples) {
        const frame = Float32Array.from(this.buffered.slice(0, frameSamples));
        this.buffered = this.buffered.slice(frameSamples);
        this.emitFrame(frame);
      }
    }
  }

  private emitFrame(samples: Float32Array): void {
    const startMs = Math.round((this.emittedSamples * 1000) / TARGET_SAMPLE_RATE);
    this.emittedSamples += samples.length;
    const endMs = Math.round((this.emittedSamples * 1000) / TARGET_SAMPLE_RATE);
    this.onFrame({
      samples,
      sampleRate: TARGET_SAMPLE_RATE,
      startMs,
      endMs,
      streamId: this.streamId,
      channelIndex: this.channelIndex,
    });
  }
}
