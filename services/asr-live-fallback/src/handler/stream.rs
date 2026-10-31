//! Trait object representing an active streaming recognition session.

use std::any::Any;

use sherpa_onnx::{OnlineRecognizer, OnlineStream};

/// Trait object representing an active streaming recognition session.
pub trait LiveStream: Send + Any {
    /// Return as `&dyn Any` for downcasting to concrete stream types.
    fn as_any(&self) -> &dyn Any;
    /// Return as `&mut dyn Any` for downcasting to concrete stream types.
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// Stable identifier for this stream, used as the usage-metrics run id.
    fn run_id(&self) -> &str;
}

/// Concrete sherpa-onnx stream owned by a [`SherpaLiveEngine`](super::engine::SherpaLiveEngine).
pub struct SherpaLiveStream {
    /// The online stream must be dropped before the recognizer that owns it.
    pub(crate) stream: OnlineStream,
    /// Recognizer that created `stream`.
    pub(crate) recognizer: OnlineRecognizer,
    /// Stable per-stream identifier used as the usage-metrics run id.
    pub(crate) run_id: String,
}

// SAFETY: `OnlineRecognizer` and `OnlineStream` are opaque pointers to the
// sherpa-onnx C API. The C API is thread-safe when each stream is only
// accessed by one thread at a time, which is guaranteed here because each
// WebSocket connection owns its own stream/recognizer pair.
unsafe impl Send for SherpaLiveStream {}

impl LiveStream for SherpaLiveStream {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn run_id(&self) -> &str {
        &self.run_id
    }
}

/// Mock stream for tests.
pub struct MockLiveStream {
    run_id: String,
}

impl MockLiveStream {
    /// Build a mock stream with a fresh random run id.
    #[must_use]
    pub fn new() -> Self {
        Self {
            run_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl Default for MockLiveStream {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveStream for MockLiveStream {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn run_id(&self) -> &str {
        &self.run_id
    }
}
