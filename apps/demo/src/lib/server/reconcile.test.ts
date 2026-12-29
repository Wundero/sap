import { describe, expect, test } from "bun:test";
import type {
  Job,
  Recording,
  RecordingTranscript,
} from "@sam-audio/server-sdk";
import {
  reconcileRun,
  type ReconcileableRun,
  type SapGateway,
} from "./reconcile";

const recording = (overrides: Partial<Recording> = {}): Recording =>
  ({
    id: "rec-1",
    source: "upload",
    title: null,
    status: "processing",
    created_at: "2026-12-28T00:00:00.000Z",
    parts: [],
    event_cursor: null,
    ...overrides,
  }) as Recording;

const transcript = (status = "ready"): RecordingTranscript =>
  ({
    recording_id: "rec-1",
    status,
    parts: [],
    provisional: null,
    drafts: [],
  }) as RecordingTranscript;

const job = (status: Job["status"], error: string | null = null): Job => ({
  id: "job-1",
  audio_id: "audio-1",
  status,
  result: null,
  error,
});

function gateway(overrides: Partial<SapGateway> = {}): SapGateway {
  return {
    createJob: async () => ({ id: "job-new" }),
    getRecording: async () => recording(),
    getTranscript: async () => transcript(),
    getJob: async () => job("running"),
    getHealth: async () => ({ ok: true }),
    ...overrides,
  };
}

const run = (overrides: Partial<ReconcileableRun> = {}): ReconcileableRun => ({
  id: "run-1",
  status: "processing",
  sapRecordingId: "rec-1",
  sapJobId: null,
  ...overrides,
});

describe("reconcileRun", () => {
  test("leaves terminal runs alone and does not call SAP", async () => {
    let calls = 0;
    const result = await reconcileRun(
      run({ status: "ready" }),
      gateway({
        getRecording: async () => {
          calls++;
          return recording({ status: "failed" });
        },
      }),
    );
    expect(result.changed).toBe(false);
    expect(result.status).toBe("ready");
    expect(calls).toBe(0);
  });

  test("maps a ready recording and stores its transcript", async () => {
    const final = transcript("ready");
    const result = await reconcileRun(
      run(),
      gateway({
        getRecording: async () => recording({ status: "ready" }),
        getTranscript: async () => final,
      }),
    );
    expect(result.status).toBe("ready");
    expect(result.transcript).toBe(final);
    expect(result.changed).toBe(true);
    expect(result.events.map((event) => event.type)).toContain("final_ready");
    expect(result.completedAt).toBeInstanceOf(Date);
  });

  test("maps a partial recording and still stores its transcript", async () => {
    const result = await reconcileRun(
      run(),
      gateway({
        getRecording: async () => recording({ status: "partial" }),
        getTranscript: async () => transcript("partial"),
      }),
    );
    expect(result.status).toBe("partial");
    expect(result.transcript).toBeDefined();
  });

  test("maps failed recordings to failed without fetching a transcript", async () => {
    const result = await reconcileRun(
      run(),
      gateway({ getRecording: async () => recording({ status: "failed" }) }),
    );
    expect(result.status).toBe("failed");
    expect(result.error).toContain("processing failed");
  });

  test("maps a failed job when no recording exists", async () => {
    const result = await reconcileRun(
      run({ sapRecordingId: null, sapJobId: "job-1", status: "queued" }),
      gateway({ getJob: async () => job("failed", "quota exceeded") }),
    );
    expect(result.status).toBe("failed");
    expect(result.error).toBe("quota exceeded");
  });

  test("keeps processing while the recording is still processing", async () => {
    const result = await reconcileRun(run(), gateway());
    expect(result.status).toBe("processing");
    expect(result.changed).toBe(false);
  });

  test("does not advance a live recording while SAP still reports recording", async () => {
    const result = await reconcileRun(
      run({ status: "recording" }),
      gateway({ getRecording: async () => recording({ status: "recording" }) }),
    );
    expect(result.changed).toBe(false);
    expect(result.status).toBe("recording");
  });

  test("does not advance an active upload while SAP still reports uploading", async () => {
    const result = await reconcileRun(
      run({ status: "uploading" }),
      gateway({ getRecording: async () => recording({ status: "uploading" }) }),
    );
    expect(result.changed).toBe(false);
    expect(result.status).toBe("uploading");
  });

  test("reconciles a final transcript left in recording state after a lost PATCH", async () => {
    const final = transcript("ready");
    const result = await reconcileRun(
      run({ status: "uploading" }),
      gateway({
        getRecording: async () => recording({ status: "ready" }),
        getTranscript: async () => final,
      }),
    );
    expect(result.status).toBe("ready");
    expect(result.transcript).toBe(final);
    expect(result.changed).toBe(true);
  });

  test("preserves the run when SAP is unavailable", async () => {
    const result = await reconcileRun(
      run(),
      gateway({
        getRecording: async () => {
          throw new Error("connection refused");
        },
      }),
    );
    expect(result.changed).toBe(false);
    expect(result.status).toBe("processing");
    expect(result.error).toContain("connection refused");
    expect(result.events.map((event) => event.type)).toContain("sync_error");
  });

  test("does not mark ready when the transcript cannot be read", async () => {
    const result = await reconcileRun(
      run(),
      gateway({
        getRecording: async () => recording({ status: "ready" }),
        getTranscript: async () => {
          throw new Error("transcript unavailable");
        },
      }),
    );
    expect(result.changed).toBe(false);
    expect(result.status).toBe("processing");
  });

  test("does not call SAP for an unsubmitted run", async () => {
    let calls = 0;
    const result = await reconcileRun(
      run({ sapRecordingId: null, sapJobId: null }),
      gateway({
        getRecording: async () => {
          calls++;
          return recording();
        },
      }),
    );
    expect(calls).toBe(0);
    expect(result.changed).toBe(false);
  });
});
