use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use sap_domain::ResourceOwner;
use sha2::{Digest, Sha256};

use crate::api::ApiError;

/// Reads a valid idempotency key from request headers.
pub(crate) fn key(headers: &HeaderMap) -> Result<Option<String>, &'static str> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| "Idempotency-Key must be visible ASCII")?;
    if value.is_empty() || value.chars().count() > 255 {
        return Err("Idempotency-Key must contain between 1 and 255 characters");
    }
    if value.chars().any(char::is_whitespace) {
        return Err("Idempotency-Key must not contain whitespace");
    }
    Ok(Some(value.to_owned()))
}

/// Hashes the exact JSON bytes sent with an idempotent request.
pub(crate) fn fingerprint(body: &[u8]) -> Vec<u8> {
    Sha256::digest(body).to_vec()
}

/// Parses a JSON request body without consuming it before fingerprinting.
pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<T, &'static str> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !is_json {
        return Err("Content-Type must be application/json");
    }
    serde_json::from_slice(body).map_err(|_| "invalid JSON request body")
}

/// Hashes a path-scoped request so keys cannot replay a different resource.
pub(crate) fn fingerprint_path(path: &str, body: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update([0]);
    hasher.update(body);
    hasher.finalize().to_vec()
}

/// Builds a JSON response from stored idempotent response bytes.
pub(crate) fn json_response(status: u16, body: Vec<u8>) -> Result<Response, ApiError> {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).map_err(|error| ApiError::Internal(error.to_string()))?;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

/// Rejects a conflicting reused key before request parsing and semantic validation.
pub(crate) async fn precheck(
    store: &sap_store::Store,
    owner: ResourceOwner,
    operation: &str,
    key: Option<&str>,
    fingerprint: &[u8],
) -> Result<(), ApiError> {
    if let Some(key) = key {
        store
            .check_idempotent_conflict(owner, operation, key, fingerprint)
            .await?;
    }
    Ok(())
}
