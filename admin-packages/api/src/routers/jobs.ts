import { TRPCError } from "@trpc/server";
import { and, count, desc, eq, inArray, isNotNull, sql } from "drizzle-orm";
import { z } from "zod";

import { db } from "@sap-admin/db";
import { jobStages, jobs } from "@sap-admin/db/schema";

import { PIPELINE_STAGES } from "../pipeline";
import { protectedProcedure, router } from "../trpc";
import type { TranscriptResult } from "../types";

const listInput = z.object({
  limit: z.number().int().min(1).max(200).default(50),
  offset: z.number().int().min(0).default(0),
  status: z.string().min(1).optional(),
});

const getInput = z.object({
  jobId: z.string().uuid(),
});

export const jobsRouter = router({
  list: protectedProcedure.input(listInput).query(async ({ input }) => {
    const where = input.status ? eq(jobs.status, input.status) : undefined;

    const rows = await db
      .select()
      .from(jobs)
      .where(where)
      .orderBy(desc(jobs.createdAt))
      .limit(input.limit)
      .offset(input.offset);

    const [totalRow] = await db
      .select({ count: count() })
      .from(jobs)
      .where(where);

    const [avgRow] = await db
      .select({
        avgSeconds: sql<number>`extract(epoch from avg(${jobs.completedAt} - ${jobs.createdAt}))`,
      })
      .from(jobs)
      .where(and(isNotNull(jobs.completedAt), isNotNull(jobs.createdAt)));

    const avgSeconds = avgRow?.avgSeconds ?? null;

    const jobIds = rows.map((r) => r.jobId);
    const stageRows = jobIds.length
      ? await db
          .select()
          .from(jobStages)
          .where(inArray(jobStages.jobId, jobIds))
      : [];

    const stagesByJob = new Map<string, typeof stageRows>();
    for (const s of stageRows) {
      const arr = stagesByJob.get(s.jobId) ?? [];
      arr.push(s);
      stagesByJob.set(s.jobId, arr);
    }

    const now = Date.now();

    const items = rows.map((job) => {
      const stages = stagesByJob.get(job.jobId) ?? [];
      const completed = stages.filter((s) => s.status === "completed");
      const lastCompleted = completed.length
        ? completed.reduce((a, b) =>
            (a.completedAt?.getTime() ?? 0) > (b.completedAt?.getTime() ?? 0)
              ? a
              : b,
          )
        : null;
      const currentIndex = lastCompleted
        ? PIPELINE_STAGES.findIndex((s) => s.name === lastCompleted.stageName)
        : -1;

      const elapsedSeconds = (now - job.createdAt.getTime()) / 1000;
      const etaSeconds =
        avgSeconds !== null && avgSeconds > elapsedSeconds
          ? Math.round(avgSeconds - elapsedSeconds)
          : null;

      return {
        jobId: job.jobId,
        status: job.status,
        createdAt: job.createdAt,
        completedAt: job.completedAt,
        errorMessage: job.errorMessage,
        webhookUrl: job.webhookUrl,
        stageProgress: {
          completed: completed.length,
          total: PIPELINE_STAGES.length,
          currentStage:
            currentIndex >= 0 ? PIPELINE_STAGES[currentIndex]?.name : null,
          currentStageLabel:
            currentIndex >= 0 ? PIPELINE_STAGES[currentIndex]?.label : null,
        },
        etaSeconds,
      };
    });

    return { items, total: totalRow?.count ?? 0 };
  }),

  get: protectedProcedure.input(getInput).query(async ({ input }) => {
    const [job] = await db
      .select()
      .from(jobs)
      .where(eq(jobs.jobId, input.jobId))
      .limit(1);

    if (!job) {
      throw new TRPCError({ code: "NOT_FOUND", message: "Job not found" });
    }

    const stages = await db
      .select()
      .from(jobStages)
      .where(eq(jobStages.jobId, input.jobId))
      .orderBy(jobStages.stageName);

    const result = job.resultJson as TranscriptResult | null;

    return { job, stages, result };
  }),

  segments: protectedProcedure.input(getInput).query(async ({ input }) => {
    const [job] = await db
      .select()
      .from(jobs)
      .where(eq(jobs.jobId, input.jobId))
      .limit(1);

    const result = job?.resultJson as TranscriptResult | null;
    return result?.segments ?? [];
  }),
});
