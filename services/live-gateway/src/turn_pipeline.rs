//! Per-`(stream_id, channel_index)` live ASR turn pipeline.
//!
//! Feeds ordered audio frames through VAD turn detection, runs language
//! identification at each turn start, routes the turn to a fast-tier or
//! fallback ASR model over WebSocket, and relays partial/final transcript
//! events back to the client, each tagged with its `stream_id` + `channel`.
//! Graceful degradation: a missing LID model or a failed fast-model connection
//! falls back to the fallback model.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures_util::{SinkExt, StreamExt};
use redis::aio::ConnectionManager;
use tokio::sync::{RwLock, mpsc};
use tokio_tungstenite::tungstenite::Message;

use sap_core::usage::UsageContext;
use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};
use sap_live_core::events::LiveEvent;
use sap_live_core::messages::TurnMessage;

use crate::ConnectionSet;
use crate::event_relay::{TranscriptAccumulator, parse_model_message};
use crate::language_id::{LanguageIdentifier, LidResult};
use crate::model_router::ModelRouter;
use crate::session::SessionId;
use crate::turn_detector::{TurnDetector, TurnDetectorConfig, TurnEvent};

/// Subsystem availability for the `/health` endpoint.
#[derive(Debug, serde::Serialize)]
pub struct SubsystemStatus {
    /// VAD status; always `ok` (earshot has no external model).
    pub vad: &'static str,
    /// LID status; `ok` when a language identifier loaded, else `unavailable`.
    pub lid: &'static str,
    /// Router status; always `ok` (the fallback model is always configured).
    pub router: &'static str,
}

/// Audio frames or a turn-boundary signal sent to an active turn's task.
enum TurnInput {
    /// One chunk of 16-bit mono PCM audio (unframed payload).
    Audio(Vec<u8>),
    /// Turn ended at `ts` seconds; flush the model and finalize the transcript.
    Finish { ts: f64 },
}

/// Handle for the spawned task streaming audio to the active turn's model.
struct ActiveTurn {
    tx: mpsc::UnboundedSender<TurnInput>,
}

/// Per-`(session, stream, channel)` turn-detection and transcript state.
struct TrackState {
    detector: TurnDetector,
    transcript: Arc<Mutex<TranscriptAccumulator>>,
    active: Option<ActiveTurn>,
    turn_counter: u64,
}

/// In-memory per-session usage accounting for the live ASR turn pipeline.
#[derive(Debug, Clone, Default)]
struct LiveSessionUsage {
    ctx: UsageContext,
    turns: u64,
}

impl TrackState {
    fn new(config: &TurnDetectorConfig) -> Self {
        Self {
            detector: TurnDetector::new(config.clone()),
            transcript: Arc::new(Mutex::new(TranscriptAccumulator::new())),
            active: None,
            turn_counter: 0,
        }
    }
}

type TrackKey = (SessionId, String, u8);

/// Orchestrates the live ASR turn pipeline for all active tracks.
pub struct TurnPipeline {
    router: Arc<ModelRouter>,
    lid: Option<Arc<dyn LanguageIdentifier>>,
    lid_sample_rate: u32,
    detector_config: TurnDetectorConfig,
    connections: ConnectionSet,
    tracks: RwLock<HashMap<TrackKey, TrackState>>,
    redis: ConnectionManager,
    usage: Arc<RwLock<HashMap<SessionId, LiveSessionUsage>>>,
}

impl TurnPipeline {
    /// Build a pipeline. `lid` is `None` when LID is unavailable (all turns
    /// route to the fallback model). `redis` publishes turn-finalized
    /// messages to `session:{id}:turns`.
    #[must_use]
    pub fn new(
        router: ModelRouter,
        lid: Option<Arc<dyn LanguageIdentifier>>,
        detector_config: TurnDetectorConfig,
        lid_sample_rate: u32,
        connections: ConnectionSet,
        redis: ConnectionManager,
    ) -> Self {
        Self {
            router: Arc::new(router),
            lid,
            lid_sample_rate,
            detector_config,
            connections,
            tracks: RwLock::new(HashMap::new()),
            redis,
            usage: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Feed one ordered audio chunk (16-bit mono PCM) of a track through VAD.
    ///
    /// On turn start this drains the LID buffer, spawns a turn task that runs
    /// LID + routing + model streaming, and begins forwarding audio. On turn
    /// end it signals the active turn task to flush and finalize.
    pub async fn process_audio(
        &self,
        session_id: SessionId,
        stream_id: &str,
        channel: u8,
        payload: &[u8],
    ) {
        let samples = pcm_i16_to_f32(payload);

        let mut tracks = self.tracks.write().await;
        let state = tracks
            .entry((session_id, stream_id.to_string(), channel))
            .or_insert_with(|| TrackState::new(&self.detector_config));

        match state.detector.process_chunk(&samples) {
            TurnEvent::TurnStart { timestamp } => {
                let lid_buffer = state.detector.drain_lid_buffer();
                let turn_id = format!("{session_id}:{stream_id}:{channel}:{}", state.turn_counter);
                state.turn_counter += 1;
                let (tx, rx) = mpsc::unbounded_channel();
                tokio::spawn(run_turn(
                    session_id,
                    stream_id.to_string(),
                    channel,
                    turn_id,
                    timestamp,
                    lid_buffer,
                    self.lid.clone(),
                    self.lid_sample_rate,
                    self.router.clone(),
                    self.connections.clone(),
                    state.transcript.clone(),
                    self.redis.clone(),
                    self.usage.clone(),
                    rx,
                ));
                let _ = tx.send(TurnInput::Audio(payload.to_vec()));
                state.active = Some(ActiveTurn { tx });
            }
            TurnEvent::TurnEnd { timestamp } => {
                if let Some(active) = state.active.take() {
                    let _ = active.tx.send(TurnInput::Audio(payload.to_vec()));
                    let _ = active.tx.send(TurnInput::Finish { ts: timestamp });
                }
            }
            TurnEvent::Ongoing => {
                if let Some(active) = &state.active {
                    let _ = active.tx.send(TurnInput::Audio(payload.to_vec()));
                }
            }
        }
    }

    /// Finalize any in-flight turn for one track.
    pub async fn end_track(&self, session_id: SessionId, stream_id: &str, channel: u8) {
        let mut tracks = self.tracks.write().await;
        if let Some(state) = tracks.get_mut(&(session_id, stream_id.to_string(), channel))
            && let Some(active) = state.active.take()
        {
            let _ = active.tx.send(TurnInput::Finish { ts: 0.0 });
        }
    }

    /// Finalize every channel of one stream.
    pub async fn end_stream(&self, session_id: SessionId, stream_id: &str) {
        let keys: Vec<TrackKey> = {
            let tracks = self.tracks.read().await;
            tracks
                .keys()
                .filter(|(session, stream, _)| *session == session_id && stream == stream_id)
                .cloned()
                .collect()
        };
        let mut tracks = self.tracks.write().await;
        for key in keys {
            if let Some(state) = tracks.get_mut(&key)
                && let Some(active) = state.active.take()
            {
                let _ = active.tx.send(TurnInput::Finish { ts: 0.0 });
            }
        }
    }

    /// Finalize any in-flight turn for a closing session.
    pub async fn end_session(&self, session_id: SessionId) {
        let mut tracks = self.tracks.write().await;
        for ((session, _, _), state) in tracks.iter_mut() {
            if *session == session_id
                && let Some(active) = state.active.take()
            {
                let _ = active.tx.send(TurnInput::Finish { ts: 0.0 });
            }
        }
        tracks.retain(|(session, _, _), _| *session != session_id);
    }

    /// Subsystem availability for the `/health` endpoint.
    #[must_use]
    pub fn subsystem_status(&self) -> SubsystemStatus {
        SubsystemStatus {
            vad: "ok",
            lid: if self.lid.is_some() {
                "ok"
            } else {
                "unavailable"
            },
            router: "ok",
        }
    }

    /// Register (or replace) the usage context for a session.
    pub async fn set_session_context(&self, session_id: SessionId, ctx: UsageContext) {
        self.usage.write().await.entry(session_id).or_default().ctx = ctx;
    }

    /// Remove and return a session's usage accounting, if present.
    pub async fn take_session_usage(&self, session_id: SessionId) -> Option<(UsageContext, u64)> {
        self.usage
            .write()
            .await
            .remove(&session_id)
            .map(|usage| (usage.ctx, usage.turns))
    }
}

/// Run one turn to completion: LID → route → connect → stream → finalize.
#[allow(clippy::too_many_arguments)]
async fn run_turn(
    session_id: SessionId,
    stream_id: String,
    channel: u8,
    turn_id: String,
    start_ts: f64,
    lid_buffer: Vec<f32>,
    lid: Option<Arc<dyn LanguageIdentifier>>,
    lid_sample_rate: u32,
    router: Arc<ModelRouter>,
    connections: ConnectionSet,
    transcript: Arc<Mutex<TranscriptAccumulator>>,
    mut redis: ConnectionManager,
    usage: Arc<RwLock<HashMap<SessionId, LiveSessionUsage>>>,
    mut rx: mpsc::UnboundedReceiver<TurnInput>,
) {
    let started = Instant::now();
    let mut audio_bytes: u64 = 0;

    let lid_result: Option<LidResult> = match &lid {
        Some(lid) => lid.identify(&lid_buffer, lid_sample_rate).await,
        None => None,
    };
    let selection = router.select_model(lid_result.as_ref());
    let language = lid_result.as_ref().map(|r| r.language_code.clone());
    let confidence = lid_result.as_ref().map(|r| r.confidence);

    let connection = match router.connect(&selection).await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::error!(%session_id, %stream_id, channel, %error, "failed to connect ASR model for turn");
            broadcast(
                &connections,
                session_id,
                LiveEvent::TurnEnd {
                    stream_id: stream_id.clone(),
                    channel,
                    ts: start_ts,
                },
            )
            .await;
            transcript
                .lock()
                .expect("transcript mutex poisoned")
                .finish_turn(None, start_ts);
            let message = TurnMessage {
                session_id: session_id.to_string(),
                stream_id: stream_id.clone(),
                channel,
                turn_id,
                start_ts,
                end_ts: start_ts,
                duration_seconds: 0.0,
                text: String::new(),
            };
            if let Err(error) = publish_turn(&mut redis, &message).await {
                tracing::warn!(%session_id, %error, "failed to publish turn message");
            }
            let ctx = record_turn(&usage, session_id).await;
            sap_otel::usage_meter().record_turn(&session_id.to_string(), &ctx);
            return;
        }
    };

    let model_type = connection.model_type().clone();
    let (mut sink, mut stream) = connection.split();

    broadcast(
        &connections,
        session_id,
        LiveEvent::TurnStart {
            stream_id: stream_id.clone(),
            channel,
            language: language.clone(),
            confidence,
            ts: start_ts,
        },
    )
    .await;
    transcript
        .lock()
        .expect("transcript mutex poisoned")
        .begin_turn(turn_id.clone(), language, start_ts, model_type);

    let mut final_text: Option<String> = None;
    let mut end_ts = start_ts;
    let mut sequence: u32 = 0;

    loop {
        tokio::select! {
            input = rx.recv() => {
                match input {
                    Some(TurnInput::Audio(payload)) => {
                        audio_bytes = audio_bytes.saturating_add(payload.len() as u64);
                        let frame = frame_bytes(sequence, FLAG_AUDIO_CHUNK, &payload);
                        sequence = sequence.saturating_add(1);
                        if sink.send(Message::Binary(frame)).await.is_err() {
                            break;
                        }
                    }
                    Some(TurnInput::Finish { ts }) => {
                        end_ts = ts;
                        break;
                    }
                    None => break,
                }
            }
            message = stream.next() => {
                match message {
                    Some(Ok(Message::Text(json))) => {
                        if let Some(event) = parse_model_message(&json) {
                            let Some(attributed) = attribute_text(event, &stream_id, channel) else {
                                continue;
                            };
                            if let LiveEvent::FinalText { text, .. } = &attributed {
                                final_text = Some(text.clone());
                            }
                            broadcast(&connections, session_id, attributed).await;
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    // Flush the model: signal end of stream and drain the final transcript.
    let eos = frame_bytes(sequence, FLAG_END_OF_STREAM, &[]);
    if sink.send(Message::Binary(eos)).await.is_ok() {
        while let Some(message) = stream.next().await {
            match message {
                Ok(Message::Text(json)) => {
                    if let Some(event) = parse_model_message(&json)
                        && let Some(attributed) = attribute_text(event, &stream_id, channel)
                        && let LiveEvent::FinalText { text, .. } = &attributed
                    {
                        final_text = Some(text.clone());
                        broadcast(&connections, session_id, attributed).await;
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    }

    let audio_seconds = (end_ts - start_ts).max(0.0);
    let message = TurnMessage {
        session_id: session_id.to_string(),
        stream_id: stream_id.clone(),
        channel,
        turn_id,
        start_ts,
        end_ts,
        duration_seconds: audio_seconds,
        text: final_text.clone().unwrap_or_default(),
    };
    broadcast(
        &connections,
        session_id,
        LiveEvent::TurnEnd {
            stream_id: stream_id.clone(),
            channel,
            ts: end_ts,
        },
    )
    .await;
    transcript
        .lock()
        .expect("transcript mutex poisoned")
        .finish_turn(final_text, end_ts);
    if let Err(error) = publish_turn(&mut redis, &message).await {
        tracing::warn!(%session_id, %error, "failed to publish turn message");
    }
    let ctx = record_turn(&usage, session_id).await;
    let run_id = session_id.to_string();
    sap_otel::usage_meter().record_turn(&run_id, &ctx);
    sap_otel::usage_meter().record_model(
        &run_id,
        &ctx,
        "live-asr",
        "",
        audio_seconds,
        audio_bytes,
        started.elapsed(),
    );
    let _ = sink.close().await;
}

/// Re-tag a model-emitted text event with the originating track's identity.
///
/// Returns `None` for non-text events (acks, turn boundaries), which the model
/// services must not drive on the client timeline.
fn attribute_text(event: LiveEvent, stream_id: &str, channel: u8) -> Option<LiveEvent> {
    match event {
        LiveEvent::PartialText {
            text,
            ts,
            word_refs,
            ..
        } => Some(LiveEvent::PartialText {
            stream_id: stream_id.to_string(),
            channel,
            text,
            ts,
            word_refs,
        }),
        LiveEvent::FinalText {
            text,
            ts,
            word_refs,
            ..
        } => Some(LiveEvent::FinalText {
            stream_id: stream_id.to_string(),
            channel,
            text,
            ts,
            word_refs,
        }),
        _ => None,
    }
}

/// Publish a finalized turn to the `session:{id}:turns` channel.
///
/// # Errors
///
/// Returns an error when serialization or the Redis `PUBLISH` fails.
pub(crate) async fn publish_turn(
    conn: &mut ConnectionManager,
    msg: &TurnMessage,
) -> anyhow::Result<()> {
    let channel = format!("session:{}:turns", msg.session_id);
    let payload = serde_json::to_string(msg)?;
    redis::cmd("PUBLISH")
        .arg(&channel)
        .arg(&payload)
        .query_async::<_, i64>(conn)
        .await?;
    Ok(())
}

/// Increment a session's turn count and return its usage context.
async fn record_turn(
    usage: &Arc<RwLock<HashMap<SessionId, LiveSessionUsage>>>,
    session_id: SessionId,
) -> UsageContext {
    let mut map = usage.write().await;
    let entry = map.entry(session_id).or_default();
    entry.turns = entry.turns.saturating_add(1);
    entry.ctx.clone()
}

/// Broadcast an event to every open client connection of a session.
async fn broadcast(connections: &ConnectionSet, session_id: SessionId, event: LiveEvent) {
    if let Some(streams) = connections.read().await.get(&session_id) {
        for tx in streams.values() {
            let _ = tx.send(event.clone());
        }
    }
}

/// Convert little-endian 16-bit mono PCM bytes to normalized f32 samples.
#[must_use]
fn pcm_i16_to_f32(payload: &[u8]) -> Vec<f32> {
    payload
        .chunks_exact(2)
        .map(|chunk| f32::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32_768.0)
        .collect()
}

/// Encode a chunk frame (header + payload) for the model WebSocket.
#[must_use]
fn frame_bytes(sequence: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(9 + payload.len());
    data.extend_from_slice(&sequence.to_be_bytes());
    data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    data.push(flags);
    data.extend_from_slice(payload);
    data
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    #[tokio::test]
    async fn turn_publish_and_receive() {
        let session_id = SessionId::new();
        let channel_name = format!("session:{session_id}:turns");
        let message = TurnMessage {
            session_id: session_id.to_string(),
            stream_id: "0".into(),
            channel: 1,
            turn_id: format!("{session_id}:0:1:0"),
            start_ts: 1.0,
            end_ts: 4.5,
            duration_seconds: 3.5,
            text: "hello world".into(),
        };
        let expected = message.clone();

        let conn = get_test_conn().await;
        tokio::spawn(async move {
            let mut conn = conn;
            tokio::time::sleep(Duration::from_millis(100)).await;
            publish_turn(&mut conn, &message).await.expect("publish");
        });

        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        let mut ps = client.get_async_pubsub().await.unwrap();
        ps.subscribe(&channel_name).await.unwrap();
        let received: Option<TurnMessage> =
            tokio::time::timeout(Duration::from_secs(5), ps.on_message().next())
                .await
                .ok()
                .flatten()
                .map(|msg| {
                    let payload: String = msg.get_payload().unwrap();
                    serde_json::from_str(&payload).unwrap()
                });
        assert_eq!(received, Some(expected));
    }

    #[test]
    fn attribute_text_sets_stream_and_channel() {
        let event = LiveEvent::PartialText {
            stream_id: String::new(),
            channel: 0,
            text: "hi".into(),
            ts: 1.0,
            word_refs: None,
        };
        let attributed = attribute_text(event, "7", 2).unwrap();
        let LiveEvent::PartialText {
            stream_id, channel, ..
        } = attributed
        else {
            panic!("expected PartialText");
        };
        assert_eq!(stream_id, "7");
        assert_eq!(channel, 2);
    }
}
