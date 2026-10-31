//! Usage-event persistence: writes one `usage_events` row per completed run
//! (job / live session / conversation / tts stream) to Postgres for billing and
//! per-`external_id` analytics.
//!
//! [`UsageRecorder`] owns a lazy [`sqlx::PgPool`]. Calls to [`UsageRecorder::record`]
//! degrade gracefully: a database failure logs a warning, increments the
//! `sap.pipeline.usage_write_failures` OpenTelemetry counter, and returns
//! [`UsageError`] — it never panics.

use std::time::Duration;

use sap_core::usage::{UsageAccumulator, UsageContext, UsageStatus};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

/// Kind of run a [`UsageEvent`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventType {
    /// Asynchronous transcription job.
    Job,
    /// Live transcription session.
    Session,
    /// Voice-agent conversation.
    Conversation,
    /// Text-to-speech stream.
    Tts,
}

impl EventType {
    /// The `usage_events.event_type` column value for this variant.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Session => "session",
            Self::Conversation => "conversation",
            Self::Tts => "tts",
        }
    }
}

/// One row of the `usage_events` table.
///
/// `Eq` is intentionally not derived: `audio_seconds` is an `f64`, which has no
/// total order (`NaN != NaN`), so only `PartialEq` is sound.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct UsageEvent {
    /// Surrogate primary key; `None` on insert, filled by the DB on read.
    pub id: Option<i64>,
    /// Arbitrary caller-supplied grouping identifier.
    pub external_id: Option<String>,
    /// Pipeline run identifier (job/session/conversation/tts id).
    pub run_id: Uuid,
    /// `job` | `session` | `conversation` | `tts`.
    pub event_type: String,
    /// Arbitrary caller-supplied JSON metadata (JSONB).
    pub metadata: Option<serde_json::Value>,
    /// Dominant model name, if any model was invoked.
    pub model_name: Option<String>,
    /// Dominant model version, if any model was invoked.
    pub model_version: Option<String>,
    /// Total LLM input (prompt) tokens.
    pub input_tokens: i64,
    /// Total cached LLM input tokens.
    pub input_cached_tokens: i64,
    /// Total LLM output (completion) tokens.
    pub output_tokens: i64,
    /// Total audio seconds processed or generated.
    pub audio_seconds: f64,
    /// Total audio bytes processed or generated.
    pub audio_bytes: i64,
    /// Total run wall-clock time, in milliseconds.
    pub total_duration_ms: i64,
    /// Per-stage durations as `{"stage_name": <milliseconds>}` (JSONB).
    pub stage_durations: Option<serde_json::Value>,
    /// Time spent waiting in the queue before processing, in milliseconds.
    pub queue_wait_ms: i64,
    /// Number of escalation events triggered.
    pub escalation_count: i64,
    /// Number of conversational turns handled.
    pub turn_count: i64,
    /// Terminal run status: `completed` | `failed` | `cancelled`.
    pub status: String,
    /// Error message when the run failed; absent otherwise.
    pub error_message: Option<String>,
    /// Insert timestamp; `None` on insert, filled by the DB default.
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl UsageEvent {
    /// Build a row from a finished run's accumulator, context, and total duration.
    ///
    /// `id` and `created_at` are `None` (the DB fills them with defaults).
    /// `model_name`/`model_version` come from the dominant model (most calls);
    /// `status` is the `snake_case` of `acc.status`; `stage_durations` maps each
    /// stage to its duration in milliseconds.
    #[must_use]
    pub fn from_accumulator(
        run_id: Uuid,
        event_type: EventType,
        ctx: &UsageContext,
        acc: &UsageAccumulator,
        total_duration: Duration,
    ) -> Self {
        let (model_name, model_version) = acc
            .dominant_model()
            .map_or((None, None), |(name, version)| {
                (Some(name.to_string()), Some(version.to_string()))
            });

        let stage_durations = if acc.stage_durations.is_empty() {
            None
        } else {
            Some(serde_json::Value::Object(
                acc.stage_durations
                    .iter()
                    .map(|(stage, duration)| {
                        (
                            stage.clone(),
                            serde_json::json!(duration.as_secs_f64() * 1000.0),
                        )
                    })
                    .collect(),
            ))
        };

        Self {
            id: None,
            external_id: ctx.external_id.clone(),
            run_id,
            event_type: event_type.as_str().to_string(),
            metadata: ctx.metadata.clone(),
            model_name,
            model_version,
            input_tokens: saturating_i64(acc.input_tokens),
            input_cached_tokens: saturating_i64(acc.input_cached_tokens),
            output_tokens: saturating_i64(acc.output_tokens),
            audio_seconds: acc.audio_seconds,
            audio_bytes: saturating_i64(acc.audio_bytes),
            total_duration_ms: duration_ms(total_duration),
            stage_durations,
            queue_wait_ms: duration_ms(acc.queue_wait),
            escalation_count: saturating_i64(acc.escalations),
            turn_count: saturating_i64(acc.turns),
            status: match &acc.status {
                UsageStatus::Completed => "completed",
                UsageStatus::Failed => "failed",
                UsageStatus::Cancelled => "cancelled",
            }
            .to_string(),
            error_message: acc.error_message.clone(),
            created_at: None,
        }
    }
}

/// Errors produced while persisting usage events.
#[derive(Debug, thiserror::Error)]
pub enum UsageError {
    /// The underlying database operation failed.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Writes [`UsageEvent`] rows to the `usage_events` table.
pub struct UsageRecorder {
    pool: PgPool,
    meter: sap_otel::UsageMeter,
}

impl UsageRecorder {
    /// Build a recorder from a `DATABASE_URL`-style connection string.
    ///
    /// Uses [`PgPoolOptions::connect_lazy`] so construction succeeds even when
    /// Postgres is unreachable — connections are opened lazily on first use.
    ///
    /// # Panics
    ///
    /// Panics if `database_url` is malformed (a configuration error), but never
    /// because the database is down.
    #[must_use]
    pub fn connect(database_url: &str) -> Self {
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect_lazy(database_url)
            .expect("invalid DATABASE_URL: cannot construct usage recorder pool");
        Self::from_pool(pool)
    }

    /// Build a recorder from an existing pool.
    #[must_use]
    pub fn from_pool(pool: PgPool) -> Self {
        Self {
            pool,
            meter: sap_otel::UsageMeter::new(),
        }
    }

    /// The underlying connection pool.
    #[must_use]
    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Insert one row. Never panics.
    ///
    /// On failure: logs a `warn!`, increments the
    /// `sap.pipeline.usage_write_failures` counter, and returns the error.
    ///
    /// # Errors
    ///
    /// Returns [`UsageError::Database`] if the insert fails.
    pub async fn record(&self, event: &UsageEvent) -> Result<(), UsageError> {
        let ctx = UsageContext {
            external_id: event.external_id.clone(),
            metadata: event.metadata.clone(),
        };
        let run_id = event.run_id.to_string();

        match self.insert(event).await {
            Ok(()) => Ok(()),
            Err(error) => {
                tracing::warn!(%run_id, %error, "failed to write usage event");
                self.meter.record_usage_write_failure(&run_id, &ctx);
                Err(error)
            }
        }
    }

    async fn insert(&self, event: &UsageEvent) -> Result<(), UsageError> {
        sqlx::query(
            "INSERT INTO usage_events (
                external_id, run_id, event_type, metadata, model_name, model_version,
                input_tokens, input_cached_tokens, output_tokens, audio_seconds, audio_bytes,
                total_duration_ms, stage_durations, queue_wait_ms, escalation_count, turn_count,
                status, error_message
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
        )
        .bind(&event.external_id)
        .bind(event.run_id)
        .bind(&event.event_type)
        .bind(&event.metadata)
        .bind(&event.model_name)
        .bind(&event.model_version)
        .bind(event.input_tokens)
        .bind(event.input_cached_tokens)
        .bind(event.output_tokens)
        .bind(event.audio_seconds)
        .bind(event.audio_bytes)
        .bind(event.total_duration_ms)
        .bind(&event.stage_durations)
        .bind(event.queue_wait_ms)
        .bind(event.escalation_count)
        .bind(event.turn_count)
        .bind(&event.status)
        .bind(&event.error_message)
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

/// Convert a `u64` count to `i64`, saturating on overflow.
fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Convert a [`Duration`] to whole milliseconds as `i64`, saturating on overflow.
fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests;
