//! Library for the `asr-live-fallback` streaming ASR service.
//!
//! The crate uses a small amount of `unsafe` to mark sherpa-onnx stream objects
//! as `Send`. The underlying C API is thread-safe for the way we use it (one
//! recognizer + one stream per connection, decoded only from the connection's
//! own task), so sending the pair across tokio worker threads is sound.
#![allow(unsafe_code)]

pub mod handler;
