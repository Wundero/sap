//! Stateful streaming ASR clients and model routing.
//!
//! Live transcription talks to one persistent model stream per
//! `(stream_id, channel_index)` instead of sending independent requests for
//! each audio window. The wire protocol is documented in
//! `docs/model-protocols.md`: the client sends raw 16 kHz mono `i16` little-endian
//! PCM chunks and the model answers with zero or more ``partial``/``final``/
//! ``turn_end`` JSON events followed by an ``ack``.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::TranscribeError;

/// Target latency for words on a good network, in milliseconds.
pub const LIVE_LATENCY_TARGET_MS: u64 = 1_000;

/// Hard latency ceiling regardless of network conditions, in milliseconds.
pub const LIVE_LATENCY_CEILING_MS: u64 = 5_000;

/// Timeout for opening a streaming model WebSocket connection.
const LIVE_MODEL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout for sending to or waiting for an acknowledgement from a streaming model.
const LIVE_MODEL_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// One event emitted by a streaming ASR model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// Cumulative hypothesis for the current turn; replaces the previous partial.
    Partial {
        /// Text recognized so far in the current turn.
        text: String,
    },
    /// Final hypothesis for the current turn.
    Final {
        /// Final text for the current turn.
        text: String,
        /// Detected or requested language, when supplied by the model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// The current turn ended; the next partial starts a new turn.
    TurnEnd,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerMessage {
    Partial {
        text: String,
    },
    Final {
        text: String,
        #[serde(default)]
        language: Option<String>,
    },
    TurnEnd,
    Ack,
    Error {
        message: String,
    },
    Usage {
        usage: Box<sap_telemetry::ModelUsageReport>,
    },
}

/// A stateful model stream carrying decoder state between audio chunks.
#[async_trait]
pub trait StreamingSession: Send {
    /// Sends one chunk of 16 kHz mono PCM and returns events emitted for it.
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError>;

    /// Signals end of input and returns any final events.
    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError>;

    /// Milliseconds from the start of the last `push_pcm` to its first non-empty text event.
    fn last_first_text_ms(&self) -> Option<u64> {
        None
    }
}

/// Which tier of the live model configuration was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelTier {
    /// Dedicated always-warm per-language fast model.
    Fast {
        /// Normalized language code the model serves.
        language: String,
    },
    /// Broad multilingual fallback model.
    Fallback,
}

/// Selected live model endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    /// WebSocket URL of the streaming model service.
    pub url: String,
    /// Tier the selection belongs to.
    pub tier: ModelTier,
}

/// Live streaming models configured separately from final-pass ASR models.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingModelConfig {
    /// Multilingual fallback streaming model URL.
    pub fallback_url: Option<String>,
    /// Per-language fast streaming model URLs keyed by normalized language code.
    pub fast_languages: BTreeMap<String, String>,
}

impl StreamingModelConfig {
    /// Returns whether any live streaming model is configured.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.fallback_url.is_some() || !self.fast_languages.is_empty()
    }

    /// Selects the fast model for `language` when configured, else the fallback.
    #[must_use]
    pub fn select_model(&self, language: Option<&str>) -> Option<ModelSelection> {
        if let Some(language) = language
            .map(normalize_language_code)
            .filter(|value| !value.is_empty())
        {
            let primary = language.split_once('-').map(|(primary, _)| primary);
            let entry = self
                .fast_languages
                .get(&language)
                .map(|url| (language.clone(), url))
                .or_else(|| {
                    primary.and_then(|primary| {
                        self.fast_languages
                            .get(primary)
                            .map(|url| (primary.to_owned(), url))
                    })
                });
            if let Some((key, url)) = entry {
                return Some(ModelSelection {
                    url: url.clone(),
                    tier: ModelTier::Fast { language: key },
                });
            }
        }
        self.fallback_url.clone().map(|url| ModelSelection {
            url,
            tier: ModelTier::Fallback,
        })
    }
}

/// Normalizes a language tag for routing: lowercase, underscores to hyphens.
#[must_use]
pub fn normalize_language_code(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

/// Persistent WebSocket client for a streaming ASR model.
pub struct WebSocketStreamingSession {
    sink: SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>,
    source: SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    finished: bool,
    io_timeout: Duration,
    push_started: Option<Instant>,
    last_first_text_ms: Option<u64>,
}

impl WebSocketStreamingSession {
    /// Connects to `url`, optionally authenticating and passing a language hint.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is invalid or the WebSocket handshake fails or times out.
    pub async fn connect(
        url: &str,
        token: Option<&str>,
        language: Option<&str>,
    ) -> Result<Self, TranscribeError> {
        Self::connect_with_timeouts(
            url,
            token,
            language,
            LIVE_MODEL_CONNECT_TIMEOUT,
            LIVE_MODEL_IO_TIMEOUT,
        )
        .await
    }

    async fn connect_with_timeouts(
        url: &str,
        token: Option<&str>,
        language: Option<&str>,
        connect_timeout: Duration,
        io_timeout: Duration,
    ) -> Result<Self, TranscribeError> {
        let mut request = url.into_client_request().map_err(|error| {
            TranscribeError::new(format!("invalid streaming model URL: {error}"))
        })?;
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|error| TranscribeError::new(format!("invalid model token: {error}")))?;
            request.headers_mut().insert("authorization", value);
        }
        if let Some(language) = language
            .map(normalize_language_code)
            .filter(|value| !value.is_empty())
        {
            let value = HeaderValue::from_str(&language).map_err(|error| {
                TranscribeError::new(format!("invalid language header: {error}"))
            })?;
            request.headers_mut().insert("x-language", value);
        }
        if let Some(traceparent) = sap_telemetry::current_traceparent()
            && let Ok(value) = HeaderValue::from_str(&traceparent)
        {
            request.headers_mut().insert("traceparent", value);
        }
        request
            .headers_mut()
            .insert("x-sap-usage-stream", HeaderValue::from_static("1"));
        let socket = match tokio::time::timeout(connect_timeout, connect_async(request)).await {
            Ok(Ok((socket, _))) => socket,
            Ok(Err(error)) => {
                return Err(TranscribeError::new(format!(
                    "connect streaming model: {error}"
                )));
            }
            Err(_) => {
                return Err(TranscribeError::new(
                    "timed out connecting to streaming model",
                ));
            }
        };
        let (sink, source) = socket.split();
        Ok(Self {
            sink,
            source,
            finished: false,
            io_timeout,
            push_started: None,
            last_first_text_ms: None,
        })
    }

    fn record_first_text(&mut self, text: &str) {
        if text.is_empty() || self.last_first_text_ms.is_some() {
            return;
        }
        if let Some(started) = self.push_started {
            self.last_first_text_ms =
                Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
    }

    async fn read_until_ack(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        let mut events = Vec::new();
        loop {
            match self.source.next().await {
                Some(Ok(Message::Text(text))) => {
                    let message: ServerMessage = serde_json::from_str(&text).map_err(|error| {
                        TranscribeError::new(format!("invalid streaming model event: {error}"))
                    })?;
                    match message {
                        ServerMessage::Partial { text } => {
                            self.record_first_text(&text);
                            events.push(StreamEvent::Partial { text });
                        }
                        ServerMessage::Final { text, language } => {
                            self.record_first_text(&text);
                            events.push(StreamEvent::Final { text, language });
                        }
                        ServerMessage::TurnEnd => events.push(StreamEvent::TurnEnd),
                        ServerMessage::Ack => return Ok(events),
                        ServerMessage::Error { message } => {
                            return Err(TranscribeError::new(format!(
                                "streaming model error: {message}"
                            )));
                        }
                        ServerMessage::Usage { usage } => {
                            sap_telemetry::model_call::record_reported_usage(&usage);
                        }
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    self.sink
                        .send(Message::Pong(payload))
                        .await
                        .map_err(|error| {
                            TranscribeError::new(format!("streaming model pong failed: {error}"))
                        })?;
                }
                Some(Ok(Message::Close(_))) | None => {
                    if !events.is_empty() {
                        return Ok(events);
                    }
                    return Err(TranscribeError::new(
                        "streaming model closed before acknowledgement",
                    ));
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    return Err(TranscribeError::new(format!(
                        "streaming model read failed: {error}"
                    )));
                }
            }
        }
    }

    async fn send_message(&mut self, message: Message) -> Result<(), TranscribeError> {
        let timeout = self.io_timeout;
        match tokio::time::timeout(timeout, self.sink.send(message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(TranscribeError::new(format!(
                "streaming model send failed: {error}"
            ))),
            Err(_) => Err(TranscribeError::new("timed out sending to streaming model")),
        }
    }

    async fn read_ack_with_timeout(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        let timeout = self.io_timeout;
        match tokio::time::timeout(timeout, self.read_until_ack()).await {
            Ok(result) => result,
            Err(_) => Err(TranscribeError::new(
                "timed out waiting for streaming model acknowledgement",
            )),
        }
    }
}

#[async_trait]
impl StreamingSession for WebSocketStreamingSession {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        if self.finished {
            return Err(TranscribeError::new("streaming model session is finished"));
        }
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for sample in pcm {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.push_started = Some(Instant::now());
        self.last_first_text_ms = None;
        self.send_message(Message::Binary(bytes.into())).await?;
        self.read_ack_with_timeout().await
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        self.push_started = Some(Instant::now());
        self.last_first_text_ms = None;
        self.send_message(Message::Text(
            serde_json::json!({"type": "finish"}).to_string().into(),
        ))
        .await?;
        let events = self.read_ack_with_timeout().await?;
        let _ = self.sink.close().await;
        Ok(events)
    }

    fn last_first_text_ms(&self) -> Option<u64> {
        self.last_first_text_ms
    }
}

/// Routes live audio to a per-language fast streaming model or the fallback.
pub struct LiveModelRouter {
    config: StreamingModelConfig,
    token: Option<String>,
}

impl LiveModelRouter {
    /// Builds a router from live-only streaming model configuration.
    #[must_use]
    pub fn new(config: StreamingModelConfig) -> Self {
        Self {
            config,
            token: None,
        }
    }

    /// Sends `Authorization: Bearer <token>` to streaming model services.
    #[must_use]
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }

    /// Selection for one stream's language hint.
    #[must_use]
    pub fn select_model(&self, language: Option<&str>) -> Option<ModelSelection> {
        self.config.select_model(language)
    }

    /// Opens a model stream, degrading from a failed fast model to the fallback.
    ///
    /// # Errors
    ///
    /// Returns an error when no model is configured or every candidate fails.
    pub async fn open_live_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        let Some(selection) = self.config.select_model(language) else {
            return Err(TranscribeError::new(
                "no live streaming model is configured",
            ));
        };
        match WebSocketStreamingSession::connect(&selection.url, self.token.as_deref(), language)
            .await
        {
            Ok(session) => Ok(Box::new(session)),
            Err(error) => {
                if matches!(selection.tier, ModelTier::Fast { .. })
                    && let Some(fallback) = self.config.fallback_url.as_deref()
                    && fallback != selection.url
                {
                    tracing::warn!(
                        %error,
                        fast_url = %selection.url,
                        "fast live model connect failed; retrying with fallback"
                    );
                    return Ok(Box::new(
                        WebSocketStreamingSession::connect(
                            fallback,
                            self.token.as_deref(),
                            language,
                        )
                        .await?,
                    ));
                }
                Err(error)
            }
        }
    }
}

#[async_trait]
impl crate::Transcriber for LiveModelRouter {
    async fn transcribe(
        &self,
        _audio: crate::AudioInput<'_>,
        _policy: &crate::TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        Err(TranscribeError::new(
            "live model router only supports streaming sessions",
        ))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        self.open_live_stream(language).await
    }
}

/// Measured live streaming latency for one benchmark run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamingLatencyReport {
    /// Size of each paced audio chunk in milliseconds.
    pub chunk_ms: u64,
    /// Total duration of benchmark audio in milliseconds.
    pub audio_ms: u64,
    /// Number of chunks pushed to the model.
    pub chunks: usize,
    /// Number of text-bearing events returned by the model.
    pub text_events: usize,
    /// Per-chunk send-to-first-text latency samples, in milliseconds.
    pub latencies_ms: Vec<u64>,
    /// Median latency, or zero when no text event was produced.
    pub p50_ms: u64,
    /// 95th percentile latency, or zero when no text event was produced.
    pub p95_ms: u64,
    /// Maximum latency, or zero when no text event was produced.
    pub max_ms: u64,
    /// Target latency budget in milliseconds.
    pub target_ms: u64,
    /// Hard latency ceiling in milliseconds.
    pub ceiling_ms: u64,
    /// Whether the 95th percentile met the good-network target.
    pub meets_target: bool,
    /// Whether every measured chunk met the hard ceiling.
    pub meets_ceiling: bool,
}

/// Feeds `pcm` to a streaming model in fixed chunks and measures latency.
///
/// `chunk_samples` is the number of 16 kHz mono samples per chunk. When
/// `realtime` is true the caller is paced at real time between chunks so the
/// model sees realistic streaming input.
///
/// # Errors
///
/// Returns an error if the model stream cannot be opened, pushed, or finished.
pub async fn measure_streaming_latency(
    transcriber: &dyn crate::Transcriber,
    language: Option<&str>,
    pcm: &[i16],
    chunk_ms: u64,
    realtime: bool,
) -> Result<StreamingLatencyReport, TranscribeError> {
    let chunk_samples = usize::try_from(chunk_ms.max(20) * 16).unwrap_or(usize::MAX);
    let mut session = transcriber.open_stream(language).await?;
    let mut latencies = Vec::new();
    let mut text_events = 0_usize;
    for chunk in pcm.chunks(chunk_samples) {
        let started = tokio::time::Instant::now();
        let events = session.push_pcm(chunk).await?;
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let has_text = events.iter().any(|event| match event {
            StreamEvent::Partial { text } | StreamEvent::Final { text, .. } => !text.is_empty(),
            StreamEvent::TurnEnd => false,
        });
        text_events += events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    StreamEvent::Partial { .. } | StreamEvent::Final { .. }
                )
            })
            .count();
        if has_text {
            latencies.push(session.last_first_text_ms().unwrap_or(elapsed));
        }
        if realtime {
            tokio::time::sleep_until(started + Duration::from_millis(chunk_ms)).await;
        }
    }
    let final_events = session.finish().await?;
    text_events += final_events
        .iter()
        .filter(|event| {
            matches!(
                event,
                StreamEvent::Partial { .. } | StreamEvent::Final { .. }
            )
        })
        .count();
    let mut sorted = latencies.clone();
    sorted.sort_unstable();
    let p50_ms = percentile(&sorted, 50);
    let p95_ms = percentile(&sorted, 95);
    let max_ms = latencies.iter().copied().max().unwrap_or(0);
    let meets_target = !latencies.is_empty() && p95_ms <= LIVE_LATENCY_TARGET_MS;
    let meets_ceiling = max_ms <= LIVE_LATENCY_CEILING_MS;
    Ok(StreamingLatencyReport {
        chunk_ms,
        audio_ms: u64::try_from(pcm.len() * 1000 / 16_000).unwrap_or(0),
        chunks: pcm.chunks(chunk_samples).count(),
        text_events,
        latencies_ms: latencies,
        p50_ms,
        p95_ms,
        max_ms,
        target_ms: LIVE_LATENCY_TARGET_MS,
        ceiling_ms: LIVE_LATENCY_CEILING_MS,
        meets_target,
        meets_ceiling,
    })
}

fn percentile(sorted: &[u64], percentile: u64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (sorted.len() as u64 * percentile).div_ceil(100).max(1);
    let index = usize::try_from(rank - 1).unwrap_or(0).min(sorted.len() - 1);
    sorted[index]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use async_trait::async_trait;
    use axum::Router;
    use axum::extract::ws::{Message as AxumMessage, WebSocket};
    use axum::extract::{State, WebSocketUpgrade};
    use axum::routing::get;
    use serde_json::json;
    use tokio::sync::Mutex;

    use super::*;
    use crate::{AudioInput, TranscribePolicy, Transcriber};

    #[test]
    fn routes_fast_language_with_primary_subtag_fallback() {
        let config = StreamingModelConfig {
            fallback_url: Some("ws://fallback/stream".into()),
            fast_languages: BTreeMap::from([("en".into(), "ws://en/stream".into())]),
        };
        assert_eq!(
            config.select_model(Some("EN-us")),
            Some(ModelSelection {
                url: "ws://en/stream".into(),
                tier: ModelTier::Fast {
                    language: "en".into()
                }
            })
        );
        assert_eq!(
            config.select_model(Some("fr")),
            Some(ModelSelection {
                url: "ws://fallback/stream".into(),
                tier: ModelTier::Fallback
            })
        );
        assert!(config.select_model(None).is_some());
    }

    #[test]
    fn no_model_configured_selects_none() {
        let config = StreamingModelConfig::default();
        assert!(!config.is_configured());
        assert!(config.select_model(Some("en")).is_none());
    }

    #[derive(Clone, Default)]
    struct MockState {
        received: Arc<Mutex<Vec<Vec<i16>>>>,
        saw_finish: Arc<Mutex<bool>>,
    }

    async fn mock_stream(
        State(state): State<MockState>,
        upgrade: WebSocketUpgrade,
    ) -> impl axum::response::IntoResponse {
        upgrade.on_upgrade(move |socket| serve_mock(socket, state))
    }

    async fn serve_mock(mut socket: WebSocket, state: MockState) {
        let mut text = String::new();
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                AxumMessage::Binary(bytes) => {
                    let pcm: Vec<i16> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| i16::from_le_bytes(*pair))
                        .collect();
                    state.received.lock().await.push(pcm);
                    text.push_str("word ");
                    let _ = socket
                        .send(AxumMessage::Text(
                            json!({"type": "partial", "text": text.trim()})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    let _ = socket
                        .send(AxumMessage::Text(json!({"type": "ack"}).to_string().into()))
                        .await;
                }
                AxumMessage::Text(message) => {
                    let value: serde_json::Value = serde_json::from_str(&message).unwrap();
                    if value["type"] == "finish" {
                        *state.saw_finish.lock().await = true;
                        let _ = socket
                            .send(AxumMessage::Text(
                                json!({"type": "final", "text": text.trim()})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        let _ = socket
                            .send(AxumMessage::Text(
                                json!({"type": "turn_end"}).to_string().into(),
                            ))
                            .await;
                        let _ = socket
                            .send(AxumMessage::Text(json!({"type": "ack"}).to_string().into()))
                            .await;
                    }
                }
                AxumMessage::Close(_) => break,
                _ => {}
            }
        }
    }

    async fn spawn_mock() -> (String, MockState) {
        let state = MockState::default();
        let app = Router::new()
            .route("/stream", get(mock_stream))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("ws://{address}/stream"), state)
    }

    #[tokio::test]
    async fn websocket_session_carries_state_between_chunks() {
        let (url, state) = spawn_mock().await;
        let mut session = WebSocketStreamingSession::connect(&url, None, Some("en"))
            .await
            .unwrap();
        let first = session.push_pcm(&[1, 2, 3]).await.unwrap();
        assert_eq!(
            first,
            vec![StreamEvent::Partial {
                text: "word".into()
            }]
        );
        let second = session.push_pcm(&[4, 5]).await.unwrap();
        assert_eq!(
            second,
            vec![StreamEvent::Partial {
                text: "word word".into()
            }]
        );
        assert_eq!(state.received.lock().await.len(), 2);
        let final_events = session.finish().await.unwrap();
        assert_eq!(
            final_events,
            vec![
                StreamEvent::Final {
                    text: "word word".into(),
                    language: None
                },
                StreamEvent::TurnEnd
            ]
        );
        assert!(*state.saw_finish.lock().await);
    }

    struct TestStreamingTranscriber;

    #[async_trait]
    impl Transcriber for TestStreamingTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, TranscribeError> {
            Err(TranscribeError::new("not used"))
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        async fn open_stream(
            &self,
            _language: Option<&str>,
        ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
            Ok(Box::new(TestSession { chunks: 0 }))
        }
    }

    struct TestSession {
        chunks: usize,
    }

    #[async_trait]
    impl StreamingSession for TestSession {
        async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
            self.chunks += 1;
            let _ = pcm;
            Ok(vec![StreamEvent::Partial {
                text: format!("chunk {}", self.chunks),
            }])
        }

        async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn benchmark_reports_latencies_and_targets() {
        let pcm = vec![0_i16; 16_000];
        let report = measure_streaming_latency(&TestStreamingTranscriber, None, &pcm, 500, false)
            .await
            .unwrap();
        assert_eq!(report.chunks, 2);
        assert_eq!(report.latencies_ms.len(), 2);
        assert_eq!(report.audio_ms, 1_000);
        assert!(report.meets_target);
        assert!(report.meets_ceiling);
        assert!(report.max_ms <= report.p95_ms.max(5_000));
    }

    #[test]
    fn percentile_handles_empty_single_and_boundary_samples() {
        assert_eq!(percentile(&[], 50), 0);
        assert_eq!(percentile(&[7], 95), 7);
        assert_eq!(percentile(&[10, 20, 30, 40], 50), 20);
        assert_eq!(percentile(&[10, 20, 30, 40], 95), 40);
        assert_eq!(percentile(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95), 10);
    }

    async fn stall_stream(upgrade: WebSocketUpgrade) -> impl axum::response::IntoResponse {
        upgrade.on_upgrade(|mut socket: WebSocket| async move {
            while let Some(Ok(_)) = socket.recv().await {}
        })
    }

    #[tokio::test]
    async fn websocket_session_times_out_waiting_for_ack() {
        let app = Router::new().route("/stream", get(stall_stream));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut session = WebSocketStreamingSession::connect_with_timeouts(
            &format!("ws://{address}/stream"),
            None,
            None,
            Duration::from_secs(1),
            Duration::from_millis(50),
        )
        .await
        .unwrap();
        let started = Instant::now();
        let error = session.push_pcm(&[1, 2, 3]).await.unwrap_err();
        assert!(error.0.contains("timed out"), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn websocket_connect_times_out_on_stalled_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(stream);
        });
        let error = WebSocketStreamingSession::connect_with_timeouts(
            &format!("ws://{address}/stream"),
            None,
            None,
            Duration::from_millis(50),
            Duration::from_millis(50),
        )
        .await
        .err()
        .expect("connect should time out");
        assert!(error.0.contains("timed out"), "{error:?}");
        server.abort();
    }

    #[tokio::test]
    async fn router_falls_back_when_fast_model_is_unreachable() {
        let (fallback_url, state) = spawn_mock().await;
        let app = Router::new().route(
            "/stream",
            get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fast_address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let router = LiveModelRouter::new(StreamingModelConfig {
            fallback_url: Some(fallback_url),
            fast_languages: BTreeMap::from([("en".into(), format!("ws://{fast_address}/stream"))]),
        });
        let mut session = router.open_live_stream(Some("en")).await.unwrap();
        let events = session.push_pcm(&[1, 2, 3]).await.unwrap();
        assert_eq!(
            events,
            vec![StreamEvent::Partial {
                text: "word".into()
            }]
        );
        assert_eq!(state.received.lock().await.len(), 1);
    }
}
