//! Repeatable live streaming latency benchmark.

use std::collections::BTreeMap;
use std::path::Path;

use sap_processing::{
    LiveModelRouter, StreamingLatencyReport, StreamingModelConfig, decode_pcm16k,
    measure_streaming_latency,
};

/// Inputs for one live latency benchmark run.
#[derive(Debug, Clone)]
pub struct LiveBenchmark {
    /// WAV audio file fed to the streaming model.
    pub audio: std::path::PathBuf,
    /// Streaming model WebSocket URL.
    pub url: String,
    /// Optional language hint sent to the model.
    pub language: Option<String>,
    /// Audio chunk duration in milliseconds.
    pub chunk_ms: u64,
    /// Whether to pace chunks at real time.
    pub realtime: bool,
    /// Optional bearer token for the model service.
    pub token: Option<String>,
}

/// Runs the streaming model over the audio and returns measured latency.
///
/// # Errors
///
/// Returns an error if the audio cannot be read/decoded or the model fails.
pub async fn run_live_benchmark(
    benchmark: &LiveBenchmark,
) -> Result<StreamingLatencyReport, String> {
    let bytes = std::fs::read(&benchmark.audio).map_err(|error| error.to_string())?;
    let pcm = decode_pcm16k(&bytes, "audio/wav")
        .await
        .map_err(|error| error.to_string())?;
    let router = LiveModelRouter::new(StreamingModelConfig {
        fallback_url: Some(benchmark.url.clone()),
        fast_languages: BTreeMap::new(),
    })
    .with_token(benchmark.token.clone());
    measure_streaming_latency(
        &router,
        benchmark.language.as_deref(),
        &pcm,
        benchmark.chunk_ms,
        benchmark.realtime,
    )
    .await
    .map_err(|error| error.to_string())
}

/// Validates the input path exists before starting a benchmark.
///
/// # Errors
///
/// Returns an error when the audio path does not exist.
pub fn validate_audio_path(path: &Path) -> Result<(), String> {
    if path.is_file() {
        Ok(())
    } else {
        Err(format!("audio file not found: {}", path.display()))
    }
}
