import { sql } from "drizzle-orm";

import { db } from "@sap-admin/db";

import { protectedProcedure, publicProcedure, router } from "../trpc";
import { analyticsRouter } from "./analytics";
import { configRouter } from "./config";
import { jobsRouter } from "./jobs";
import { liveRouter } from "./live";
import { metricsRouter } from "./metrics";

export const appRouter = router({
  healthCheck: publicProcedure.query(async () => {
    let dbOk = true;
    try {
      await db.execute(sql`SELECT 1`);
    } catch {
      dbOk = false;
    }
    return {
      status: dbOk ? "ok" : "degraded",
      dbOk,
      timestamp: new Date().toISOString(),
    };
  }),

  privateData: protectedProcedure.query(() => ({
    message: "This is private data",
  })),

  jobs: jobsRouter,
  analytics: analyticsRouter,
  config: configRouter,
  live: liveRouter,
  metrics: metricsRouter,
});

export type AppRouter = typeof appRouter;
