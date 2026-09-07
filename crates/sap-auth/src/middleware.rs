//! Tower layer + axum extractor for `Authorization: Bearer …` authentication.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use axum::Json;
use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use axum::http::{HeaderValue, Request, Response, StatusCode};
use axum::response::IntoResponse;
use sap_live_core::types::SessionId;
use tower::{Layer, Service};

use crate::config::AuthConfig;
use crate::error::AuthError;
use crate::token::validate_access_token;

/// Session identity extracted from a validated request.
#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    /// The session ID embedded in the access token.
    pub session_id: SessionId,
}

/// Tower [`Layer`] that validates Bearer tokens and injects an
/// [`AuthenticatedSession`] into request extensions.
///
/// Requests that fail validation are short-circuited with a 401 response and
/// never reach the inner service. Successful requests are passed through with
/// the session stored in `request.extensions()`.
#[derive(Clone)]
pub struct AuthLayer {
    config: Arc<AuthConfig>,
}

impl AuthLayer {
    /// Build a layer from a shared [`AuthConfig`].
    #[must_use]
    pub fn new(config: Arc<AuthConfig>) -> Self {
        Self { config }
    }
}

impl<S> Layer<S> for AuthLayer {
    type Service = AuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AuthService {
            inner,
            config: self.config.clone(),
        }
    }
}

/// Middleware service produced by [`AuthLayer`].
#[derive(Clone)]
pub struct AuthService<S> {
    inner: S,
    config: Arc<AuthConfig>,
}

impl<S, B> Service<Request<B>> for AuthService<S>
where
    S: Service<Request<B>, Response = Response<Body>>,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    B: Send + 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<B>) -> Self::Future {
        match authenticate(&req, &self.config) {
            Ok(session) => {
                req.extensions_mut().insert(session);
                Box::pin(self.inner.call(req))
            }
            Err(response) => Box::pin(std::future::ready(Ok(*response))),
        }
    }
}

/// Axum extractor that reads the [`AuthenticatedSession`] injected by
/// [`AuthLayer`]. Returns 401 when the layer did not run (or auth failed).
pub struct AuthExtractor(pub AuthenticatedSession);

#[async_trait]
impl<S> FromRequestParts<S> for AuthExtractor
where
    S: Send + Sync,
{
    type Rejection = (StatusCode, Json<serde_json::Value>);

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<AuthenticatedSession>()
            .cloned()
            .map(AuthExtractor)
            .ok_or_else(unauthorized_rejection)
    }
}

/// Validate the request's Bearer token, returning the session or a 401 response.
fn authenticate<B>(
    req: &Request<B>,
    config: &AuthConfig,
) -> Result<AuthenticatedSession, Box<Response<Body>>> {
    let Some(header) = req.headers().get(header::AUTHORIZATION) else {
        return Err(unauthorized("missing_token"));
    };
    let header = match header.to_str() {
        Ok(value) => value,
        Err(_) => return Err(unauthorized("invalid_token_format")),
    };
    let Some(token) = header
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(unauthorized("invalid_token_format"));
    };

    match validate_access_token(token, config) {
        Ok(session_id) => Ok(AuthenticatedSession { session_id }),
        Err(e) => Err(unauthorized(reason_for(&e))),
    }
}

/// Map an [`AuthError`] to a stable, non-leaking failure category.
fn reason_for(e: &AuthError) -> &'static str {
    match e {
        AuthError::MissingToken => "missing_token",
        AuthError::InvalidTokenFormat => "invalid_token_format",
        AuthError::InvalidSignature => "invalid_signature",
        AuthError::TokenExpired { .. } => "token_expired",
        AuthError::SessionIdMismatch => "session_id_mismatch",
        _ => "invalid_token",
    }
}

/// Build a 401 response with a consistent JSON body and `WWW-Authenticate`.
fn unauthorized(reason: &str) -> Box<Response<Body>> {
    let body = Json(serde_json::json!({ "error": "unauthorized", "reason": reason }));
    let mut resp = (StatusCode::UNAUTHORIZED, body).into_response();
    resp.headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    Box::new(resp)
}

/// Build the [`AuthExtractor`] rejection used when no session is present.
fn unauthorized_rejection() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized", "reason": "missing_token" })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::mint_access_token;

    fn test_config() -> Arc<AuthConfig> {
        Arc::new(AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap())
    }

    fn authorized_request(token: &str) -> Request<axum::body::Body> {
        Request::builder()
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    }

    #[test]
    fn valid_token_produces_session() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let req = authorized_request(access.as_str());
        let session = authenticate(&req, &config).unwrap();
        assert_eq!(session.session_id, sid);
    }

    #[test]
    fn missing_authorization_header() {
        let config = test_config();
        let req = Request::builder().body(axum::body::Body::empty()).unwrap();
        let resp = authenticate(&req, &config).unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn wrong_scheme_is_invalid_format() {
        let config = test_config();
        let req = Request::builder()
            .header(header::AUTHORIZATION, "Basic abc123")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = authenticate(&req, &config).unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn malformed_bearer_header() {
        let config = test_config();
        let req = Request::builder()
            .header(header::AUTHORIZATION, "Bearer")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = authenticate(&req, &config).unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn invalid_signature_rejected() {
        let config = test_config();
        let sid = SessionId::new();
        let mut access = mint_access_token(&sid, &config).unwrap().into_string();
        let last = access.pop().unwrap();
        access.push(if last == 'A' { 'B' } else { 'A' });
        let req = authorized_request(&access);
        let resp = authenticate(&req, &config).unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}
