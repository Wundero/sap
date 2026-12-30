import { sql } from "drizzle-orm";
import {
  index,
  integer,
  jsonb,
  pgTable,
  serial,
  text,
  timestamp,
  uuid,
} from "drizzle-orm/pg-core";
import type { RunMetrics } from "../analytics";
import type { RunConfig, RunMode, RunStatus } from "../domain";

export const runs = pgTable(
  "runs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    title: text("title"),
    mode: text("mode").$type<RunMode>().notNull(),
    config: jsonb("config").$type<RunConfig>().notNull(),
    status: text("status").$type<RunStatus>().notNull().default("preparing"),
    sapRecordingId: uuid("sap_recording_id"),
    sapJobId: uuid("sap_job_id"),
    sapAudioId: uuid("sap_audio_id"),
    transcript: jsonb("transcript").$type<unknown>(),
    metrics: jsonb("metrics")
      .$type<RunMetrics>()
      .notNull()
      .default(sql`'{}'::jsonb`),
    error: text("error"),
    createdAt: timestamp("created_at", { withTimezone: true })
      .notNull()
      .defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true })
      .notNull()
      .defaultNow(),
    submittedAt: timestamp("submitted_at", { withTimezone: true }),
    completedAt: timestamp("completed_at", { withTimezone: true }),
  },
  (table) => [
    index("runs_created_at_idx").on(table.createdAt),
    index("runs_status_idx").on(table.status),
  ],
);

export const runEvents = pgTable(
  "run_events",
  {
    id: serial("id").primaryKey(),
    runId: uuid("run_id")
      .notNull()
      .references(() => runs.id, { onDelete: "cascade" }),
    type: text("type").notNull(),
    at: timestamp("at", { withTimezone: true }).notNull().defaultNow(),
    data: jsonb("data")
      .$type<Record<string, unknown>>()
      .notNull()
      .default(sql`'{}'::jsonb`),
  },
  (table) => [index("run_events_run_id_idx").on(table.runId, table.at)],
);

export const speakers = pgTable("speakers", {
  id: uuid("id").primaryKey(),
  externalId: text("external_id").notNull(),
  displayName: text("display_name"),
  candidateNames: jsonb("candidate_names")
    .$type<string[]>()
    .notNull()
    .default(sql`'[]'::jsonb`),
  sampleCount: integer("sample_count").notNull().default(0),
  createdAt: timestamp("created_at", { withTimezone: true })
    .notNull()
    .defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true })
    .notNull()
    .defaultNow(),
});

export const settings = pgTable("settings", {
  key: text("key").primaryKey(),
  value: jsonb("value").$type<unknown>().notNull(),
});

export type RunRow = typeof runs.$inferSelect;
export type RunEventRow = typeof runEvents.$inferSelect;
export type SpeakerRow = typeof speakers.$inferSelect;
