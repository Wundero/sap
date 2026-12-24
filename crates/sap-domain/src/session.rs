//! Durable live-session state.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Identifies a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    /// Creates a new time-ordered session identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Who supplies provisional transcript text for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftMode {
    /// The server generates provisional transcripts.
    Server,
    /// The client may submit untrusted draft annotations.
    Client,
}

impl DraftMode {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
        }
    }
}

/// Lifecycle of a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// Accepting audio and drafts.
    Open,
    /// No longer accepting input.
    Closed,
}

impl SessionStatus {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

/// An untrusted provisional transcript range supplied by a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DraftAnnotation {
    /// Stable client-owned draft identifier. Older clients may omit it.
    #[serde(default)]
    #[schema(required = true)]
    pub draft_id: Option<Uuid>,
    /// Replaces the previous content for this draft when greater.
    #[serde(default)]
    #[schema(required = true)]
    pub revision: Option<u64>,
    /// Stream within the session.
    pub stream_id: u16,
    /// Channel within the stream.
    pub channel_index: u16,
    /// Start offset in milliseconds from the start of the session audio.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Draft text. Never authoritative and never passed to agent tools.
    pub text: String,
}

/// Lifecycle of a conversational agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationState {
    /// Accepting turns and audio.
    Active,
    /// Terminal; no further turns are accepted.
    Stopped,
}

impl ConversationState {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stopped => "stopped",
        }
    }
}
