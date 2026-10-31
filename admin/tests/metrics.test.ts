import { afterAll, beforeAll, describe, expect, test } from "bun:test";

import type { Context } from "@sap-admin/api/context";
import { appRouter } from "@sap-admin/api/routers/index";
import { createCallerFactory } from "@sap-admin/api/trpc";
import { db } from "@sap-admin/db";
import { usageEvents, type NewUsageEvent } from "@sap-admin/db/schema";
import { inArray } from "drizzle-orm";

const createCaller = createCallerFactory(appRouter);

const user: Context["user"] = {
  id: "u-metrics",
  name: "Metrics",
  email: "metrics@test.local",
  emailVerified: true,
  image: null,
  role: "user",
  createdAt: new Date(),
  updatedAt: new Date(),
};

function makeContext(): Context {
  return { db, user, session: null };
}

/** Main seed window: summary / byExternalId / timeSeries / runDetail. */
const RANGE_A = {
  from: "2026-09-10T00:00:00.000Z",
  to: "2026-09-10T23:59:59.999Z",
};

/** Outlier seed window, kept separate so it never pollutes other tests. */
const RANGE_B = {
  from: "2026-09-11T00:00:00.000Z",
  to: "2026-09-11T23:59:59.999Z",
};

const uid = (): string => crypto.randomUUID();

const runIds: string[] = [];
const outlierRunIds: string[] = [];

const mainSeeds: NewUsageEvent[] = [
  {
    runId: uid(),
    externalId: "ext-a",
    eventType: "transcription",
    inputTokens: 100,
    inputCachedTokens: 20,
    outputTokens: 50,
    audioSeconds: 10.5,
    totalDurationMs: 1000,
    escalationCount: 2,
    createdAt: new Date("2026-09-10T08:00:00.000Z"),
  },
  {
    runId: uid(),
    externalId: "ext-a",
    eventType: "transcription",
    inputTokens: 200,
    outputTokens: 100,
    audioSeconds: 5,
    totalDurationMs: 2000,
    createdAt: new Date("2026-09-10T08:30:00.000Z"),
  },
  {
    runId: uid(),
    externalId: "ext-b",
    eventType: "transcription",
    inputTokens: 300,
    outputTokens: 150,
    audioSeconds: 7.5,
    totalDurationMs: 3000,
    escalationCount: 1,
    status: "failed",
    errorMessage: "boom",
    createdAt: new Date("2026-09-10T09:00:00.000Z"),
  },
  {
    runId: uid(),
    externalId: "ext-c",
    eventType: "transcription",
    metadata: { source: "metrics-test" },
    modelName: "qwen3-asr",
    modelVersion: "1.0.0",
    inputTokens: 400,
    outputTokens: 200,
    audioSeconds: 12.5,
    totalDurationMs: 4000,
    stageDurations: { preprocess: 100, diarize: 200 },
    createdAt: new Date("2026-09-10T08:15:00.000Z"),
  },
];

const detailRunId = mainSeeds[3]?.runId ?? "";

/** 15 near-empty runs + 1 big run: cutoff (k=3) ≈ 814, big run flags. */
const outlierSeeds: NewUsageEvent[] = [
  ...Array.from({ length: 15 }, () => ({
    runId: uid(),
    externalId: "ext-small",
    eventType: "transcription",
    inputTokens: 10,
    createdAt: new Date("2026-09-11T10:00:00.000Z"),
  })),
  {
    runId: uid(),
    externalId: "ext-outlier",
    eventType: "transcription",
    inputTokens: 1000,
    createdAt: new Date("2026-09-11T10:00:00.000Z"),
  },
];

const bigOutlierRunId = outlierSeeds[outlierSeeds.length - 1]?.runId ?? "";

beforeAll(async () => {
  for (const seed of mainSeeds) runIds.push(seed.runId);
  for (const seed of outlierSeeds) outlierRunIds.push(seed.runId);
  await db.insert(usageEvents).values([...mainSeeds, ...outlierSeeds]);
});

afterAll(async () => {
  await db
    .delete(usageEvents)
    .where(inArray(usageEvents.runId, [...runIds, ...outlierRunIds]));
});

describe("metrics router", () => {
  test("summary aggregates runs, tokens, audio, escalations, failures, distinct external ids", async () => {
    const caller = createCaller(makeContext());

    const summary = await caller.metrics.summary(RANGE_A);

    expect(summary.runs).toBe(4);
    expect(summary.inputTokens).toBe(1000);
    expect(summary.inputCachedTokens).toBe(20);
    expect(summary.outputTokens).toBe(500);
    expect(summary.audioSeconds).toBe(35.5);
    expect(summary.totalDurationMs).toBe(10000);
    expect(summary.escalations).toBe(3);
    expect(summary.failures).toBe(1);
    expect(summary.distinctExternalIds).toBe(3);
  });

  test("byExternalId groups by external id ordered by runs desc", async () => {
    const caller = createCaller(makeContext());

    const rows = await caller.metrics.byExternalId(RANGE_A);

    expect(rows).toHaveLength(3);
    expect(rows[0]?.externalId).toBe("ext-a");

    const extA = rows.find((r) => r.externalId === "ext-a");
    expect(extA?.runs).toBe(2);
    expect(extA?.inputTokens).toBe(300);
    expect(extA?.outputTokens).toBe(150);
    expect(extA?.audioSeconds).toBe(15.5);
    expect(extA?.avgDurationMs).toBe(1500);

    const limited = await caller.metrics.byExternalId({ ...RANGE_A, limit: 1 });
    expect(limited).toHaveLength(1);
    expect(limited[0]?.externalId).toBe("ext-a");
  });

  test("timeSeries buckets by hour ascending with optional external id filter", async () => {
    const caller = createCaller(makeContext());

    const buckets = await caller.metrics.timeSeries({
      ...RANGE_A,
      granularity: "hour",
    });

    expect(buckets).toHaveLength(2);
    expect(buckets[0]?.runs).toBe(3);
    expect(buckets[1]?.runs).toBe(1);
    expect(buckets.reduce((acc, b) => acc + b.runs, 0)).toBe(4);
    expect(buckets[0]?.bucket.getTime()).toBeLessThan(
      buckets[1]?.bucket.getTime(),
    );

    const filtered = await caller.metrics.timeSeries({
      ...RANGE_A,
      granularity: "hour",
      externalId: "ext-a",
    });
    expect(filtered).toHaveLength(1);
    expect(filtered[0]?.runs).toBe(2);
    expect(filtered[0]?.inputTokens).toBe(300);
    expect(filtered[0]?.outputTokens).toBe(150);
  });

  test("outliers returns runs exceeding mean + threshold * stddev", async () => {
    const caller = createCaller(makeContext());

    const outliers = await caller.metrics.outliers({
      ...RANGE_B,
      metric: "tokens",
    });

    expect(outliers).toHaveLength(1);
    expect(outliers[0]?.runId).toBe(bigOutlierRunId);
    expect(outliers[0]?.externalId).toBe("ext-outlier");
    expect(outliers[0]?.value).toBe(1000);

    const none = await caller.metrics.outliers({
      ...RANGE_B,
      metric: "tokens",
      threshold: 6,
    });
    expect(none).toEqual([]);
  });

  test("runDetail returns seeded run with stage durations, model identity, metadata", async () => {
    const caller = createCaller(makeContext());

    const row = await caller.metrics.runDetail({ runId: detailRunId });

    expect(row?.runId).toBe(detailRunId);
    expect(row?.externalId).toBe("ext-c");
    expect(row?.modelName).toBe("qwen3-asr");
    expect(row?.modelVersion).toBe("1.0.0");
    expect(row?.inputTokens).toBe(400);
    expect(row?.outputTokens).toBe(200);
    expect(row?.status).toBe("completed");
    expect(row?.stageDurations).toEqual({ preprocess: 100, diarize: 200 });
    expect(row?.metadata).toEqual({ source: "metrics-test" });

    const missing = await caller.metrics.runDetail({
      runId: "00000000-0000-4000-8000-000000000000",
    });
    expect(missing).toBeNull();
  });
});
