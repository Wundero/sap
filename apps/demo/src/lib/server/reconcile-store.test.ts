import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { Recording, RecordingTranscript } from "@sam-audio/server-sdk";
import { closeDb } from "../db/index";
import {
  createRun,
  deleteRun,
  getRun,
  getRunEvents,
  updateRunProgress,
} from "../db/runs";
import type { SapGateway } from "./reconcile";
import { reconcileStoredRun } from "./sap";

const testDatabaseUrl = process.env.TEST_DATABASE_URL;
const describeDb = testDatabaseUrl ? describe : describe.skip;

beforeAll(() => {
  if (testDatabaseUrl) process.env.DATABASE_URL = testDatabaseUrl;
});
afterAll(async () => {
  await closeDb();
});

describeDb("reconcileStoredRun", () => {
  test("concurrent reconciliation writes one final event and clears the sync error", async () => {
    const recordingId = crypto.randomUUID();
    const run = await createRun({
      title: "concurrent reconcile",
      config: { mode: "file-upload", draftSource: "none", speakerIds: [] },
    });
    try {
      await updateRunProgress(run.id, {
        status: "processing",
        sapRecordingId: recordingId,
        error: "temporary outage",
        submittedAt: new Date(),
      });
      let calls = 0;
      const final = {
        recording_id: recordingId,
        status: "ready",
        parts: [],
        provisional: null,
        drafts: [],
      } as RecordingTranscript;
      const gateway: SapGateway = {
        createJob: async () => ({ id: "unused" }),
        getRecording: async () => {
          calls++;
          await new Promise((resolve) => setTimeout(resolve, 20));
          return {
            id: recordingId,
            status: "ready",
            parts: [],
          } as unknown as Recording;
        },
        getTranscript: async () => final,
        getJob: async () => {
          throw new Error("unused");
        },
        getHealth: async () => ({ ok: true }),
      };

      const results = await Promise.all([
        reconcileStoredRun(run, gateway),
        reconcileStoredRun(run, gateway),
      ]);

      expect(results.every((result) => result?.status === "ready")).toBe(true);
      const events = await getRunEvents(run.id);
      expect(
        events.filter((event) => event.type === "final_ready"),
      ).toHaveLength(1);
      expect((await getRun(run.id))?.error).toBeNull();
      expect(calls).toBe(1);
    } finally {
      await deleteRun(run.id);
    }
  });
});
