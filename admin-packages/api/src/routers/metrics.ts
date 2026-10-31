import {
  and,
  count,
  countDistinct,
  desc,
  eq,
  gt,
  gte,
  isNotNull,
  lte,
  sql,
  type SQL,
} from "drizzle-orm";
import { z } from "zod";

import { db } from "@sap-admin/db";
import { usageEvents } from "@sap-admin/db/schema";

import { protectedProcedure, router } from "../trpc";

const timeRangeInput = z.object({
  from: z.string().datetime(),
  to: z.string().datetime(),
});

const outlierMetric = z.enum(["tokens", "duration", "audio"]);

/** Per-run metric value expression, keyed exhaustively by `outlierMetric`. */
const metricValue: Record<z.infer<typeof outlierMetric>, SQL<number>> = {
  tokens: sql<number>`(${usageEvents.inputTokens} + ${usageEvents.outputTokens})::float8`,
  duration: sql<number>`${usageEvents.totalDurationMs}::float8`,
  audio: sql<number>`${usageEvents.audioSeconds}::float8`,
};

export const metricsRouter = router({
  summary: protectedProcedure
    .input(timeRangeInput)
    .query(async ({ input }) => {
      const [row] = await db
        .select({
          runs: count(),
          inputTokens: sql<number>`coalesce(sum(${usageEvents.inputTokens}), 0)::float8`,
          inputCachedTokens: sql<number>`coalesce(sum(${usageEvents.inputCachedTokens}), 0)::float8`,
          outputTokens: sql<number>`coalesce(sum(${usageEvents.outputTokens}), 0)::float8`,
          audioSeconds: sql<number>`coalesce(sum(${usageEvents.audioSeconds}), 0)::float8`,
          totalDurationMs: sql<number>`coalesce(sum(${usageEvents.totalDurationMs}), 0)::float8`,
          escalations: sql<number>`coalesce(sum(${usageEvents.escalationCount}), 0)::float8`,
          failures: sql<number>`(count(*) filter (where ${usageEvents.status} = 'failed'))::int`,
          distinctExternalIds: countDistinct(usageEvents.externalId),
        })
        .from(usageEvents)
        .where(
          and(
            gte(usageEvents.createdAt, new Date(input.from)),
            lte(usageEvents.createdAt, new Date(input.to)),
          ),
        );

      return (
        row ?? {
          runs: 0,
          inputTokens: 0,
          inputCachedTokens: 0,
          outputTokens: 0,
          audioSeconds: 0,
          totalDurationMs: 0,
          escalations: 0,
          failures: 0,
          distinctExternalIds: 0,
        }
      );
    }),

  byExternalId: protectedProcedure
    .input(
      timeRangeInput.extend({
        limit: z.number().int().min(1).max(500).default(50),
      }),
    )
    .query(async ({ input }) => {
      return db
        .select({
          externalId: sql<string>`${usageEvents.externalId}`,
          runs: count(),
          inputTokens: sql<number>`coalesce(sum(${usageEvents.inputTokens}), 0)::float8`,
          outputTokens: sql<number>`coalesce(sum(${usageEvents.outputTokens}), 0)::float8`,
          audioSeconds: sql<number>`coalesce(sum(${usageEvents.audioSeconds}), 0)::float8`,
          avgDurationMs: sql<number>`round(coalesce(avg(${usageEvents.totalDurationMs}), 0)::float8)`,
        })
        .from(usageEvents)
        .where(
          and(
            gte(usageEvents.createdAt, new Date(input.from)),
            lte(usageEvents.createdAt, new Date(input.to)),
            isNotNull(usageEvents.externalId),
          ),
        )
        .groupBy(usageEvents.externalId)
        .orderBy(desc(count()))
        .limit(input.limit);
    }),

  timeSeries: protectedProcedure
    .input(
      timeRangeInput.extend({
        granularity: z.enum(["hour", "day"]),
        externalId: z.string().max(256).optional(),
      }),
    )
    .query(async ({ input }) => {
      const bucket = sql<Date>`date_trunc(${input.granularity}, ${usageEvents.createdAt})`.mapWith(
        (value) => new Date(String(value)),
      );
      const filters = [
        gte(usageEvents.createdAt, new Date(input.from)),
        lte(usageEvents.createdAt, new Date(input.to)),
      ];
      if (input.externalId !== undefined) {
        filters.push(eq(usageEvents.externalId, input.externalId));
      }

      return db
        .select({
          bucket,
          runs: count(),
          inputTokens: sql<number>`coalesce(sum(${usageEvents.inputTokens}), 0)::float8`,
          outputTokens: sql<number>`coalesce(sum(${usageEvents.outputTokens}), 0)::float8`,
          audioSeconds: sql<number>`coalesce(sum(${usageEvents.audioSeconds}), 0)::float8`,
        })
        .from(usageEvents)
        .where(and(...filters))
        .groupBy(sql`1`)
        .orderBy(sql`1`);
    }),

  outliers: protectedProcedure
    .input(
      timeRangeInput.extend({
        metric: outlierMetric,
        threshold: z.number().positive().default(3),
      }),
    )
    .query(async ({ input }) => {
      const value = metricValue[input.metric];
      const [stats] = await db
        .select({
          mean: sql<number | null>`avg(${value})::float8`,
          stddev: sql<number | null>`stddev_samp(${value})::float8`,
        })
        .from(usageEvents)
        .where(
          and(
            gte(usageEvents.createdAt, new Date(input.from)),
            lte(usageEvents.createdAt, new Date(input.to)),
          ),
        );

      if (!stats || stats.mean === null || stats.stddev === null) {
        return [];
      }

      const cutoff = stats.mean + input.threshold * stats.stddev;

      return db
        .select({
          runId: usageEvents.runId,
          externalId: usageEvents.externalId,
          value,
        })
        .from(usageEvents)
        .where(
          and(
            gte(usageEvents.createdAt, new Date(input.from)),
            lte(usageEvents.createdAt, new Date(input.to)),
            gt(value, cutoff),
          ),
        )
        .orderBy(desc(value));
    }),

  runDetail: protectedProcedure
    .input(z.object({ runId: z.string().uuid() }))
    .query(async ({ input }) => {
      const [row] = await db
        .select()
        .from(usageEvents)
        .where(eq(usageEvents.runId, input.runId))
        .limit(1);
      return row ?? null;
    }),
});
