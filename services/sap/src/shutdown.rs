//! Graceful shutdown coordination for the API and worker roles.

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

/// Shared draining state. Clones observe the same shutdown deadline.
#[derive(Clone)]
pub struct Shutdown {
    tx: watch::Sender<Option<Instant>>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl Shutdown {
    /// Creates a shutdown handle that has not started draining.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = watch::channel(None);
        Self { tx }
    }

    /// Starts draining and returns the deadline for completing or releasing in-flight work.
    pub fn begin(&self, grace: Duration) -> Instant {
        let existing = *self.tx.borrow();
        if let Some(deadline) = existing {
            return deadline;
        }
        let deadline = Instant::now() + grace;
        self.tx.send_replace(Some(deadline));
        deadline
    }

    /// Returns whether draining has started.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.tx.borrow().is_some()
    }

    /// Subscribes to draining notifications.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Option<Instant>> {
        self.tx.subscribe()
    }
}

/// Waits until the shutdown receiver observes a drain deadline.
pub async fn wait_for_drain(shutdown: &mut watch::Receiver<Option<Instant>>) {
    if shutdown.borrow().is_some() {
        return;
    }
    loop {
        if shutdown.changed().await.is_err() {
            return;
        }
        if shutdown.borrow().is_some() {
            return;
        }
    }
}

/// Returns the WebSocket message sent to live clients before a graceful shutdown.
#[must_use]
pub fn reconnect_message() -> serde_json::Value {
    serde_json::json!({
        "type": "error",
        "code": "server_shutting_down",
        "message": "server is shutting down; reconnect to resume",
        "fatal": true,
        "reconnect": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn begin_is_idempotent_and_notifies_waiters() {
        let shutdown = Shutdown::new();
        let mut receiver = shutdown.subscribe();
        assert!(!shutdown.is_draining());
        let first = shutdown.begin(Duration::from_secs(5));
        let second = shutdown.begin(Duration::from_secs(1));
        assert_eq!(first, second);
        assert!(shutdown.is_draining());
        tokio::time::timeout(Duration::from_secs(1), wait_for_drain(&mut receiver))
            .await
            .unwrap();
        assert_eq!(reconnect_message()["code"], "server_shutting_down");
    }
}
