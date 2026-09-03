import { relations, sql } from "drizzle-orm";
import {
  bigint,
  index,
  integer,
  pgTable,
  real,
  text,
  timestamp,
  uuid,
  varchar,
} from "drizzle-orm/pg-core";

/**
 * Live ASR session (forward-looking). Real session state lives in Redis
 * (live-transcription PRD §8: "No new Postgres schema is needed ... session
 * state lives in Redis"). This table mirrors the live-gateway session concept
 * so the admin dashboard has a durable surface to query; it is not yet
 * populated by any service.
 */
export const liveSessions = pgTable(
  "live_sessions",
  {
    sessionId: uuid("session_id").primaryKey().default(sql`uuid_generate_v4()`),
    state: varchar("state", { length: 32 }).notNull().default("open"),
    startedAt: timestamp("started_at", { withTimezone: true })
      .defaultNow()
      .notNull(),
    closedAt: timestamp("closed_at", { withTimezone: true }),
    durationSeconds: real("duration_seconds"),
    language: varchar("language", { length: 16 }),
    routing: varchar("routing", { length: 16 }).default("fallback"),
    chunksReceived: integer("chunks_received").default(0),
    recordingSizeBytes: bigint("recording_size_bytes", { mode: "number" }).default(
      0,
    ),
    recordingPath: text("recording_path"),
    jobId: uuid("job_id"),
    createdAt: timestamp("created_at", { withTimezone: true })
      .defaultNow()
      .notNull(),
  },
  (table) => [
    index("idx_live_sessions_state").on(table.state),
    index("idx_live_sessions_started_at").on(table.startedAt),
  ],
);

export const liveSessionsRelations = relations(liveSessions, () => ({}));
