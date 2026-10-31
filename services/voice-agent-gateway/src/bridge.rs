//! The conversation bridge: relays one conversation to its underlying live
//! session and coordinates wake matching, barge-in, turn-taking, and
//! end-of-thought over the live event stream.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use sap_core::usage::{UsageAccumulator, UsageContext, UsageStatus};
use sap_live_core::chunk::{ChunkFrame, parse_frame};
use sap_live_core::events::LiveEvent;
use sap_usage::{EventType, UsageEvent, UsageRecorder};

use crate::barge_in::{BargeInDetector, cancel_tts};
use crate::config::VoiceAgentConfig;
use crate::dual::ConversationHub;
use crate::end_of_thought::{EndOfThoughtOutcome, EndOfThoughtTracker};
use crate::events::{AdminCommand, ConversationEvent, OutboundFrame};
use crate::state::{ConversationRecord, ConversationState, ConversationStore};
use crate::wake::WakeMatcher;

/// Number of connection attempts to the live gateway before giving up.
const CONNECT_RETRIES: usize = 5;
/// Backoff between connection attempts.
const CONNECT_BACKOFF: Duration = Duration::from_millis(200);
/// End-of-thought / agent-audio-tail tick interval.
const TICK_MS: u64 = 100;
/// How long agent audio is considered "active" after the last payload.
const AGENT_AUDIO_TAIL: Duration = Duration::from_millis(1000);

/// Commands the routes layer sends into a running bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Stop the conversation (terminal).
    Stop,
    /// Explicitly cancel an in-flight TTS stream.
    CancelAgentAudio(String),
    /// Agent audio playback started for a TTS request.
    AgentAudioStarted(String),
    /// Agent audio playback ended.
    AgentAudioEnded,
}

/// Map an admin command to the bridge control it triggers.
#[must_use]
pub fn control_for(command: AdminCommand) -> Control {
    match command {
        AdminCommand::StopConversation => Control::Stop,
        AdminCommand::CancelAgentAudio { tts_request_id } => {
            Control::CancelAgentAudio(tts_request_id)
        }
        AdminCommand::AgentAudioStarted { tts_request_id } => {
            Control::AgentAudioStarted(tts_request_id)
        }
        AdminCommand::AgentAudioEnded => Control::AgentAudioEnded,
    }
}

/// Dependencies a bridge needs to run, owned for its whole lifetime.
pub struct BridgeDeps {
    /// Service configuration.
    pub config: VoiceAgentConfig,
    /// Conversation persistence.
    pub store: ConversationStore,
    /// Dual-delivery hub.
    pub hub: Arc<ConversationHub>,
    /// HTTP client for TTS cancellation.
    pub http: reqwest::Client,
    /// Conversation identifier.
    pub conversation_id: String,
    /// Initial conversation record (state, thresholds, live session ref).
    pub record: ConversationRecord,
    /// Optional usage-event recorder; `None` disables persistence.
    pub usage_recorder: Option<Arc<UsageRecorder>>,
}

/// Redis pub/sub channel a conversation's agent audio is published to.
#[must_use]
pub fn agent_audio_channel(conversation_id: &str) -> String {
    format!("conversation:{conversation_id}:agent_audio")
}

/// Build the live-gateway WebSocket URL for a conversation's underlying session.
#[must_use]
pub fn live_stream_url(live_gateway_url: &str, session_id: &str, access_token: &str) -> String {
    let ws_base = live_gateway_url
        .replace("https://", "wss://")
        .replace("http://", "ws://");
    format!("{ws_base}/v1/live-sessions/{session_id}/stream?access_token={access_token}")
}

/// Convert 16-bit little-endian PCM bytes to normalized `f32` samples.
#[must_use]
pub fn pcm16_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32768.0)
        .collect()
}

/// Run a conversation bridge to completion.
///
/// Consumes upstream audio (`audio_rx`) and admin controls (`control_rx`),
/// relays audio to the live session, and fans live events + agent audio back to
/// the client/admin streams via the hub. Returns after a stop (explicit,
/// auto-stop, or the live stream ending).
pub async fn run_bridge(
    deps: BridgeDeps,
    audio_rx: UnboundedReceiver<Vec<u8>>,
    control_rx: UnboundedReceiver<Control>,
) {
    let conversation_id = deps.conversation_id.clone();
    let recorder = deps.usage_recorder.clone();
    let ctx = UsageContext {
        external_id: deps.record.external_id.clone(),
        metadata: deps.record.metadata.clone(),
    };
    let started = Instant::now();
    let mut acc = UsageAccumulator::default();

    let status = run_bridge_loop(deps, &ctx, &mut acc, audio_rx, control_rx).await;

    finalize_usage(
        &conversation_id,
        &ctx,
        &mut acc,
        started.elapsed(),
        status,
        recorder.as_ref(),
    )
    .await;
}

async fn run_bridge_loop(
    deps: BridgeDeps,
    ctx: &UsageContext,
    acc: &mut UsageAccumulator,
    mut audio_rx: UnboundedReceiver<Vec<u8>>,
    mut control_rx: UnboundedReceiver<Control>,
) -> UsageStatus {
    let url = live_stream_url(
        &deps.config.live_gateway_url,
        &deps.record.session_id,
        &deps.record.session_access_token,
    );

    let Some(ws_stream) = connect_with_retry(&url).await else {
        tracing::error!(conversation = %deps.conversation_id, "failed to connect to live-gateway");
        return UsageStatus::Failed;
    };

    let channel = agent_audio_channel(&deps.conversation_id);
    let Ok(client) = redis::Client::open(deps.config.redis_url.clone()) else {
        tracing::error!(conversation = %deps.conversation_id, "invalid redis url");
        return UsageStatus::Failed;
    };
    let Ok(mut pubsub) = client.get_async_pubsub().await else {
        tracing::error!(conversation = %deps.conversation_id, "redis pubsub connect failed");
        return UsageStatus::Failed;
    };
    if pubsub.subscribe(&channel).await.is_err() {
        tracing::error!(conversation = %deps.conversation_id, "redis subscribe failed");
        return UsageStatus::Failed;
    }
    let mut agent_audio = pubsub.on_message();

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    let mut deps = deps;
    let mut wake = WakeMatcher::new(&deps.record.wake_phrases, deps.record.wake_phrase_tolerance);
    let mut eot = EndOfThoughtTracker::new(
        deps.record.end_of_thought_silence_threshold_seconds,
        deps.record.end_of_thought_mode,
    );
    let mut vad = BargeInDetector::new();
    let mut chunk_buf: Vec<u8> = Vec::new();
    let mut agent_audio_active = false;
    let mut current_tts: Option<String> = None;
    let mut last_audio_at: Option<Instant> = None;
    let mut ticker = tokio::time::interval(Duration::from_millis(TICK_MS));

    'outer: loop {
        tokio::select! {
            audio = audio_rx.recv() => {
                let Some(bytes) = audio else { break 'outer };
                if deps.record.state == ConversationState::Stopped {
                    continue;
                }
                if ws_tx.send(Message::Binary(bytes.clone())).await.is_err() {
                    break 'outer;
                }
                chunk_buf.extend_from_slice(&bytes);
                for frame in drain_frames(&mut chunk_buf) {
                    if !frame.is_audio() {
                        continue;
                    }
                    let onset = vad.process(&pcm16_to_f32(&frame.payload));
                    if onset && agent_audio_active {
                        deps.hub.broadcast_event(&deps.conversation_id, &ConversationEvent::BargeIn).await;
                        if deps.record.barge_in_auto_cancel
                            && let Some(tts_id) = current_tts.clone()
                        {
                            let outcome = cancel_tts(&deps.http, &deps.config.tts_gateway_url, &tts_id).await;
                            tracing::info!(%tts_id, ?outcome, "barge-in auto-cancel");
                        }
                    }
                }
            }
            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(event) = serde_json::from_str::<LiveEvent>(&text) {
                            handle_event(event, &mut wake, &mut eot, &mut deps, ctx, acc).await;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break 'outer,
                }
            }
            agent = agent_audio.next() => {
                let Some(msg) = agent else { break 'outer };
                let payload: Vec<u8> = msg.get_payload().unwrap_or_default();
                agent_audio_active = true;
                last_audio_at = Some(Instant::now());
                deps.hub
                    .send_to_clients(&deps.conversation_id, OutboundFrame::Binary(payload))
                    .await;
            }
            control = control_rx.recv() => {
                let Some(control) = control else { break 'outer };
                match control {
                    Control::Stop => break 'outer,
                    Control::CancelAgentAudio(id) => {
                        let outcome = cancel_tts(&deps.http, &deps.config.tts_gateway_url, &id).await;
                        tracing::info!(%id, ?outcome, "admin cancel agent audio");
                    }
                    Control::AgentAudioStarted(id) => {
                        current_tts = Some(id);
                        agent_audio_active = true;
                        last_audio_at = Some(Instant::now());
                    }
                    Control::AgentAudioEnded => {
                        current_tts = None;
                        agent_audio_active = false;
                    }
                }
            }
            _ = ticker.tick() => {
                if agent_audio_active
                    && let Some(last) = last_audio_at
                    && last.elapsed() > AGENT_AUDIO_TAIL
                {
                    agent_audio_active = false;
                }
                if let Some(outcome) = eot.tick(Instant::now()) {
                    match outcome {
                        EndOfThoughtOutcome::Signal => {
                            deps.hub
                                .broadcast_event(&deps.conversation_id, &ConversationEvent::EndOfThought)
                                .await;
                        }
                        EndOfThoughtOutcome::AutoStop => {
                            let _ = deps.store.set_state(&deps.conversation_id, ConversationState::Stopped).await;
                            deps.hub.broadcast_event(&deps.conversation_id, &ConversationEvent::Stopped).await;
                            break 'outer;
                        }
                    }
                }
            }
        }
    }

    let _ = deps
        .store
        .set_state(&deps.conversation_id, ConversationState::Stopped)
        .await;
    deps.hub
        .broadcast_event(&deps.conversation_id, &ConversationEvent::Stopped)
        .await;
    deps.hub.cleanup(&deps.conversation_id).await;

    UsageStatus::Completed
}

async fn finalize_usage(
    conversation_id: &str,
    ctx: &UsageContext,
    acc: &mut UsageAccumulator,
    total_duration: Duration,
    status: UsageStatus,
    recorder: Option<&Arc<UsageRecorder>>,
) {
    acc.status = status.clone();
    let meter = sap_otel::usage_meter();
    meter.record_pipeline_duration(conversation_id, ctx, total_duration);
    if status == UsageStatus::Failed {
        meter.record_failure(conversation_id, ctx);
    }
    let Some(recorder) = recorder else {
        return;
    };
    let Ok(run_id) = uuid::Uuid::parse_str(conversation_id) else {
        return;
    };
    let event =
        UsageEvent::from_accumulator(run_id, EventType::Conversation, ctx, acc, total_duration);
    let _ = recorder.record(&event).await;
}

/// Handle one live event, updating state and forwarding to the dual streams.
async fn handle_event(
    event: LiveEvent,
    wake: &mut WakeMatcher,
    eot: &mut EndOfThoughtTracker,
    deps: &mut BridgeDeps,
    ctx: &UsageContext,
    acc: &mut UsageAccumulator,
) {
    let value = serde_json::to_value(&event).unwrap_or_default();

    match event {
        LiveEvent::TurnStart { .. } => {
            eot.on_turn_start();
            if deps.record.state == ConversationState::ConversationActive {
                forward(deps, &value).await;
            }
        }
        LiveEvent::PartialText { text, .. } | LiveEvent::FinalText { text, .. } => {
            match deps.record.state {
                ConversationState::ListeningForWake => {
                    if let Some(phrase) = wake.matches(&text) {
                        deps.record.apply(ConversationState::ConversationActive);
                        let _ = deps
                            .store
                            .set_state(&deps.conversation_id, ConversationState::ConversationActive)
                            .await;
                        deps.hub
                            .broadcast_event(
                                &deps.conversation_id,
                                &ConversationEvent::WakeDetected {
                                    matched_phrase: phrase.to_string(),
                                },
                            )
                            .await;
                    }
                }
                ConversationState::ConversationActive => forward(deps, &value).await,
                ConversationState::Stopped => {}
            }
        }
        LiveEvent::TurnEnd { .. } => {
            eot.on_turn_end();
            if deps.record.state == ConversationState::ConversationActive {
                acc.turns += 1;
                sap_otel::usage_meter().record_turn(&deps.conversation_id, ctx);
                forward(deps, &value).await;
            }
        }
        LiveEvent::Correction { .. } => {
            if deps.record.state == ConversationState::ConversationActive {
                forward(deps, &value).await;
            }
        }
        LiveEvent::Ack { .. } | LiveEvent::StreamAck { .. } | LiveEvent::AuthRefresh { .. } => {}
    }
}

/// Forward a serialized live event to both client and admin streams.
async fn forward(deps: &BridgeDeps, value: &serde_json::Value) {
    deps.hub
        .send_to_clients(&deps.conversation_id, OutboundFrame::Json(value.clone()))
        .await;
    deps.hub
        .send_to_admins(&deps.conversation_id, value.clone())
        .await;
}

/// Parse all complete [`ChunkFrame`]s from `buf`, leaving incomplete bytes in place.
fn drain_frames(buf: &mut Vec<u8>) -> Vec<ChunkFrame> {
    let mut frames = Vec::new();
    while let Ok((frame, consumed)) = parse_frame(buf) {
        frames.push(frame);
        buf.drain(..consumed);
    }
    frames
}

/// Connect to the live gateway, retrying with backoff up to [`CONNECT_RETRIES`] times.
async fn connect_with_retry(url: &str) -> Option<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    for attempt in 0..CONNECT_RETRIES {
        match connect_async(url).await {
            Ok((stream, _response)) => return Some(stream),
            Err(e) => {
                tracing::warn!(attempt, %e, "live-gateway connect failed");
                if attempt + 1 < CONNECT_RETRIES {
                    tokio::time::sleep(CONNECT_BACKOFF).await;
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_for_maps_every_command() {
        assert_eq!(control_for(AdminCommand::StopConversation), Control::Stop);
        assert_eq!(
            control_for(AdminCommand::CancelAgentAudio {
                tts_request_id: "r".to_string()
            }),
            Control::CancelAgentAudio("r".to_string())
        );
        assert_eq!(
            control_for(AdminCommand::AgentAudioStarted {
                tts_request_id: "r2".to_string()
            }),
            Control::AgentAudioStarted("r2".to_string())
        );
        assert_eq!(
            control_for(AdminCommand::AgentAudioEnded),
            Control::AgentAudioEnded
        );
    }

    #[test]
    fn live_stream_url_rewrites_http_to_ws() {
        assert_eq!(
            live_stream_url("http://live-gateway:8090", "sess-1", "tok"),
            "ws://live-gateway:8090/v1/live-sessions/sess-1/stream?access_token=tok"
        );
    }

    #[test]
    fn live_stream_url_rewrites_https_to_wss() {
        assert_eq!(
            live_stream_url("https://api.example.com", "sess-1", "tok"),
            "wss://api.example.com/v1/live-sessions/sess-1/stream?access_token=tok"
        );
    }

    #[test]
    fn pcm16_to_f32_converts_little_endian_samples() {
        let bytes = [0x00u8, 0x00, 0x01, 0x00, 0xFF, 0x7F, 0x00, 0x80];
        let samples = pcm16_to_f32(&bytes);
        assert_eq!(samples.len(), 4);
        assert_eq!(samples[0], 0.0);
        assert!((samples[1] - (1.0 / 32768.0)).abs() < 1e-9);
        assert!((samples[2] - (32767.0 / 32768.0)).abs() < 1e-6);
        assert_eq!(samples[3], -1.0);
    }

    #[test]
    fn agent_audio_channel_is_conversation_scoped() {
        assert_eq!(
            agent_audio_channel("conv-1"),
            "conversation:conv-1:agent_audio"
        );
    }
}
