//! Voice Agent Gateway — conversational mode layer over the live pipeline.
//!
//! This crate implements the Phase 21 "Voice Agent / Conversational Mode"
//! feature as a thin layer on top of the existing live-transcription pipeline.
//! A conversation wraps exactly one underlying live session and adds:
//! wake-phrase-gated listening, a three-state conversation machine, dual
//! client/admin transcript delivery, barge-in detection with TTS cancellation,
//! turn-taking (reusing the live `turn_end` signal), and end-of-thought
//! prediction.
//!
//! The [`routes`] module exposes the HTTP/WebSocket API (`POST /v1/conversations`,
//! the client/admin streams, and the stop/refresh endpoints); the [`bridge`]
//! module drives one conversation's live-gateway relay. No agent reasoning,
//! LLM orchestration, or TTS synthesis lives here — the admin's own server is
//! reached only via the admin-facing WebSocket.

pub mod barge_in;
pub mod bridge;
pub mod config;
pub mod dual;
pub mod end_of_thought;
pub mod events;
pub mod routes;
pub mod state;
pub mod wake;

pub use config::VoiceAgentConfig;
pub use routes::{AppState, build_state, create_router};
