//! Conversation-attached delivery for the Phase 21 client-stream contract.
//!
//! Binary agent-audio frames are multiplexed with JSON transcript events on a
//! conversation's client-facing stream. The live gateway's client-stream sink
//! does not exist yet (Phase 21), so this module delivers against an abstract
//! [`ClientStreamSink`] and is unit-tested in isolation. Binary frames carry
//! raw audio with no envelope — the transport's binary/text framing (e.g.
//! WebSocket opcode) is what distinguishes audio from JSON.

use redis::aio::ConnectionManager;
use tokio::sync::watch;

/// A frame destined for a Phase 21 conversation client-stream.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientFrame {
    /// A JSON event (e.g. transcript), delivered as a text frame.
    Json(serde_json::Value),
    /// Raw audio bytes, delivered as a binary frame.
    AgentAudio(Vec<u8>),
}

/// Redis channel a conversation's audio is published to.
///
/// Phase 21 subscribes to this channel and writes each message to the
/// conversation's client-stream as a binary frame.
#[must_use]
pub fn agent_audio_channel(conversation_id: &str) -> String {
    format!("conversation:{conversation_id}:agent_audio")
}

/// Errors from conversation-attached delivery.
#[derive(Debug, thiserror::Error)]
pub enum ConversationError {
    /// The client stream rejected a frame.
    #[error("client stream send failed: {0}")]
    Send(String),
    /// Delivery was cancelled before completion.
    #[error("conversation delivery cancelled")]
    Cancelled,
}

/// Abstract sink for a conversation client-stream (Phase 21 provides the real one).
#[async_trait::async_trait]
pub trait ClientStreamSink: Send + Sync {
    /// Send one frame to the conversation's client-stream.
    async fn send(&self, frame: ClientFrame) -> Result<(), ConversationError>;
}

/// Stream `chunks` to `sink` as [`ClientFrame::AgentAudio`] frames until the
/// stream ends or `cancel` fires.
///
/// # Errors
///
/// Returns [`ConversationError::Cancelled`] when cancellation fires
/// mid-stream, and [`ConversationError::Send`] when the sink rejects a frame.
pub async fn deliver_audio<S, I>(
    sink: &dyn ClientStreamSink,
    chunks: S,
    cancel: watch::Receiver<bool>,
) -> Result<(), ConversationError>
where
    S: futures_util::Stream<Item = I> + Send,
    I: Into<Vec<u8>> + Send,
{
    use futures_util::StreamExt;

    tokio::pin!(chunks);
    let mut cancel = cancel;

    loop {
        // Fast-path check before each chunk: guarantees prompt stop once
        // cancelled (the watch value is updated synchronously by `send`).
        if *cancel.borrow() {
            return Err(ConversationError::Cancelled);
        }

        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    return Err(ConversationError::Cancelled);
                }
            }
            next = chunks.next() => {
                match next {
                    Some(chunk) => {
                        sink.send(ClientFrame::AgentAudio(chunk.into())).await?;
                    }
                    None => return Ok(()),
                }
            }
        }
    }
}

/// [`ClientStreamSink`] that publishes frames to a conversation's Redis
/// channel as raw bytes.
///
/// Phase 21's live gateway subscribes to the channel and forwards each message
/// to the conversation's client-stream.
pub struct RedisConversationSink {
    conn: ConnectionManager,
    channel: String,
}

impl RedisConversationSink {
    /// Create a sink that publishes to `conversation_id`'s agent-audio channel.
    #[must_use]
    pub fn new(conn: ConnectionManager, conversation_id: &str) -> Self {
        Self {
            conn,
            channel: agent_audio_channel(conversation_id),
        }
    }
}

#[async_trait::async_trait]
impl ClientStreamSink for RedisConversationSink {
    async fn send(&self, frame: ClientFrame) -> Result<(), ConversationError> {
        // Raw audio is published as raw bytes; JSON frames are serialized text.
        let payload = match frame {
            ClientFrame::AgentAudio(bytes) => bytes,
            ClientFrame::Json(value) => {
                serde_json::to_vec(&value).expect("serialize JSON client frame")
            }
        };
        let mut conn = self.conn.clone();
        redis::cmd("PUBLISH")
            .arg(&self.channel)
            .arg(&payload)
            .query_async::<_, i64>(&mut conn)
            .await
            .map(|_| ())
            .map_err(|e| ConversationError::Send(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use futures_util::stream;

    /// In-test sink recording every frame in order.
    struct MockSink {
        frames: Mutex<Vec<ClientFrame>>,
    }

    impl MockSink {
        fn new() -> Self {
            Self {
                frames: Mutex::new(Vec::new()),
            }
        }

        fn frames(&self) -> Vec<ClientFrame> {
            self.frames.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl ClientStreamSink for MockSink {
        async fn send(&self, frame: ClientFrame) -> Result<(), ConversationError> {
            self.frames.lock().unwrap().push(frame);
            Ok(())
        }
    }

    #[tokio::test]
    async fn delivers_audio_frames_in_order() {
        let sink = MockSink::new();
        let (_tx, rx) = watch::channel(false);
        let chunks = stream::iter(vec![vec![1u8, 2], vec![3u8], vec![4, 5, 6]]);

        let result = deliver_audio(&sink, chunks, rx).await;

        assert!(result.is_ok());
        assert_eq!(
            sink.frames(),
            vec![
                ClientFrame::AgentAudio(vec![1, 2]),
                ClientFrame::AgentAudio(vec![3]),
                ClientFrame::AgentAudio(vec![4, 5, 6]),
            ]
        );
    }

    #[tokio::test]
    async fn preserves_interleaved_order() {
        let sink = MockSink::new();
        // Pre-existing JSON transcript frame, then audio delivery appends.
        sink.send(ClientFrame::Json(serde_json::json!({"transcript": "hi"})))
            .await
            .unwrap();

        let (_tx, rx) = watch::channel(false);
        let chunks = stream::iter(vec![vec![10u8], vec![20u8]]);
        deliver_audio(&sink, chunks, rx).await.unwrap();

        assert_eq!(
            sink.frames(),
            vec![
                ClientFrame::Json(serde_json::json!({"transcript": "hi"})),
                ClientFrame::AgentAudio(vec![10]),
                ClientFrame::AgentAudio(vec![20]),
            ]
        );
    }

    #[tokio::test]
    async fn cancel_mid_stream_stops_early() {
        /// Sink that cancels after the first frame.
        struct TriggerSink {
            tx: Mutex<Option<watch::Sender<bool>>>,
            frames: Mutex<Vec<ClientFrame>>,
        }

        #[async_trait::async_trait]
        impl ClientStreamSink for TriggerSink {
            async fn send(&self, frame: ClientFrame) -> Result<(), ConversationError> {
                self.frames.lock().unwrap().push(frame);
                if let Some(tx) = self.tx.lock().unwrap().take() {
                    let _ = tx.send(true);
                }
                Ok(())
            }
        }

        let (tx, rx) = watch::channel(false);
        let sink = TriggerSink {
            tx: Mutex::new(Some(tx)),
            frames: Mutex::new(Vec::new()),
        };
        let chunks = stream::iter(vec![vec![1u8], vec![2], vec![3], vec![4], vec![5]]);

        let result = deliver_audio(&sink, chunks, rx).await;

        assert!(matches!(result, Err(ConversationError::Cancelled)));
        let delivered = sink.frames.lock().unwrap().len();
        assert!(
            delivered < 5,
            "delivered {delivered} frames, expected fewer than 5"
        );
    }
}
