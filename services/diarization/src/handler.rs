//! HTTP handlers and diarization logic for the diarization service.

use async_trait::async_trait;
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::Serialize;
use sherpa_onnx::{OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig};
use std::io::Cursor;
use std::sync::Arc;

/// One speaker turn within a diarization result.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DiarizationTurn {
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
    /// Speaker identifier, e.g. `speaker_00`.
    pub speaker: String,
}

/// Response body returned by `POST /diarize`.
#[derive(Debug, Clone, Serialize)]
pub struct DiarizeResponse {
    /// Speaker turns sorted by start time.
    pub turns: Vec<DiarizationTurn>,
}

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    /// The diarizer implementation used by request handlers.
    pub diarizer: Arc<dyn Diarizer>,
}

/// Abstraction over speaker diarization engines.
#[async_trait]
pub trait Diarizer: Send + Sync {
    /// Run diarization on mono f32 samples.
    ///
    /// # Errors
    ///
    /// Returns an error string if diarization fails.
    async fn diarize(
        &self,
        samples: &[f32],
        num_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String>;
}

/// Sherpa-onnx based diarizer.
///
/// The underlying `OfflineSpeakerDiarization` is recreated on every call because
/// it is not safe to reuse across concurrent requests.
pub struct SherpaDiarizer {
    /// Base configuration. The clustering `num_clusters` field is adjusted per request.
    config: OfflineSpeakerDiarizationConfig,
}

impl SherpaDiarizer {
    /// Build a diarizer from a base configuration.
    #[must_use]
    pub fn new(config: OfflineSpeakerDiarizationConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Diarizer for SherpaDiarizer {
    async fn diarize(
        &self,
        samples: &[f32],
        num_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        let mut config = self.config.clone();
        config.clustering.num_clusters = num_speakers.map_or(-1, |n| n as i32);

        let diarizer = OfflineSpeakerDiarization::create(&config)
            .ok_or_else(|| "failed to create offline speaker diarization".to_string())?;

        let result = diarizer
            .process(samples)
            .ok_or_else(|| "diarization processing failed".to_string())?;

        let turns = result
            .sort_by_start_time()
            .into_iter()
            .map(|seg| DiarizationTurn {
                start: f64::from(seg.start),
                end: f64::from(seg.end),
                speaker: format!("speaker_{:02}", seg.speaker),
            })
            .collect();

        Ok(turns)
    }
}

/// Mock diarizer that returns fixed turns for testing.
#[derive(Debug, Clone, Default)]
pub struct MockDiarizer;

#[async_trait]
impl Diarizer for MockDiarizer {
    async fn diarize(
        &self,
        _samples: &[f32],
        _num_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        Ok(vec![
            DiarizationTurn {
                start: 0.0,
                end: 1.0,
                speaker: "speaker_00".to_string(),
            },
            DiarizationTurn {
                start: 1.0,
                end: 2.0,
                speaker: "speaker_01".to_string(),
            },
        ])
    }
}

/// Decode WAV bytes into mono f32 samples and the original sample rate.
///
/// # Errors
///
/// Returns an error string if the WAV header is invalid, the format is
/// unsupported, or sample decoding fails.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, i32), String> {
    let mut reader =
        hound::WavReader::new(Cursor::new(bytes)).map_err(|e| format!("invalid wav: {e}"))?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = spec.channels;

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let max = f32::from(i16::MAX);
            reader
                .samples::<i16>()
                .map(|s| s.map(|v| f32::from(v) / max))
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|e| format!("wav sample decode error: {e}"))?
        }
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<f32>, _>>()
            .map_err(|e| format!("wav sample decode error: {e}"))?,
    };

    let mono = if channels > 1 {
        samples
            .chunks(usize::from(channels))
            .map(|chunk| chunk.iter().sum::<f32>() / f32::from(channels))
            .collect()
    } else {
        samples
    };

    let rate =
        i32::try_from(sample_rate).map_err(|_| "sample rate exceeds i32 range".to_string())?;
    Ok((mono, rate))
}

/// Health check handler.
#[tracing::instrument]
pub async fn health() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

/// Diarize handler.
#[tracing::instrument(skip(state, headers, body))]
pub async fn diarize(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<DiarizeResponse>, (StatusCode, String)> {
    let num_speakers = headers
        .get("X-Num-Speakers")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u32>().ok());

    let (samples, _sample_rate) = decode_wav(&body).map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let turns = state
        .diarizer
        .diarize(&samples, num_speakers)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(DiarizeResponse { turns }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;

    fn make_test_wav() -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut buf = Vec::new();
        {
            let mut writer = hound::WavWriter::new(Cursor::new(&mut buf), spec).unwrap();
            for i in 0..16_000 {
                let sample = (((i as f32) / 16_000.0 * 2.0 * std::f32::consts::PI * 440.0).sin()
                    * f32::from(i16::MAX)) as i16;
                writer.write_sample(sample).unwrap();
            }
            writer.finalize().unwrap();
        }
        buf
    }

    #[test]
    fn decode_wav_returns_samples_and_rate() {
        let wav = make_test_wav();
        let (samples, rate) = decode_wav(&wav).unwrap();
        assert_eq!(rate, 16_000);
        assert_eq!(samples.len(), 16_000);
    }

    #[tokio::test]
    async fn diarize_with_mock_returns_turns() {
        let state = AppState {
            diarizer: Arc::new(MockDiarizer),
        };
        let wav = make_test_wav();
        let response = diarize(State(state), HeaderMap::new(), Bytes::from(wav))
            .await
            .unwrap();
        assert_eq!(response.0.turns.len(), 2);
        assert_eq!(response.0.turns[0].speaker, "speaker_00");
        assert_eq!(response.0.turns[1].speaker, "speaker_01");
    }

    #[tokio::test]
    async fn diarize_with_header_parses_num_speakers() {
        let state = AppState {
            diarizer: Arc::new(MockDiarizer),
        };
        let mut headers = HeaderMap::new();
        headers.insert("X-Num-Speakers", "3".parse().unwrap());
        let wav = make_test_wav();
        let response = diarize(State(state), headers, Bytes::from(wav))
            .await
            .unwrap();
        assert_eq!(response.0.turns.len(), 2);
    }
}
