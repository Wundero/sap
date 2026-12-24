//! Streaming acoustic wake-word detection backends.

#[cfg(feature = "sherpa")]
mod sherpa;

#[cfg(feature = "sherpa")]
pub use sherpa::SherpaWakeBackend;

/// Creates streaming wake-word sessions for a phrase list.
pub trait AcousticWakeBackend: Send + Sync {
    /// Starts a detector configured for `phrases`.
    fn start(&self, phrases: &[String]) -> Result<Box<dyn AcousticWakeSession>, String>;
}

/// A streaming acoustic wake-word session.
pub trait AcousticWakeSession: Send {
    /// Feeds mono 16 kHz PCM samples and returns a matched phrase, if any.
    fn accept(&mut self, pcm: &[i16]) -> Result<Option<String>, String>;
}
