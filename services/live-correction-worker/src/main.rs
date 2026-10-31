//! live-correction-worker — rolling correction pass for live transcription.
//!
//! Subscribes to turn-finalized messages (`session:*:turns`), accumulates a
//! trigger per correction-enabled session, and on trigger re-decodes the
//! trailing audio window with asr-primary, diffs it against the fast-tier
//! text, and publishes character-offset correction spans to
//! `session:{id}:corrections` for the gateway to relay to the client.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use futures_util::StreamExt;
use redis::aio::ConnectionManager;
use tokio::sync::Mutex;
use tracing::Instrument;

use live_correction_worker::audio_extractor::{build_recording_path, extract_audio_window};
use live_correction_worker::config::{CorrectionWorkerConfig, load_session_config};
use live_correction_worker::corrector::retranscribe_window;
use live_correction_worker::differ::diff_fast_vs_accurate;
use live_correction_worker::publisher::publish_correction;
use live_correction_worker::trigger::{CorrectionTrigger, load_trigger_state, save_trigger_state};
use live_correction_worker::types::{TriggeredWindow, TurnRecord};

use sap_live_core::events::CorrectionWindow;
use sap_live_core::messages::TurnMessage;
use sap_model::asr_primary::VllmAsrClient;

const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const CORRECTION_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_TTL_SECONDS: u64 = 30;
const TURNS_CHANNEL_PATTERN: &str = "session:*:turns";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _guard = sap_otel::init("live-correction-worker")?;

    let config = CorrectionWorkerConfig::load()?;
    tracing::info!(%config.redis_url, "live-correction-worker starting");

    let redis_client =
        redis::Client::open(config.redis_url.as_str()).context("failed to open Redis client")?;
    let conn = redis_client
        .get_connection_manager()
        .await
        .context("failed to connect to Redis")?;
    let client = Arc::new(VllmAsrClient::new(config.asr_primary_url.clone()));

    let triggers: Arc<Mutex<HashMap<String, CorrectionTrigger>>> =
        Arc::new(Mutex::new(HashMap::new()));

    loop {
        match run(
            &config,
            &redis_client,
            conn.clone(),
            client.clone(),
            triggers.clone(),
        )
        .await
        {
            Ok(()) => break,
            Err(e) => {
                tracing::error!(%e, "correction loop error; reconnecting in 1s");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }

    Ok(())
}

/// Subscribe to turn messages and process them until the connection closes.
#[allow(clippy::too_many_arguments)]
async fn run(
    config: &CorrectionWorkerConfig,
    redis_client: &redis::Client,
    mut conn: ConnectionManager,
    client: Arc<VllmAsrClient>,
    triggers: Arc<Mutex<HashMap<String, CorrectionTrigger>>>,
) -> anyhow::Result<()> {
    let mut ps = redis_client.get_async_pubsub().await?;
    ps.psubscribe(TURNS_CHANNEL_PATTERN).await?;
    tracing::info!(pattern = TURNS_CHANNEL_PATTERN, "subscribed to turn events");

    while let Some(msg) = ps.on_message().next().await {
        let payload: String = msg.get_payload().unwrap_or_default();
        let turn_msg = match serde_json::from_str::<TurnMessage>(&payload) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(%e, "dropping unparseable turn message");
                continue;
            }
        };
        let session_id = turn_msg.session_id.clone();
        let track_key = correction_track_key(&session_id, &turn_msg.stream_id, turn_msg.channel);

        if !ensure_trigger(&mut conn, config, &triggers, &session_id, &track_key).await {
            continue;
        }

        let (window, state) = {
            let mut map = triggers.lock().await;
            let trigger = map
                .get_mut(&track_key)
                .expect("trigger was ensured to exist");
            let window = trigger.on_turn_end(TurnRecord::from(turn_msg));
            let state = trigger.state();
            (window, state)
        };

        if let Err(e) = save_trigger_state(&mut conn, &track_key, &state).await {
            tracing::warn!(%session_id, %e, "failed to persist trigger state");
        }

        if let Some(window) = window {
            tokio::spawn(run_correction(
                config.clone(),
                conn.clone(),
                client.clone(),
                session_id.clone(),
                track_key,
                window,
            ));
        }
    }

    Ok(())
}

/// Build the per-track correction key `{session_id}:{stream_id}:{channel}`.
fn correction_track_key(session_id: &str, stream_id: &str, channel: u8) -> String {
    format!("{session_id}:{stream_id}:{channel}")
}

/// Ensure a trigger exists for one correction track, creating it (loading
/// config + restoring state) when absent. Returns `false` when the session is
/// not correction-enabled and the turn should be ignored.
async fn ensure_trigger(
    conn: &mut ConnectionManager,
    config: &CorrectionWorkerConfig,
    triggers: &Arc<Mutex<HashMap<String, CorrectionTrigger>>>,
    session_id: &str,
    track_key: &str,
) -> bool {
    if triggers.lock().await.contains_key(track_key) {
        return true;
    }
    let Some(session) = load_session_config(conn, session_id).await.ok().flatten() else {
        return false;
    };
    let Some(mode) = session.rolling_correction.trigger_mode(config) else {
        return false;
    };
    let state = load_trigger_state(conn, track_key)
        .await
        .unwrap_or_default();
    triggers.lock().await.insert(
        track_key.to_string(),
        CorrectionTrigger::restore(mode, state),
    );
    true
}

/// Run the correction pipeline for a triggered window: extract audio →
/// retranscribe → diff → publish. Best-effort; failures are logged and skipped.
async fn run_correction(
    config: CorrectionWorkerConfig,
    mut conn: ConnectionManager,
    client: Arc<VllmAsrClient>,
    session_id: String,
    track_key: String,
    window: TriggeredWindow,
) {
    let ctx = sap_otel::UsageContext::default();
    let span = sap_otel::span("run_correction", &session_id, &ctx);

    let work = async move {
        if !acquire_lock(&mut conn, &track_key).await {
            tracing::debug!(%track_key, "another worker owns the correction lock; skipping");
            return;
        }

        let recording_path = build_recording_path(
            Path::new(&config.audio_volume_path),
            &session_id,
            &window.stream_id,
            window.channel,
        );
        let audio = match extract_audio_window(
            &recording_path,
            window.start_ts,
            window.end_ts,
            SAMPLE_RATE,
            CHANNELS,
        ) {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => {
                tracing::warn!(%session_id, "empty audio window; skipping correction");
                return;
            }
            Err(e) => {
                tracing::warn!(%session_id, %e, "audio extraction failed; skipping correction");
                return;
            }
        };

        let accurate = match retranscribe_window(&client, &session_id, &audio, CORRECTION_TIMEOUT)
            .await
        {
            Ok(result) => result,
            Err(e) => {
                tracing::warn!(%session_id, %e, "asr-primary correction failed; skipping window");
                return;
            }
        };

        let spans = diff_fast_vs_accurate(&window.fast_text, &accurate.text);
        if spans.is_empty() {
            tracing::debug!(%session_id, "no corrections for window");
            return;
        }

        let wire_window = CorrectionWindow {
            start_ts: window.start_ts,
            end_ts: window.end_ts,
        };
        if let Err(e) = publish_correction(
            &mut conn,
            &session_id,
            &window.stream_id,
            window.channel,
            &wire_window,
            &spans,
        )
        .await
        {
            tracing::warn!(%session_id, %e, "failed to publish correction");
        }
    };

    work.instrument(span).await;
}

/// Acquire a short-lived per-session distributed lock (`SET NX EX`).
///
/// Returns `false` when another worker already holds the lock.
async fn acquire_lock(conn: &mut ConnectionManager, session_id: &str) -> bool {
    let key = format!("correction:{session_id}:lock");
    let result: Option<String> = redis::cmd("SET")
        .arg(&key)
        .arg("1")
        .arg("NX")
        .arg("EX")
        .arg(LOCK_TTL_SECONDS)
        .query_async(conn)
        .await
        .unwrap_or(None);
    result.is_some()
}
