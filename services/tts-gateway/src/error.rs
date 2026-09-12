//! Gateway error types mapped to HTTP responses.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

/// Errors surfaced by TTS gateway route handlers.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// Client-supplied input was malformed or unsupported.
    #[error("{0}")]
    BadRequest(String),
    /// The targeted resource does not exist.
    #[error("{0}")]
    NotFound(String),
    /// The upstream synthesis service failed.
    #[error("upstream synthesis failed: {0}")]
    Upstream(String),
    /// A dependency required for this delivery path is unavailable.
    #[error("{0}")]
    ServiceUnavailable(String),
}

impl IntoResponse for GatewayError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Upstream(_) => StatusCode::BAD_GATEWAY,
            Self::ServiceUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        };
        (
            status,
            Json(serde_json::json!({ "error": self.to_string() })),
        )
            .into_response()
    }
}
