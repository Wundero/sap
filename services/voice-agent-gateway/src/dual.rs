//! Dual-delivery hub: fan-out to client and admin streams per conversation.
//!
//! The admin stream receives the same transcript events the client receives
//! plus conversation-specific events, so this hub holds two sender maps per
//! conversation — one of [`OutboundFrame`]s (clients) and one of raw JSON
//! values (admins). Closed senders are dropped silently on every send.

use std::collections::HashMap;

use tokio::sync::RwLock;
use tokio::sync::mpsc::UnboundedSender;

use crate::events::{ConversationEvent, OutboundFrame};

/// Identifier for a connected stream within a conversation.
pub type ClientId = u64;

/// Per-conversation dual-delivery hub.
#[derive(Debug, Default)]
pub struct ConversationHub {
    entries: RwLock<HashMap<String, HubEntry>>,
}

/// Registered senders for one conversation.
#[derive(Debug, Default)]
struct HubEntry {
    /// Client stream senders.
    clients: HashMap<ClientId, UnboundedSender<OutboundFrame>>,
    /// Admin stream senders.
    admins: HashMap<ClientId, UnboundedSender<serde_json::Value>>,
}

impl ConversationHub {
    /// Create an empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a client stream sender; returns the client count after insert.
    pub async fn register_client(
        &self,
        conversation_id: &str,
        id: ClientId,
        tx: UnboundedSender<OutboundFrame>,
    ) -> usize {
        let mut entries = self.entries.write().await;
        let entry = entries.entry(conversation_id.to_string()).or_default();
        entry.clients.insert(id, tx);
        entry.clients.len()
    }

    /// Unregister a client stream sender; returns the client count after removal.
    pub async fn unregister_client(&self, conversation_id: &str, id: ClientId) -> usize {
        let mut entries = self.entries.write().await;
        let Some(entry) = entries.get_mut(conversation_id) else {
            return 0;
        };
        entry.clients.remove(&id);
        entry.clients.len()
    }

    /// Register an admin stream sender; returns the admin count after insert.
    pub async fn register_admin(
        &self,
        conversation_id: &str,
        id: ClientId,
        tx: UnboundedSender<serde_json::Value>,
    ) -> usize {
        let mut entries = self.entries.write().await;
        let entry = entries.entry(conversation_id.to_string()).or_default();
        entry.admins.insert(id, tx);
        entry.admins.len()
    }

    /// Unregister an admin stream sender; returns the admin count after removal.
    pub async fn unregister_admin(&self, conversation_id: &str, id: ClientId) -> usize {
        let mut entries = self.entries.write().await;
        let Some(entry) = entries.get_mut(conversation_id) else {
            return 0;
        };
        entry.admins.remove(&id);
        entry.admins.len()
    }

    /// Number of registered client senders for a conversation.
    pub async fn client_count(&self, conversation_id: &str) -> usize {
        self.entries
            .read()
            .await
            .get(conversation_id)
            .map_or(0, |entry| entry.clients.len())
    }

    /// Number of registered admin senders for a conversation.
    pub async fn admin_count(&self, conversation_id: &str) -> usize {
        self.entries
            .read()
            .await
            .get(conversation_id)
            .map_or(0, |entry| entry.admins.len())
    }

    /// Fan a frame out to all client senders, ignoring closed receivers.
    pub async fn send_to_clients(&self, conversation_id: &str, frame: OutboundFrame) {
        let txs: Vec<_> = {
            let entries = self.entries.read().await;
            entries
                .get(conversation_id)
                .map(|entry| entry.clients.values().cloned().collect())
                .unwrap_or_default()
        };
        for tx in txs {
            let _ = tx.send(frame.clone());
        }
    }

    /// Fan a JSON event out to all admin senders, ignoring closed receivers.
    pub async fn send_to_admins(&self, conversation_id: &str, event: serde_json::Value) {
        let txs: Vec<_> = {
            let entries = self.entries.read().await;
            entries
                .get(conversation_id)
                .map(|entry| entry.admins.values().cloned().collect())
                .unwrap_or_default()
        };
        for tx in txs {
            let _ = tx.send(event.clone());
        }
    }

    /// Broadcast a conversation event.
    ///
    /// The event is always sent to admins as JSON. [`ConversationEvent::WakeDetected`]
    /// and [`ConversationEvent::Stopped`] are additionally sent to clients as
    /// JSON; [`ConversationEvent::BargeIn`] and [`ConversationEvent::EndOfThought`]
    /// are admin-only.
    pub async fn broadcast_event(&self, conversation_id: &str, event: &ConversationEvent) {
        let Ok(value) = serde_json::to_value(event) else {
            return;
        };
        self.send_to_admins(conversation_id, value.clone()).await;
        if matches!(
            event,
            ConversationEvent::WakeDetected { .. } | ConversationEvent::Stopped
        ) {
            self.send_to_clients(conversation_id, OutboundFrame::Json(value))
                .await;
        }
    }

    /// Remove a conversation's entry entirely.
    pub async fn cleanup(&self, conversation_id: &str) {
        self.entries.write().await.remove(conversation_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn send_to_clients_fans_out_to_all() {
        let hub = ConversationHub::new();
        let (tx1, mut rx1) = mpsc::unbounded_channel();
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        assert_eq!(hub.register_client("c1", 1, tx1).await, 1);
        assert_eq!(hub.register_client("c1", 2, tx2).await, 2);

        hub.send_to_clients("c1", OutboundFrame::Json(serde_json::json!({"x": 1})))
            .await;

        assert!(matches!(rx1.recv().await, Some(OutboundFrame::Json(_))));
        assert!(matches!(rx2.recv().await, Some(OutboundFrame::Json(_))));
    }

    #[tokio::test]
    async fn send_to_unknown_conversation_is_noop() {
        let hub = ConversationHub::new();
        hub.send_to_clients("missing", OutboundFrame::Binary(vec![1, 2]))
            .await;
        hub.send_to_admins("missing", serde_json::json!({"type": "x"}))
            .await;
        assert_eq!(hub.client_count("missing").await, 0);
        assert_eq!(hub.admin_count("missing").await, 0);
    }

    #[tokio::test]
    async fn closed_receivers_are_ignored() {
        let hub = ConversationHub::new();
        let (tx, rx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, tx).await;
        drop(rx); // close the receiver

        hub.send_to_clients("c1", OutboundFrame::Json(serde_json::json!({"x": 1})))
            .await;
        assert_eq!(hub.client_count("c1").await, 1);
    }

    #[tokio::test]
    async fn unregister_decrements_counts() {
        let hub = ConversationHub::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, tx).await;
        assert_eq!(hub.unregister_client("c1", 1).await, 0);
        assert_eq!(hub.client_count("c1").await, 0);
    }

    #[tokio::test]
    async fn broadcast_wake_detected_goes_to_both() {
        let hub = ConversationHub::new();
        let (ctx, mut crx) = mpsc::unbounded_channel();
        let (atx, mut arx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, ctx).await;
        hub.register_admin("c1", 1, atx).await;

        hub.broadcast_event(
            "c1",
            &ConversationEvent::WakeDetected {
                matched_phrase: "hey sap".to_string(),
            },
        )
        .await;

        match crx.recv().await {
            Some(OutboundFrame::Json(v)) => {
                assert_eq!(v["type"], "wake_detected");
                assert_eq!(v["matched_phrase"], "hey sap");
            }
            other => panic!("expected JSON frame, got {other:?}"),
        }
        let admin = arx.recv().await.unwrap();
        assert_eq!(admin["type"], "wake_detected");
    }

    #[tokio::test]
    async fn broadcast_barge_in_goes_to_admin_only() {
        let hub = ConversationHub::new();
        let (ctx, mut crx) = mpsc::unbounded_channel();
        let (atx, mut arx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, ctx).await;
        hub.register_admin("c1", 1, atx).await;

        hub.broadcast_event("c1", &ConversationEvent::BargeIn).await;

        let admin = arx.recv().await.unwrap();
        assert_eq!(admin["type"], "barge_in");
        assert!(crx.try_recv().is_err());
    }

    #[tokio::test]
    async fn broadcast_end_of_thought_goes_to_admin_only() {
        let hub = ConversationHub::new();
        let (ctx, mut crx) = mpsc::unbounded_channel();
        let (atx, mut arx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, ctx).await;
        hub.register_admin("c1", 1, atx).await;

        hub.broadcast_event("c1", &ConversationEvent::EndOfThought)
            .await;

        let admin = arx.recv().await.unwrap();
        assert_eq!(admin["type"], "end_of_thought");
        assert!(crx.try_recv().is_err());
    }

    #[tokio::test]
    async fn broadcast_stopped_goes_to_both() {
        let hub = ConversationHub::new();
        let (ctx, mut crx) = mpsc::unbounded_channel();
        let (atx, mut arx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, ctx).await;
        hub.register_admin("c1", 1, atx).await;

        hub.broadcast_event("c1", &ConversationEvent::Stopped).await;

        match crx.recv().await {
            Some(OutboundFrame::Json(v)) => assert_eq!(v["type"], "stopped"),
            other => panic!("expected JSON frame, got {other:?}"),
        }
        let admin = arx.recv().await.unwrap();
        assert_eq!(admin["type"], "stopped");
    }

    #[tokio::test]
    async fn cleanup_removes_conversation() {
        let hub = ConversationHub::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        hub.register_client("c1", 1, tx).await;
        assert_eq!(hub.client_count("c1").await, 1);
        hub.cleanup("c1").await;
        assert_eq!(hub.client_count("c1").await, 0);
    }
}
