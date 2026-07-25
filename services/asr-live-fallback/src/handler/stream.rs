//! Trait object representing an active streaming recognition session.

use std::any::Any;

use sherpa_onnx::{OnlineRecognizer, OnlineStream};

/// Trait object representing an active streaming recognition session.
pub trait LiveStream: Send + Any {
    /// Return as `&dyn Any` for downcasting to concrete stream types.
    fn as_any(&self) -> &dyn Any;
    /// Return as `&mut dyn Any` for downcasting to concrete stream types.
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Concrete sherpa-onnx stream owned by a [`SherpaLiveEngine`](super::engine::SherpaLiveEngine).
pub struct SherpaLiveStream {
    /// The online stream must be dropped before the recognizer that owns it.
    pub(crate) stream: OnlineStream,
    /// Recognizer that created `stream`.
    pub(crate) recognizer: OnlineRecognizer,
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
}

/// Mock stream for tests.
pub struct MockLiveStream;

impl LiveStream for MockLiveStream {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
