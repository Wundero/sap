import { eq } from "drizzle-orm";
import { z } from "zod";

import { db } from "@sap-admin/db";
import { serviceConfig } from "@sap-admin/db/schema";

import { adminProcedure, protectedProcedure, router } from "../trpc";

export const configRouter = router({
  getAll: protectedProcedure.query(async () => {
    return db.select().from(serviceConfig).orderBy(serviceConfig.key);
  }),

  get: protectedProcedure
    .input(z.object({ key: z.string().min(1).max(128) }))
    .query(async ({ input }) => {
      const [row] = await db
        .select()
        .from(serviceConfig)
        .where(eq(serviceConfig.key, input.key))
        .limit(1);
      return row ?? null;
    }),

  set: adminProcedure
    .input(z.object({ key: z.string().min(1).max(128), value: z.unknown() }))
    .mutation(async ({ input }) => {
      const [row] = await db
        .insert(serviceConfig)
        .values({ key: input.key, value: input.value })
        .onConflictDoUpdate({
          target: serviceConfig.key,
          set: { value: input.value, updatedAt: new Date() },
        })
        .returning();
      return row;
    }),
});
