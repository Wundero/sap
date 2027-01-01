//! Shared Rust GPU speech worker: child process protocol, crash supervisor, and
//! `transcribe-cpp` backend adapter.

pub mod child;
pub mod engine;
pub mod factory;
pub mod protocol;
pub mod supervisor;
pub mod transcriber;

pub use child::{Engine, run_child_loop};
#[cfg(feature = "engine")]
pub use engine::TranscribeCppEngine;
pub use factory::{GpuBackendFactory, GpuFactoryConfig};
pub use protocol::{
    ChildRequest, ChildResponse, Clip, ClipPolicy, ClipResult, LoadedModel, ModelSpec,
    PROTOCOL_VERSION,
};
pub use supervisor::{
    ChildCommand, GpuError, GpuHealthSnapshot, GpuSupervisor, IsolationMode, ModelHealth,
    SupervisorConfig,
};
pub use transcriber::GpuTranscriber;
