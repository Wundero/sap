import { desc } from "drizzle-orm";
import {
  bigint,
  bigserial,
  doublePrecision,
  index,
  jsonb,
  pgTable,
  text,
  timestamp,
  uuid,
  varchar,
} from "drizzle-orm/pg-core";

/**
 * One row per completed run (job / live session / conversation / tts stream).
 * Raw per-run billing source; mirrors migrations/005_usage_events.sql.
 */
export const usageEvents = pgTable(
  "usage_events",
  {
    id: bigserial("id", { mode: "number" }).primaryKey(),
    externalId: varchar("external_id", { length: 256 }),
    runId: uuid("run_id").notNull(),
    eventType: varchar("event_type", { length: 32 }).notNull(),
    metadata: jsonb("metadata"),
    modelName: varchar("model_name", { length: 128 }),
    modelVersion: varchar("model_version", { length: 64 }),
    inputTokens: bigint("input_tokens", { mode: "number" }).notNull().default(0),
    inputCachedTokens: bigint("input_cached_tokens", { mode: "number" })
      .notNull()
      .default(0),
    outputTokens: bigint("output_tokens", { mode: "number" })
      .notNull()
      .default(0),
    audioSeconds: doublePrecision("audio_seconds").notNull().default(0),
    audioBytes: bigint("audio_bytes", { mode: "number" }).notNull().default(0),
    totalDurationMs: bigint("total_duration_ms", { mode: "number" })
      .notNull()
      .default(0),
    stageDurations: jsonb("stage_durations"),
    queueWaitMs: bigint("queue_wait_ms", { mode: "number" })
      .notNull()
      .default(0),
    escalationCount: bigint("escalation_count", { mode: "number" })
      .notNull()
      .default(0),
    turnCount: bigint("turn_count", { mode: "number" }).notNull().default(0),
    status: varchar("status", { length: 32 }).notNull().default("completed"),
    errorMessage: text("error_message"),
    createdAt: timestamp("created_at", { withTimezone: true })
      .defaultNow()
      .notNull(),
  },
  (table) => [
    index("idx_usage_events_external_id").on(table.externalId),
    index("idx_usage_events_run_id").on(table.runId),
    index("idx_usage_events_created_at").on(table.createdAt),
    index("idx_usage_events_event_type").on(table.eventType),
    index("idx_usage_events_external_created").on(
      table.externalId,
      desc(table.createdAt),
    ),
  ],
);

export type UsageEvent = typeof usageEvents.$inferSelect;
export type NewUsageEvent = typeof usageEvents.$inferInsert;
