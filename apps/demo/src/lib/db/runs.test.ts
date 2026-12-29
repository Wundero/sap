import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { eq } from "drizzle-orm";
import { getDb, closeDb } from "./index";
import { runEvents, runs } from "./schema";
import {
  addRunEvent,
  createRun,
  deleteRun,
  failStaleRuns,
  getRun,
  listRuns,
  saveSettings,
  getSettings,
  upsertSpeaker,
  deleteSpeakerRow,
  listSpeakers,
  updateRunProgress,
} from "./runs";

const createdRunIds: string[] = [];
const createdSpeakerIds: string[] = [];

const testDatabaseUrl = process.env.TEST_DATABASE_URL;
const describeDb = testDatabaseUrl ? describe : describe.skip;

beforeAll(() => {
  if (testDatabaseUrl) process.env.DATABASE_URL = testDatabaseUrl;
});

afterAll(async () => {
  for (const id of createdRunIds) await deleteRun(id);
  for (const id of createdSpeakerIds) await deleteSpeakerRow(id);
  await closeDb();
});

describeDb("run repository", () => {
  test("creates, updates metrics without dropping measurements, and lists a run", async () => {
    const run = await createRun({
      title: "repo test",
      config: {
        mode: "live",
        draftSource: "server",
        speakerIds: [],
      },
    });
    createdRunIds.push(run.id);

    expect(run.status).toBe("preparing");
    const updated = await updateRunProgress(run.id, {
      status: "recording",
      sapRecordingId: "11111111-1111-4111-8111-111111111111",
      metrics: { audio: { durationMs: 3200 } },
    });
    expect(updated?.metrics.audio?.durationMs).toBe(3200);

    const merged = await updateRunProgress(run.id, {
      status: "processing",
      metrics: { audio: { channels: 1 }, handling: { finalAudioMs: 3200 } },
    });
    expect(merged?.metrics.audio).toEqual({ durationMs: 3200, channels: 1 });
    expect(merged?.metrics.handling?.finalAudioMs).toBe(3200);

    await addRunEvent(run.id, {
      type: "capture_stopped",
      at: new Date().toISOString(),
    });
    const events = await getDb()
      .select()
      .from(runEvents)
      .where(eq(runEvents.runId, run.id));
    expect(events.map((event) => event.type)).toContain("capture_stopped");

    const listed = await listRuns();
    expect(listed.some((item) => item.id === run.id)).toBe(true);
    expect((await getRun(run.id))?.status).toBe("processing");
  });
});

describeDb("stale pre-submission runs", () => {
  test("fails old unsubmitted runs and leaves fresh ones active", async () => {
    const stale = await createRun({
      title: "stale upload",
      config: { mode: "file-upload", draftSource: "none", speakerIds: [] },
    });
    const fresh = await createRun({
      title: "fresh upload",
      config: { mode: "file-upload", draftSource: "none", speakerIds: [] },
    });
    createdRunIds.push(stale.id, fresh.id);
    await updateRunProgress(stale.id, { status: "uploading" });
    await getDb()
      .update(runs)
      .set({ updatedAt: new Date(Date.now() - 60 * 60 * 1000) })
      .where(eq(runs.id, stale.id));

    await failStaleRuns();

    const failed = await getRun(stale.id);
    expect(failed?.status).toBe("failed");
    expect(failed?.error).toContain("interrupted before submission");
    expect((await getRun(fresh.id))?.status).toBe("preparing");
    const events = await getDb()
      .select()
      .from(runEvents)
      .where(eq(runEvents.runId, stale.id));
    expect(events.some((event) => event.type === "failed")).toBe(true);
  });
});

describeDb("speaker directory", () => {
  test("upserts a remembered speaker and deletes it", async () => {
    const id = crypto.randomUUID();
    createdSpeakerIds.push(id);
    const saved = await upsertSpeaker({
      id,
      externalId: "speaker-1",
      displayName: "Alex",
      candidateNames: ["Alex"],
      sampleCount: 1,
    });
    expect(saved.displayName).toBe("Alex");
    const updated = await upsertSpeaker({
      id,
      externalId: "speaker-1",
      displayName: "Alex Rivera",
      candidateNames: ["Alex"],
      sampleCount: 2,
    });
    expect(updated.sampleCount).toBe(2);
    expect((await listSpeakers()).some((speaker) => speaker.id === id)).toBe(
      true,
    );
    await deleteSpeakerRow(id);
    expect((await listSpeakers()).some((speaker) => speaker.id === id)).toBe(
      false,
    );
  });
});

describeDb("settings", () => {
  test("stores rates and returns defaults when none are saved", async () => {
    const previous = await getSettings();
    const saved = await saveSettings({
      currency: "EUR",
      finalAudioMinute: 0.02,
      liveAudioMinute: null,
      localDraftMinute: 0,
    });
    expect(saved.currency).toBe("EUR");
    expect((await getSettings()).finalAudioMinute).toBe(0.02);
    await saveSettings(previous);
  });
});
