//! HMAC access/refresh token minting, validation, and axum auth middleware.
//!
//! Access tokens are stateless HMAC-SHA256 tokens (`sap_at_v1.…`); refresh
//! tokens are opaque random strings (`sap_rt_v1.…`) persisted in Redis. The
//! [`middleware`] module provides a [`tower::Layer`] + extractor pair for
//! protecting HTTP endpoints with `Authorization: Bearer …`.

pub mod config;
pub mod error;
pub mod middleware;
pub mod token;
pub mod ws_auth;
