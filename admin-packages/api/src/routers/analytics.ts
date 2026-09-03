import { and, count, desc, eq, gte, isNotNull, lte, sql } from "drizzle-orm";
import { z } from "zod";

import { db } from "@sap-admin/db";
import { jobStages, jobs } from "@sap-admin/db/schema";

import { protectedProcedure, router } from "../trpc";
import type { TranscriptResult } from "../types";

const timeRangeInput = z.object({
  from: z.string().datetime(),
  to: z.string().datetime(),
});

export const analyticsRouter = router({
  summary: protectedProcedure.query(async () => {
    const startOfToday = new Date();
    startOfToday.setHours(0, 0, 0, 0);

    const [totals] = await db
      .select({
        total: count(),
        completed: sql<number>`count(*) filter (where ${jobs.status} = 'completed')`,
        failed: sql<number>`count(*) filter (where ${jobs.status} = 'failed')`,
        today: sql<number>`count(*) filter (where ${jobs.createdAt} >= ${startOfToday.toISOString()})`,
      })
      .from(jobs);

    const [avg] = await db
      .select({
        avgSeconds: sql<number>`extract(epoch from avg(${jobs.completedAt} - ${jobs.createdAt}))`,
      })
      .from(jobs)
      .where(and(isNotNull(jobs.completedAt), isNotNull(jobs.createdAt)));

    const completed = await db
      .select({ resultJson: jobs.resultJson })
      .from(jobs)
      .where(eq(jobs.status, "completed"))
      .orderBy(desc(jobs.createdAt))
      .limit(500);

    let escalatedJobs = 0;
    let flaggedJobs = 0;
    for (const row of completed) {
      const result = row.resultJson as TranscriptResult | null;
      const segments = result?.segments ?? [];
      if (segments.some((s) => s.escalated)) escalatedJobs += 1;
      if (segments.some((s) => s.flagged_for_review)) flaggedJobs += 1;
    }

    const completedCount = totals?.completed ?? 0;
    const totalCount = totals?.total ?? 0;

    return {
      totalJobs: totalCount,
      totalJobsToday: totals?.today ?? 0,
      completionRate: totalCount ? (completedCount / totalCount) * 100 : 0,
      avgProcessingSeconds: avg?.avgSeconds ?? null,
      escalationRate: completedCount ? (escalatedJobs / completedCount) * 100 : 0,
      qaFlagRate: completedCount ? (flaggedJobs / completedCount) * 100 : 0,
    };
  }),

  throughput: protectedProcedure
    .input(timeRangeInput.extend({ granularity: z.enum(["hour", "day"]) }))
    .query(async ({ input }) => {
      const bucket = input.granularity === "hour" ? "hour" : "day";
      const rows = await db
        .select({
          bucket: sql<string>`date_trunc(${bucket}, ${jobs.createdAt})`,
          submitted: count(),
          completed: sql<number>`count(*) filter (where ${jobs.status} = 'completed')`,
          avgLatencySeconds: sql<number>`extract(epoch from avg(${jobs.completedAt} - ${jobs.createdAt}))`,
        })
        .from(jobs)
        .where(
          and(
            gte(jobs.createdAt, new Date(input.from)),
            lte(jobs.createdAt, new Date(input.to)),
          ),
        )
        .groupBy(sql`1`)
        .orderBy(sql`1`);

      return rows;
    }),

  errors: protectedProcedure.query(async () => {
    const topMessages = await db
      .select({ errorMessage: jobs.errorMessage, count: count() })
      .from(jobs)
      .where(isNotNull(jobs.errorMessage))
      .groupBy(jobs.errorMessage)
      .orderBy(desc(count()))
      .limit(10);

    const byStage = await db
      .select({ stageName: jobStages.stageName, count: count() })
      .from(jobStages)
      .where(isNotNull(jobStages.errorMessage))
      .groupBy(jobStages.stageName)
      .orderBy(desc(count()));

    return { topMessages, byStage };
  }),

  escalations: protectedProcedure
    .input(timeRangeInput)
    .query(async ({ input }) => {
      const completed = await db
        .select({ createdAt: jobs.createdAt, resultJson: jobs.resultJson })
        .from(jobs)
        .where(
          and(
            eq(jobs.status, "completed"),
            gte(jobs.createdAt, new Date(input.from)),
            lte(jobs.createdAt, new Date(input.to)),
          ),
        )
        .orderBy(desc(jobs.createdAt))
        .limit(1000);

      interface Bucket {
        escalated: number;
        total: number;
        beforeSum: number;
        beforeCount: number;
        afterSum: number;
        afterCount: number;
      }

      const byDay = new Map<string, Bucket>();

      for (const row of completed) {
        const result = row.resultJson as TranscriptResult | null;
        const day = row.createdAt.toISOString().slice(0, 10);
        const bucket = byDay.get(day) ?? {
          escalated: 0,
          total: 0,
          beforeSum: 0,
          beforeCount: 0,
          afterSum: 0,
          afterCount: 0,
        };
        bucket.total += 1;

        const escalatedSegments = (result?.segments ?? []).filter(
          (s) => s.escalated,
        );
        if (escalatedSegments.length) bucket.escalated += 1;

        for (const s of escalatedSegments) {
          const before = s.hypotheses?.[0]?.confidence ?? s.confidence;
          bucket.beforeSum += before;
          bucket.beforeCount += 1;
          bucket.afterSum += s.agreement_score ?? s.confidence;
          bucket.afterCount += 1;
        }

        byDay.set(day, bucket);
      }

      return Array.from(byDay.entries())
        .map(([day, b]) => ({
          day,
          escalationRate: b.total ? (b.escalated / b.total) * 100 : 0,
          avgConfidenceBefore: b.beforeCount ? b.beforeSum / b.beforeCount : null,
          avgConfidenceAfter: b.afterCount ? b.afterSum / b.afterCount : null,
        }))
        .sort((a, b) => a.day.localeCompare(b.day));
    }),
});
