//! Corpus validation, word-error scoring, and ASR pipeline evaluation.

pub mod capture;
pub mod checks;
pub mod cli;
pub mod clinical;
pub mod e2e;
pub mod fetch;
pub mod gate;
pub mod keyterms;
pub mod live;
pub mod manifest;
pub mod merge_ceiling;
pub mod metrics;
pub mod normalize;
pub mod report;
pub mod review;
pub mod runner;
pub mod score;
pub mod stats;

pub use manifest::Corpus;
