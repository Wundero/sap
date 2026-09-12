//! In-flight synthesis cancellation registry.

use std::collections::HashMap;

use tokio::sync::{RwLock, watch};

/// Registry of in-flight synthesis requests, keyed by `tts_request_id`.
///
/// Each registered request owns a [`watch::Sender`]; cancelling sends `true`,
/// which the delivery path observes and stops on.
pub struct CancellationRegistry {
    inner: RwLock<HashMap<String, watch::Sender<bool>>>,
}

impl Default for CancellationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationRegistry {
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Register a new in-flight request and return its cancellation receiver.
    pub async fn register(&self, tts_request_id: &str) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        self.inner
            .write()
            .await
            .insert(tts_request_id.to_string(), tx);
        rx
    }

    /// Cancel an in-flight request.
    ///
    /// Returns `true` if the request was found and cancelled, `false` if the
    /// id is unknown (or already removed).
    pub async fn cancel(&self, tts_request_id: &str) -> bool {
        let guard = self.inner.read().await;
        match guard.get(tts_request_id) {
            Some(tx) => tx.send(true).is_ok(),
            None => false,
        }
    }

    /// Remove a request from the registry (e.g. after delivery completes).
    pub async fn remove(&self, tts_request_id: &str) {
        self.inner.write().await.remove(tts_request_id);
    }

    /// Number of currently-registered in-flight requests.
    pub async fn len(&self) -> usize {
        self.inner.read().await.len()
    }

    /// Whether the registry is empty.
    pub async fn is_empty(&self) -> bool {
        self.inner.read().await.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn register_then_cancel_returns_true() {
        let registry = CancellationRegistry::new();
        let id = "req-1";
        let rx = registry.register(id).await;
        assert!(!*rx.borrow());
        assert!(registry.cancel(id).await);
        assert!(*rx.borrow());
    }

    #[tokio::test]
    async fn cancel_unknown_returns_false() {
        let registry = CancellationRegistry::new();
        assert!(!registry.cancel("missing").await);
    }

    #[tokio::test]
    async fn remove_drops_entry() {
        let registry = CancellationRegistry::new();
        let id = "req-2";
        registry.register(id).await;
        assert_eq!(registry.len().await, 1);
        assert!(!registry.is_empty().await);

        registry.remove(id).await;
        assert_eq!(registry.len().await, 0);
        assert!(registry.is_empty().await);
        assert!(!registry.cancel(id).await);
    }
}
