//! Dead-letter message type for failed job routing.

use chrono::{DateTime, Utc};
use sap_core::types::JobId;
use serde::{Deserialize, Serialize};

/// A message routed to the dead-letter queue after exceeding max delivery attempts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadLetterMessage {
    pub job_id: JobId,
    pub stage: String,
    pub original_message_id: String,
    pub delivery_count: u32,
    pub last_error: String,
    pub moved_at: DateTime<Utc>,
}
