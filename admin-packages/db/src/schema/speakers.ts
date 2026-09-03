import { relations, sql } from "drizzle-orm";
import {
  customType,
  doublePrecision,
  index,
  pgTable,
  text,
  timestamp,
  uniqueIndex,
  uuid,
  varchar,
} from "drizzle-orm/pg-core";

/**
 * pgvector `vector(192)` column. The width matches the 3D-Speaker ERes2Net
 * base model output (see `sap_core::enrollment::SPEAKER_EMBEDDING_DIM = 192`).
 */
export const vector = customType<{ data: string | null }>({
  dataType: () => "vector(192)",
  toDriver: (value: string | null) => value,
  fromDriver: (value: unknown) => value as string | null,
});

export const speakerEnrollments = pgTable(
  "speaker_enrollments",
  {
    speakerId: uuid("speaker_id").primaryKey().default(sql`uuid_generate_v4()`),
    userId: varchar("user_id", { length: 256 }).notNull(),
    displayName: varchar("display_name", { length: 256 }),
    createdAt: timestamp("created_at", { withTimezone: true })
      .defaultNow()
      .notNull(),
  },
  (table) => [uniqueIndex("idx_speaker_enrollments_user_id").on(table.userId)],
);

export const speakerSamples = pgTable(
  "speaker_samples",
  {
    sampleId: uuid("sample_id").primaryKey().default(sql`uuid_generate_v4()`),
    speakerId: uuid("speaker_id")
      .notNull()
      .references(() => speakerEnrollments.speakerId, { onDelete: "cascade" }),
    embedding: vector("embedding"),
    audioPath: text("audio_path").notNull(),
    confidence: doublePrecision("confidence"),
    createdAt: timestamp("created_at", { withTimezone: true })
      .defaultNow()
      .notNull(),
  },
  (table) => [index("idx_speaker_samples_speaker_id").on(table.speakerId)],
);

export const speakerEnrollmentsRelations = relations(
  speakerEnrollments,
  ({ many }) => ({
    samples: many(speakerSamples),
  }),
);

export const speakerSamplesRelations = relations(speakerSamples, ({ one }) => ({
  enrollment: one(speakerEnrollments, {
    fields: [speakerSamples.speakerId],
    references: [speakerEnrollments.speakerId],
  }),
}));
