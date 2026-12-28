//! Unified speech platform server roles and API.

#![recursion_limit = "256"]

pub mod admin;
pub mod agent;
pub mod api;
pub mod audit;
pub mod auth;
pub mod backends;
pub mod cluster;
pub mod compliance;
pub mod config;
pub mod conversations;
pub mod correction;
pub mod grants;
pub mod idempotency;
pub mod lid;
pub mod model_lifecycle;
pub mod model_pipeline;
pub mod models;
pub mod openapi;
pub mod quotas;
pub mod recording_stream;
pub mod recordings;
pub mod reembedding;
pub mod retention;
pub mod rolling;
pub mod session;
pub mod shutdown;
pub mod snippets;
pub mod speaker_sources;
pub mod tts;
pub mod upload;
pub mod wake;
pub mod webhooks;
pub mod worker;
