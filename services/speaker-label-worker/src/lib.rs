//! Speaker-label worker library.
//!
//! Consumes `q:speaker-label` messages and routes across five paths:
//! passthrough, count-only, in-cluster, external-API, and external-Postgres.
//! Also hosts the `q:enrollment-update` consumer for the self-updating
//! enrollment loop.

pub mod embedding;
pub mod external_api;
pub mod external_postgres;
pub mod handler;
pub mod in_cluster;
pub mod label;
pub mod name_replace;
