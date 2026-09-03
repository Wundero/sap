import { TRPCError } from "@trpc/server";
import { count, desc, eq, sql } from "drizzle-orm";
import { z } from "zod";

import { db } from "@sap-admin/db";
import { liveSessions } from "@sap-admin/db/schema";

import { protectedProcedure, router } from "../trpc";

const listInput = z.object({
  limit: z.number().int().min(1).max(200).default(50),
  offset: z.number().int().min(0).default(0),
  state: z.enum(["open", "closed", "expired"]).optional(),
});

const getInput = z.object({
  sessionId: z.string().uuid(),
});

export const liveRouter = router({
  list: protectedProcedure.input(listInput).query(async ({ input }) => {
    const where = input.state ? eq(liveSessions.state, input.state) : undefined;

    const rows = await db
      .select()
      .from(liveSessions)
      .where(where)
      .orderBy(desc(liveSessions.startedAt))
      .limit(input.limit)
      .offset(input.offset);

    const [totalRow] = await db
      .select({ count: count() })
      .from(liveSessions)
      .where(where);

    return { items: rows, total: totalRow?.count ?? 0 };
  }),

  get: protectedProcedure.input(getInput).query(async ({ input }) => {
    const [row] = await db
      .select()
      .from(liveSessions)
      .where(eq(liveSessions.sessionId, input.sessionId))
      .limit(1);

    if (!row) {
      throw new TRPCError({ code: "NOT_FOUND", message: "Session not found" });
    }

    return row;
  }),

  stats: protectedProcedure.query(async () => {
    const startOfToday = new Date();
    startOfToday.setHours(0, 0, 0, 0);

    const [stats] = await db
      .select({
        active: sql<number>`count(*) filter (where ${liveSessions.state} = 'open')`,
        totalToday: sql<number>`count(*) filter (where ${liveSessions.startedAt} >= ${startOfToday.toISOString()})`,
        avgDurationSeconds: sql<number>`avg(${liveSessions.durationSeconds})`,
      })
      .from(liveSessions);

    return (
      stats ?? { active: 0, totalToday: 0, avgDurationSeconds: null }
    );
  }),
});
