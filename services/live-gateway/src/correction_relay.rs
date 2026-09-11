//! Redis pub/sub relay for rolling-correction messages.
//!
//! PSUBSCRIBEs to `session:*:corrections` and forwards each parseable
//! [`CorrectionMessage`] to the owning session's open WebSocket connections
//! as a [`LiveEvent::Correction`].

use futures_util::StreamExt;
use sap_live_core::events::LiveEvent;
use sap_live_core::messages::CorrectionMessage;
use uuid::Uuid;

use crate::ConnectionSet;
use crate::session::SessionId;

/// Relays correction messages from Redis pub/sub to WebSocket clients.
pub struct CorrectionRelay {
    client: redis::Client,
    connections: ConnectionSet,
}

impl CorrectionRelay {
    /// Build a relay backed by the given Redis client and connection set.
    #[must_use]
    pub fn new(client: redis::Client, connections: ConnectionSet) -> Self {
        Self {
            client,
            connections,
        }
    }

    /// Run the relay until cancelled: PSUBSCRIBE `session:*:corrections` and
    /// forward every parseable correction to the owning session's clients.
    ///
    /// # Errors
    ///
    /// Returns an error when the pub/sub connection or subscription fails.
    pub async fn run(self) -> anyhow::Result<()> {
        let mut ps = self.client.get_async_pubsub().await?;
        ps.psubscribe("session:*:corrections").await?;

        while let Some(msg) = ps.on_message().next().await {
            let channel = msg.get_channel_name();
            let Some(session_id) = extract_session_id(channel) else {
                tracing::warn!(%channel, "correction on unparseable channel");
                continue;
            };
            let Ok(payload) = msg.get_payload::<String>() else {
                continue;
            };
            let Some(correction) = parse_correction(&payload) else {
                continue;
            };
            let event = correction_to_event(&correction);
            forward_to_session(&self.connections, session_id, event).await;
        }
        Ok(())
    }
}

/// Forward an event to every open client connection of a session.
async fn forward_to_session(connections: &ConnectionSet, session_id: SessionId, event: LiveEvent) {
    if let Some(streams) = connections.read().await.get(&session_id) {
        for tx in streams.values() {
            let _ = tx.send(event.clone());
        }
    }
}

/// Parse a Redis payload into a [`CorrectionMessage`].
///
/// Logs a warning and returns `None` on invalid JSON.
#[must_use]
pub fn parse_correction(payload: &str) -> Option<CorrectionMessage> {
    match serde_json::from_str::<CorrectionMessage>(payload) {
        Ok(msg) => Some(msg),
        Err(error) => {
            tracing::warn!(%error, "dropping unparseable correction message");
            None
        }
    }
}

/// Extract the session UUID from a `session:{id}:corrections` channel name.
///
/// Returns `None` when the channel does not have the expected shape or the
/// middle segment is not a valid UUID.
#[must_use]
pub fn extract_session_id(channel: &str) -> Option<SessionId> {
    let middle = channel
        .strip_prefix("session:")?
        .strip_suffix(":corrections")?;
    Some(SessionId(Uuid::parse_str(middle).ok()?))
}

/// Map a [`CorrectionMessage`] to the client-facing [`LiveEvent`].
#[must_use]
pub fn correction_to_event(msg: &CorrectionMessage) -> LiveEvent {
    LiveEvent::Correction {
        stream_id: msg.stream_id.clone(),
        channel: msg.channel,
        window: Some(msg.window.clone()),
        spans: msg.spans.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use sap_live_core::events::{CorrectionSpan, CorrectionWindow};
    use tokio::sync::{RwLock, mpsc};

    use super::*;

    fn sample_correction() -> CorrectionMessage {
        CorrectionMessage {
            session_id: Uuid::new_v4().to_string(),
            stream_id: "0".into(),
            channel: 1,
            window: CorrectionWindow {
                start_ts: 1.0,
                end_ts: 3.0,
            },
            spans: vec![CorrectionSpan {
                start_char: 0,
                end_char: 5,
                old_text: "helo".into(),
                new_text: "hello".into(),
            }],
        }
    }

    #[test]
    fn parse_correction_valid_and_invalid() {
        let msg = sample_correction();
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(parse_correction(&json), Some(msg));
        assert_eq!(parse_correction("not json"), None);
        assert_eq!(parse_correction(""), None);
        assert_eq!(parse_correction("{\"session_id\":1}"), None);
    }

    #[test]
    fn extract_session_id_valid_and_invalid() {
        let id = Uuid::new_v4();
        let channel = format!("session:{id}:corrections");
        assert_eq!(extract_session_id(&channel), Some(SessionId(id)));
        assert_eq!(extract_session_id("session:not-a-uuid:corrections"), None);
        assert_eq!(extract_session_id("other:prefix"), None);
        assert_eq!(extract_session_id(&format!("session:{id}:turns")), None);
        assert_eq!(extract_session_id(""), None);
    }

    #[test]
    fn correction_to_event_maps_window_and_spans() {
        let msg = sample_correction();
        let event = correction_to_event(&msg);
        let LiveEvent::Correction {
            stream_id,
            channel,
            window,
            spans,
        } = event
        else {
            panic!("expected Correction event");
        };
        assert_eq!(stream_id, "0");
        assert_eq!(channel, 1);
        assert_eq!(window, Some(msg.window));
        assert_eq!(spans, msg.spans);
    }

    #[tokio::test]
    async fn forward_delivers_to_connected_session() {
        let connections: ConnectionSet = Arc::new(RwLock::new(HashMap::new()));
        let session_id = SessionId::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut streams = HashMap::new();
        streams.insert("0".to_string(), tx);
        connections.write().await.insert(session_id, streams);

        let msg = sample_correction();
        let event = correction_to_event(&msg);
        let expected = event.clone();
        forward_to_session(&connections, session_id, event).await;
        assert_eq!(rx.recv().await, Some(expected));

        forward_to_session(&connections, SessionId::new(), correction_to_event(&msg)).await;
        assert!(rx.try_recv().is_err(), "no delivery when session unknown");

        connections.write().await.insert(session_id, HashMap::new());
        forward_to_session(&connections, session_id, correction_to_event(&msg)).await;
        assert!(
            rx.try_recv().is_err(),
            "no delivery after client disconnect"
        );
    }
}
