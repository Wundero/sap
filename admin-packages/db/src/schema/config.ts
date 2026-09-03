import { jsonb, pgTable, timestamp, varchar } from "drizzle-orm/pg-core";

export const serviceConfig = pgTable("service_config", {
  key: varchar("key", { length: 128 }).primaryKey(),
  value: jsonb("value").notNull(),
  updatedAt: timestamp("updated_at", { withTimezone: true })
    .defaultNow()
    .notNull(),
});
