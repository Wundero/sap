//! Tenant, application, and credential identity types.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// Creates a new time-ordered identifier.
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

id_type!(
    /// Identifies a tenant.
    TenantId
);
id_type!(
    /// Identifies an application inside a tenant.
    AppId
);
id_type!(
    /// Identifies an authenticated principal.
    PrincipalId
);
id_type!(
    /// Identifies an API key or internal service credential.
    ApiKeyId
);

/// A resource kind that can be named by a delegated grant or live ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// App-facing recording.
    Recording,
    /// Conversational agent session.
    Conversation,
    /// Streaming speech request.
    TtsRequest,
    /// Caller-owned speaker identity.
    Speaker,
}

impl ResourceKind {
    /// Returns the stored database value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Conversation => "conversation",
            Self::TtsRequest => "tts_request",
            Self::Speaker => "speaker",
        }
    }

    /// Parses a stored resource kind.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "recording" => Some(Self::Recording),
            "conversation" => Some(Self::Conversation),
            "tts_request" => Some(Self::TtsRequest),
            "speaker" => Some(Self::Speaker),
            _ => None,
        }
    }
}

/// The tenant and application that own a durable resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceOwner {
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning application.
    pub app_id: AppId,
}
