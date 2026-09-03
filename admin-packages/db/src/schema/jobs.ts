import { relations, sql } from "drizzle-orm";
import {
  index,
  integer,
  jsonb,
  pgTable,
  primaryKey,
  text,
  timestamp,
  uuid,
  varchar,
} from "drizzle-orm/pg-core";

export const jobs = pgTable(
  "jobs",
  {
    jobId: uuid("job_id").primaryKey().default(sql`uuid_generate_v4()`),
    status: varchar("status", { length: 32 }).notNull().default("pending"),
    requestJson: jsonb("request_json").notNull(),
    webhookUrl: text("webhook_url"),
    createdAt: timestamp("created_at", { withTimezone: true })
      .defaultNow()
      .notNull(),
    completedAt: timestamp("completed_at", { withTimezone: true }),
    errorMessage: text("error_message"),
    resultJson: jsonb("result_json"),
  },
  (table) => [
    index("idx_jobs_status").on(table.status),
    index("idx_jobs_created_at").on(table.createdAt),
  ],
);

export const jobStages = pgTable(
  "job_stages",
  {
    jobId: uuid("job_id")
      .notNull()
      .references(() => jobs.jobId, { onDelete: "cascade" }),
    stageName: varchar("stage_name", { length: 64 }).notNull(),
    status: varchar("status", { length: 32 }).notNull().default("pending"),
    startedAt: timestamp("started_at", { withTimezone: true }),
    completedAt: timestamp("completed_at", { withTimezone: true }),
    attemptCount: integer("attempt_count").default(0),
    errorMessage: text("error_message"),
  },
  (table) => [
    primaryKey({ columns: [table.jobId, table.stageName] }),
    index("idx_job_stages_stage_name").on(table.stageName),
  ],
);

export const jobsRelations = relations(jobs, ({ many }) => ({
  stages: many(jobStages),
}));

export const jobStagesRelations = relations(jobStages, ({ one }) => ({
  job: one(jobs, {
    fields: [jobStages.jobId],
    references: [jobs.jobId],
  }),
}));
