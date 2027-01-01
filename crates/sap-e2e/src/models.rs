//! Fake model engines served by the real ONNX service HTTP handlers.

use std::sync::Arc;

use async_trait::async_trait;
use axum::routing::{get, post};
use onnx_diarization::handler as diarization;
use onnx_parakeet::handler as parakeet;
use onnx_whisper::handler as whisper;
use tokio::task::JoinHandle;

use crate::fixture::Voice;

struct DetectedSegment {
    start_seconds: f64,
    end_seconds: f64,
    voice: Voice,
}

/// Bound URLs and background server tasks for the fake model services.
pub(crate) struct FakeServers {
    pub(crate) whisper_url: String,
    pub(crate) parakeet_url: String,
    pub(crate) diarization_url: String,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for FakeServers {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Starts real ONNX service handlers backed by deterministic fake engines.
pub(crate) async fn start_fake_servers() -> Result<FakeServers, String> {
    let whisper_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind fake whisper listener: {error}"))?;
    let whisper_address = whisper_listener
        .local_addr()
        .map_err(|error| error.to_string())?;
    let whisper_app = axum::Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/asr", post(whisper::transcribe))
        .with_state(whisper::AppState {
            engine: Arc::new(FakeWhisperEngine),
        });

    let parakeet_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind fake parakeet listener: {error}"))?;
    let parakeet_address = parakeet_listener
        .local_addr()
        .map_err(|error| error.to_string())?;
    let parakeet_app = axum::Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/asr", post(parakeet::transcribe))
        .with_state(parakeet::AppState {
            engine: Arc::new(FakeParakeetEngine),
        });

    let diarization_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind fake diarization listener: {error}"))?;
    let diarization_address = diarization_listener
        .local_addr()
        .map_err(|error| error.to_string())?;
    let diarization_app = diarization::router(
        diarization::AppState {
            diarizer: Arc::new(FakeDiarizer),
            embedder: Arc::new(FakeEmbedder),
        },
        None,
    );

    let tasks = vec![
        tokio::spawn(async move {
            let _ = axum::serve(whisper_listener, whisper_app).await;
        }),
        tokio::spawn(async move {
            let _ = axum::serve(parakeet_listener, parakeet_app).await;
        }),
        tokio::spawn(async move {
            let _ = axum::serve(diarization_listener, diarization_app).await;
        }),
    ];

    Ok(FakeServers {
        whisper_url: format!("http://{whisper_address}"),
        parakeet_url: format!("http://{parakeet_address}"),
        diarization_url: format!("http://{diarization_address}"),
        tasks,
    })
}

struct FakeWhisperEngine;

#[async_trait]
impl whisper::AsrEngine for FakeWhisperEngine {
    async fn recognize(
        &self,
        samples: &[f32],
        sample_rate: i32,
        language: &str,
    ) -> Result<whisper::AsrResult, String> {
        let tokens = fake_tokens(samples, sample_rate)?;
        Ok(whisper::AsrResult {
            text: tokens
                .iter()
                .map(|token| token.text.as_str())
                .collect::<String>()
                .trim()
                .to_owned(),
            tokens,
            language: normalized_language(language),
        })
    }
}

struct FakeParakeetEngine;

#[async_trait]
impl parakeet::AsrEngine for FakeParakeetEngine {
    async fn recognize(
        &self,
        samples: &[f32],
        sample_rate: i32,
        language: &str,
    ) -> Result<parakeet::AsrResult, String> {
        let tokens = fake_tokens(samples, sample_rate)?
            .into_iter()
            .map(|token| parakeet::TokenInfo {
                text: token.text,
                confidence: token.confidence,
                start: token.start,
                end: token.end,
            })
            .collect::<Vec<_>>();
        Ok(parakeet::AsrResult {
            text: tokens
                .iter()
                .map(|token| token.text.as_str())
                .collect::<String>()
                .trim()
                .to_owned(),
            tokens,
            language: normalized_language(language),
        })
    }
}

fn normalized_language(language: &str) -> String {
    let trimmed = language.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        "en".into()
    } else {
        trimmed.to_owned()
    }
}

fn fake_tokens(samples: &[f32], sample_rate: i32) -> Result<Vec<whisper::TokenInfo>, String> {
    let rate = u32::try_from(sample_rate).map_err(|_| "invalid sample rate".to_owned())?;
    let mut tokens = Vec::new();
    for segment in detect_speech_segments(samples, rate) {
        let mut cursor = segment.start_seconds;
        let end = segment.end_seconds;
        while cursor + 0.001 < end {
            let next = (cursor + 1.5).min(end);
            tokens.push(whisper::TokenInfo {
                text: format!(" {}", segment.voice.word()),
                confidence: 0.99,
                start: cursor,
                end: next,
            });
            cursor = next;
        }
    }
    Ok(tokens)
}

struct FakeDiarizer;

#[async_trait]
impl diarization::Diarizer for FakeDiarizer {
    async fn diarize(
        &self,
        samples: Vec<f32>,
        sample_rate: u32,
        _min_speakers: Option<u32>,
        _max_speakers: Option<u32>,
    ) -> Result<Vec<diarization::DiarizationTurn>, String> {
        Ok(detect_speech_segments(&samples, sample_rate)
            .into_iter()
            .map(|segment| diarization::DiarizationTurn {
                start: segment.start_seconds,
                end: segment.end_seconds,
                speaker: segment.voice.speaker_id().to_owned(),
            })
            .collect())
    }
}

struct FakeEmbedder;

#[async_trait]
impl diarization::SpeakerEmbedder for FakeEmbedder {
    async fn embed(&self, samples: &[f32], sample_rate: u32) -> Result<Vec<f32>, String> {
        let segments = detect_speech_segments(samples, sample_rate);
        let mut a_seconds = 0.0_f64;
        let mut b_seconds = 0.0_f64;
        for segment in segments {
            let seconds = segment.end_seconds - segment.start_seconds;
            match segment.voice {
                Voice::A => a_seconds += seconds,
                Voice::B => b_seconds += seconds,
            }
        }
        if a_seconds == 0.0 && b_seconds == 0.0 {
            return Ok(vec![0.0, 0.0]);
        }
        let voice = if a_seconds >= b_seconds {
            Voice::A
        } else {
            Voice::B
        };
        Ok(voice.embedding().to_vec())
    }
}

fn detect_speech_segments(samples: &[f32], sample_rate: u32) -> Vec<DetectedSegment> {
    let block = usize::try_from(sample_rate / 50).unwrap_or(320).max(1);
    let mut segments = Vec::new();
    let mut active_start: Option<usize> = None;
    for (block_index, chunk) in samples.chunks(block).enumerate() {
        let active = chunk.iter().any(|sample| sample.abs() > 0.05);
        let sample_index = block_index * block;
        if active {
            if active_start.is_none() {
                active_start = Some(sample_index);
            }
        } else if let Some(start) = active_start.take() {
            segments.push(segment_from_samples(
                samples,
                start,
                sample_index,
                sample_rate,
            ));
        }
    }
    if let Some(start) = active_start {
        segments.push(segment_from_samples(
            samples,
            start,
            samples.len(),
            sample_rate,
        ));
    }
    segments
}

fn segment_from_samples(
    samples: &[f32],
    start: usize,
    end: usize,
    sample_rate: u32,
) -> DetectedSegment {
    let active: Vec<f32> = samples[start..end]
        .iter()
        .copied()
        .filter(|sample| sample.abs() > 0.05)
        .collect();
    let crossings = active
        .windows(2)
        .filter(|pair| (pair[0] >= 0.0) != (pair[1] >= 0.0))
        .count();
    let seconds = active.len() as f32 / sample_rate as f32;
    let frequency = if seconds > 0.0 {
        crossings as f32 / (2.0 * seconds)
    } else {
        0.0
    };
    let voice = if frequency >= (crate::fixture::VOICE_A_HZ + crate::fixture::VOICE_B_HZ) / 2.0 {
        Voice::B
    } else {
        Voice::A
    };
    DetectedSegment {
        start_seconds: start as f64 / f64::from(sample_rate),
        end_seconds: end as f64 / f64::from(sample_rate),
        voice,
    }
}
