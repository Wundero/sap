//! Session usage accounting: build a [`UsageAccumulator`] for a finished live
//! session and persist one [`sap_usage::UsageEvent`] (best-effort).

use chrono::Utc;
use sap_core::usage::{UsageAccumulator, UsageStatus};
use sap_usage::{EventType, UsageEvent};

use crate::AppState;
use crate::session::{SessionId, SessionState};

/// Bytes per second of recorded audio: 16 kHz × 2 bytes (16-bit mono PCM).
const AUDIO_BYTES_PER_SECOND: f64 = 32_000.0;

/// Persist the usage event for a finished session. Never fails the caller.
///
/// Called when the last stream of a session disconnects (and thus the session
/// reaches a terminal state). No-ops when no [`AppState::usage_recorder`] is
/// configured or the session record is gone.
pub async fn record_session_usage(state: &AppState, session_id: SessionId) {
    let Some(recorder) = state.usage_recorder.as_ref() else {
        return;
    };

    let record = match state.sessions.load_session(&session_id).await {
        Ok(Some(record)) => record,
        Ok(None) => return,
        Err(error) => {
            tracing::debug!(%session_id, %error, "failed to load session for usage event");
            return;
        }
    };

    let ctx = record.config.usage_context.clone();
    let status = record.state;
    let created_at = record.created_at;

    let turns = state
        .turn_pipeline
        .take_session_usage(session_id)
        .await
        .map_or(0, |(_, turns)| turns);

    let audio_bytes = state.recorder.session_size(session_id).await.unwrap_or(0);
    let audio_seconds = audio_bytes as f64 / AUDIO_BYTES_PER_SECOND;
    let total_duration = (Utc::now() - created_at).to_std().unwrap_or_default();

    let mut acc = UsageAccumulator {
        turns,
        audio_bytes,
        audio_seconds,
        status: match status {
            SessionState::Expired => UsageStatus::Cancelled,
            _ => UsageStatus::Completed,
        },
        ..UsageAccumulator::default()
    };
    acc.record_stage("live_asr", total_duration);

    let run_id = session_id.to_string();
    sap_otel::usage_meter().record_pipeline_duration(&run_id, &ctx, total_duration);

    let event = UsageEvent::from_accumulator(
        uuid::Uuid::from(session_id),
        EventType::Session,
        &ctx,
        &acc,
        total_duration,
    );
    if let Err(error) = recorder.record(&event).await {
        tracing::debug!(%session_id, %error, "failed to write session usage event");
    }
}
