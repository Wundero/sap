//! WebSocket handlers and live ASR engine abstraction for English Zipformer streaming.

use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use async_trait::async_trait;
use axum::extract::ws::{Message, WebSocket};
use axum::{
    Router,
    extract::{State, WebSocketUpgrade},
    response::Response,
    routing::get,
};
use sap_live_core::chunk::parse_frame;
use sap_live_core::events::LiveEvent;
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream};
use tower_http::trace::TraceLayer;
use tracing::Instrument;

/// A live ASR stream handle.
///
/// Implementations are engine-specific; the trait exists so handlers can be
/// tested against a mock engine.
pub trait LiveStream: Send {
    /// Stable identifier for this stream, used as the usage-metrics run id.
    fn run_id(&self) -> &str;
}

/// Text event produced while decoding a live stream.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveTextEvent {
    /// Interim transcription.
    Partial {
        /// Transcribed text so far.
        text: String,
    },
    /// Final transcription for the stream.
    Final {
        /// Final transcribed text.
        text: String,
    },
}

/// Live ASR engine abstraction.
#[async_trait]
pub trait LiveEngine: Send + Sync {
    /// Concrete stream type produced by this engine.
    type Stream: LiveStream + Send;

    /// Create a new recognition stream.
    ///
    /// # Errors
    ///
    /// Returns an error if the engine cannot allocate a new stream.
    async fn create_stream(&self) -> anyhow::Result<Self::Stream>;

    /// Feed a chunk of audio samples into a stream and decode.
    ///
    /// Samples are expected to be 16 kHz mono `f32` PCM.
    ///
    /// # Errors
    ///
    /// Returns an error if decoding fails.
    async fn decode_chunk(
        &self,
        stream: &mut Self::Stream,
        samples: &[f32],
    ) -> anyhow::Result<LiveTextEvent>;

    /// Signal the end of a stream and return the final result.
    ///
    /// # Errors
    ///
    /// Returns an error if finalization fails.
    async fn end_stream(&self, stream: &mut Self::Stream) -> anyhow::Result<LiveTextEvent>;
}

/// Application state shared by Axum handlers.
pub struct AppState<E: LiveEngine> {
    /// The live ASR engine.
    pub engine: Arc<E>,
}

impl<E: LiveEngine> Clone for AppState<E> {
    fn clone(&self) -> Self {
        Self {
            engine: Arc::clone(&self.engine),
        }
    }
}

/// Build the service router.
pub fn router<E>(state: AppState<E>) -> Router
where
    E: LiveEngine + 'static,
{
    Router::new()
        .route("/health", get(health))
        .route("/stream", get(ws_stream::<E>))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Health check handler.
#[must_use]
pub async fn health() -> &'static str {
    "ok"
}

/// WebSocket upgrade handler for live streaming ASR.
pub async fn ws_stream<E: LiveEngine + 'static>(
    State(state): State<AppState<E>>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket<E: LiveEngine>(mut socket: WebSocket, state: AppState<E>) {
    let mut stream = match state.engine.create_stream().await {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(error = %err, "failed to create recognition stream");
            return;
        }
    };

    let run_id = stream.run_id().to_string();
    let ctx = sap_otel::UsageContext::default();
    let span = sap_otel::span("asr_live_fast_en.stream", &run_id, &ctx);

    let work = async move {
        let mut total_samples: usize = 0;

        loop {
            match socket.recv().await {
                Some(Ok(Message::Binary(data))) => {
                    if let Err(err) = process_binary_message(
                        &state,
                        &mut stream,
                        &data,
                        &mut total_samples,
                        &mut socket,
                    )
                    .await
                    {
                        tracing::error!(error = %err, "error processing binary message");
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    let _ = state.engine.end_stream(&mut stream).await;
                    break;
                }
                Some(Err(err)) => {
                    tracing::error!(error = %err, "websocket error");
                    break;
                }
                None => break,
                _ => {}
            }
        }

        let _ = socket.close().await;
    };

    work.instrument(span).await;
}

async fn process_binary_message<E: LiveEngine>(
    state: &AppState<E>,
    stream: &mut E::Stream,
    data: &[u8],
    total_samples: &mut usize,
    socket: &mut WebSocket,
) -> anyhow::Result<()> {
    let mut offset = 0;
    let mut watermark: u32 = 0;

    while offset < data.len() {
        let (frame, consumed) = parse_frame(&data[offset..])
            .with_context(|| format!("failed to parse chunk frame at offset {offset}"))?;
        offset += consumed;
        watermark = watermark.max(frame.sequence_index);

        if frame.is_audio() {
            let samples = pcm_i16_to_f32(&frame.payload);
            *total_samples += samples.len();
            let event = state.engine.decode_chunk(stream, &samples).await?;
            send_event(socket, &event, *total_samples).await?;
        }

        if frame.is_end_of_stream() {
            let event = state.engine.end_stream(stream).await?;
            send_event(socket, &event, *total_samples).await?;
            return Ok(());
        }
    }

    let ack = LiveEvent::Ack {
        stream_id: String::new(),
        channel: 0,
        watermark,
    };
    send_text(socket, &ack).await?;
    Ok(())
}

async fn send_event(
    socket: &mut WebSocket,
    event: &LiveTextEvent,
    total_samples: usize,
) -> anyhow::Result<()> {
    let ts = total_samples as f64 / 16_000.0;
    let stream_id = String::new();
    let live_event = match event {
        LiveTextEvent::Partial { text } => LiveEvent::PartialText {
            stream_id,
            channel: 0,
            text: text.clone(),
            ts,
            word_refs: None,
        },
        LiveTextEvent::Final { text } => LiveEvent::FinalText {
            stream_id,
            channel: 0,
            text: text.clone(),
            ts,
            word_refs: None,
        },
    };
    send_text(socket, &live_event).await
}

async fn send_text(socket: &mut WebSocket, event: &LiveEvent) -> anyhow::Result<()> {
    let json = serde_json::to_string(event).context("serialize live event")?;
    socket
        .send(Message::Text(json))
        .await
        .context("send websocket message")?;
    Ok(())
}

/// Convert little-endian 16-bit mono PCM bytes to normalized `f32` samples.
#[must_use]
pub fn pcm_i16_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|chunk| {
            let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
            f32::from(sample) / f32::from(i16::MAX)
        })
        .collect()
}

/// Sherpa-onnx based live engine using the Zipformer transducer model.
pub struct SherpaLiveEngine {
    /// Recognizer configuration used to create streams.
    config: OnlineRecognizerConfig,
    /// Shared online recognizer. Marked `Send`/`Sync` because the underlying
    /// sherpa-onnx C object is thread-safe for the operations we perform and
    /// all access is serialized through the mutex.
    recognizer: std::sync::Mutex<OnlineRecognizer>,
}

#[allow(unsafe_code)]
unsafe impl Send for SherpaLiveEngine {}

#[allow(unsafe_code)]
unsafe impl Sync for SherpaLiveEngine {}

impl SherpaLiveEngine {
    /// Create a new engine from a recognizer configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if the recognizer cannot be initialized.
    pub fn new(config: OnlineRecognizerConfig) -> anyhow::Result<Self> {
        let recognizer = OnlineRecognizer::create(&config)
            .with_context(|| "failed to create sherpa-onnx OnlineRecognizer")?;
        Ok(Self {
            config,
            recognizer: std::sync::Mutex::new(recognizer),
        })
    }
}

/// Sherpa-onnx live stream handle.
pub struct SherpaLiveStream {
    /// Underlying sherpa-onnx stream. Marked `Send` because it is only ever
    /// accessed while the owning [`SherpaLiveEngine`] is alive.
    stream: OnlineStream,
    /// Audio sample rate expected by the model.
    sample_rate: i32,
    /// Stable per-stream identifier used as the usage-metrics run id.
    run_id: String,
}

#[allow(unsafe_code)]
unsafe impl Send for SherpaLiveStream {}

impl LiveStream for SherpaLiveStream {
    fn run_id(&self) -> &str {
        &self.run_id
    }
}

#[async_trait]
impl LiveEngine for SherpaLiveEngine {
    type Stream = SherpaLiveStream;

    async fn create_stream(&self) -> anyhow::Result<Self::Stream> {
        let recognizer = self
            .recognizer
            .lock()
            .map_err(|_| anyhow::anyhow!("recognizer mutex poisoned"))?;
        let stream = recognizer.create_stream();
        Ok(SherpaLiveStream {
            stream,
            sample_rate: self.config.feat_config.sample_rate,
            run_id: uuid::Uuid::new_v4().to_string(),
        })
    }

    async fn decode_chunk(
        &self,
        stream: &mut Self::Stream,
        samples: &[f32],
    ) -> anyhow::Result<LiveTextEvent> {
        let start = Instant::now();
        stream.stream.accept_waveform(stream.sample_rate, samples);
        let recognizer = self
            .recognizer
            .lock()
            .map_err(|_| anyhow::anyhow!("recognizer mutex poisoned"))?;
        recognizer.decode(&stream.stream);
        let text = recognizer
            .get_result(&stream.stream)
            .map(|result| result.text)
            .unwrap_or_default();
        drop(recognizer);

        let elapsed = start.elapsed();
        let audio_seconds = samples.len() as f64 / f64::from(stream.sample_rate);
        let audio_bytes = (samples.len() * 2) as u64;
        sap_otel::usage_meter().record_model(
            &stream.run_id,
            &sap_otel::UsageContext::default(),
            "zipformer-en",
            "",
            audio_seconds,
            audio_bytes,
            elapsed,
        );

        Ok(LiveTextEvent::Partial { text })
    }

    async fn end_stream(&self, stream: &mut Self::Stream) -> anyhow::Result<LiveTextEvent> {
        stream.stream.input_finished();
        let recognizer = self
            .recognizer
            .lock()
            .map_err(|_| anyhow::anyhow!("recognizer mutex poisoned"))?;
        recognizer.decode(&stream.stream);
        let text = recognizer
            .get_result(&stream.stream)
            .map(|result| result.text)
            .unwrap_or_default();
        Ok(LiveTextEvent::Final { text })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_live_core::chunk::FLAG_AUDIO_CHUNK;

    /// Mock engine for unit tests.
    #[derive(Debug, Default)]
    struct MockLiveEngine {
        /// Prefix appended to every partial result.
        prefix: String,
    }

    impl MockLiveEngine {
        /// Create a new mock engine.
        fn new() -> Self {
            Self::default()
        }
    }

    /// Mock stream for unit tests.
    struct MockLiveStream {
        /// Accumulated fake transcript.
        text: String,
        /// Stable per-stream identifier.
        run_id: String,
    }

    impl LiveStream for MockLiveStream {
        fn run_id(&self) -> &str {
            &self.run_id
        }
    }

    #[async_trait]
    impl LiveEngine for MockLiveEngine {
        type Stream = MockLiveStream;

        async fn create_stream(&self) -> anyhow::Result<Self::Stream> {
            Ok(MockLiveStream {
                text: String::new(),
                run_id: uuid::Uuid::new_v4().to_string(),
            })
        }

        async fn decode_chunk(
            &self,
            stream: &mut Self::Stream,
            samples: &[f32],
        ) -> anyhow::Result<LiveTextEvent> {
            stream.text = format!("{}{}[{}]", self.prefix, stream.text, samples.len());
            Ok(LiveTextEvent::Partial {
                text: stream.text.clone(),
            })
        }

        async fn end_stream(&self, stream: &mut Self::Stream) -> anyhow::Result<LiveTextEvent> {
            Ok(LiveTextEvent::Final {
                text: stream.text.clone(),
            })
        }
    }

    fn make_frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(9 + payload.len());
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.push(flags);
        data.extend_from_slice(payload);
        data
    }

    #[test]
    fn pcm_i16_to_f32_normalizes() {
        let bytes = [0x00, 0x00, 0xff, 0x7f, 0x00, 0x80];
        let samples = pcm_i16_to_f32(&bytes);
        assert!((samples[0] - 0.0).abs() < f32::EPSILON);
        assert!((samples[1] - 1.0).abs() < 0.000_1);
        assert!((samples[2] + 1.0).abs() < 0.000_1);
    }

    #[test]
    fn parse_chunk_frame_roundtrip() {
        let payload = b"hello";
        let data = make_frame(7, payload, FLAG_AUDIO_CHUNK);
        let (frame, consumed) = parse_frame(&data).unwrap();
        assert_eq!(frame.sequence_index, 7);
        assert_eq!(frame.payload, payload);
        assert!(frame.is_audio());
        assert!(!frame.is_end_of_stream());
        assert_eq!(consumed, data.len());
    }

    #[tokio::test]
    async fn mock_engine_decodes_and_finalizes() {
        let engine = MockLiveEngine::new();
        let mut stream = engine.create_stream().await.unwrap();

        let event = engine.decode_chunk(&mut stream, &[0.0, 0.0]).await.unwrap();
        assert_eq!(event, LiveTextEvent::Partial { text: "[2]".into() });

        let event = engine.end_stream(&mut stream).await.unwrap();
        assert_eq!(event, LiveTextEvent::Final { text: "[2]".into() });
    }

    #[tokio::test]
    async fn health_handler_returns_ok() {
        let response = health().await;
        assert_eq!(response, "ok");
    }
}
