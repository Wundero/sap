import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { AudioCapture } from "../src/capture";

/** Minimal fake MediaRecorder so tests are deterministic (no real codecs/timers). */
class FakeMediaRecorder {
  public static readonly instances: FakeMediaRecorder[] = [];

  public static isTypeSupported(_mimeType: string): boolean {
    return true;
  }

  public ondataavailable: ((event: { data: Blob }) => void) | null = null;
  public onstart: (() => void) | null = null;
  public onstop: (() => void) | null = null;
  public onerror: (() => void) | null = null;

  public state: "inactive" | "recording" | "paused" = "inactive";
  public mimeType = "audio/webm;codecs=opus";

  public startTimeslice: number | undefined;
  public pauseCalls = 0;
  public resumeCalls = 0;

  public constructor() {
    FakeMediaRecorder.instances.push(this);
  }

  public start(timeslice?: number): void {
    this.startTimeslice = timeslice;
    this.state = "recording";
    this.onstart?.();
  }

  public pause(): void {
    this.pauseCalls += 1;
    this.state = "paused";
  }

  public resume(): void {
    this.resumeCalls += 1;
    this.state = "recording";
  }

  public stop(): void {
    this.state = "inactive";
    this.onstop?.();
  }

  public emit(blob: Blob): void {
    this.ondataavailable?.({ data: blob });
  }
}

/** bun has no MediaStream: install a stand-in (AudioCapture only passes it through). */
class FakeMediaStream {}

/** The recorder instance created by the most recent AudioCapture construction. */
function lastRecorder(): FakeMediaRecorder {
  const last = FakeMediaRecorder.instances.at(-1);
  if (last === undefined) throw new Error("no MediaRecorder instance created");
  return last;
}

beforeEach(() => {
  Object.defineProperty(globalThis, "MediaRecorder", {
    value: FakeMediaRecorder,
    configurable: true,
    writable: true,
  });
  Object.defineProperty(globalThis, "MediaStream", {
    value: FakeMediaStream,
    configurable: true,
    writable: true,
  });
});

afterEach(() => {
  Reflect.deleteProperty(globalThis, "MediaRecorder");
  Reflect.deleteProperty(globalThis, "MediaStream");
});

describe("AudioCapture", () => {
  test("ondataavailable forwards Blob to onChunk", async () => {
    const stream = new FakeMediaStream() as MediaStream;
    const received: Blob[] = [];
    const capture = new AudioCapture(stream, (blob) => received.push(blob), {
      mimeType: "audio/webm;codecs=opus",
    });

    await capture.start();
    const blob = new Blob([new Uint8Array([1, 2, 3])]);
    lastRecorder().emit(blob);

    expect(received).toHaveLength(1);
    expect(received[0]).toBe(blob);
  });

  test("timeslice 500ms passes through to recorder start", async () => {
    const stream = new FakeMediaStream() as MediaStream;
    const capture = new AudioCapture(stream, () => {}, { timesliceMs: 500 });

    await capture.start();

    expect(lastRecorder().startTimeslice).toBe(500);
  });

  test("pause and resume toggle the underlying recorder", async () => {
    const stream = new FakeMediaStream() as MediaStream;
    const capture = new AudioCapture(stream, () => {});
    await capture.start();

    capture.pause();
    expect(lastRecorder().pauseCalls).toBe(1);
    expect(lastRecorder().state).toBe("paused");

    capture.resume();
    expect(lastRecorder().resumeCalls).toBe(1);
    expect(lastRecorder().state).toBe("recording");
  });
});
