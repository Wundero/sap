//! Shared speech processing operations used by live and asynchronous callers.

mod speaker_match;

pub use speaker_match::{
    DEFAULT_MATCH_THRESHOLD, SpeakerCandidate, cosine_similarity, match_speakers,
};

use std::io::Cursor;

use async_trait::async_trait;
use sap_domain::{Speaker, Transcript, TranscriptStatus, Utterance, Word};
use serde::{Deserialize, Serialize};

/// Caller-selected processing options.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TranscribePolicy {
    /// Requested or expected language code.
    pub language: Option<String>,
    /// Optional lower bound on distinct speakers.
    pub min_speakers: Option<u32>,
    /// Optional upper bound on distinct speakers.
    pub max_speakers: Option<u32>,
    /// Session stream identifier for session-derived work.
    pub stream_id: Option<u16>,
    /// Session channel identifier for session-derived work.
    pub channel_index: Option<u16>,
    /// Optional restriction to these caller-owned speaker identities.
    #[serde(default)]
    pub speaker_ids: Vec<String>,
}

/// Audio input for a processing operation.
#[derive(Clone, Copy)]
pub struct AudioInput<'a> {
    /// Encoded audio bytes.
    pub bytes: &'a [u8],
    /// Media type of the encoded bytes.
    pub media_type: &'a str,
}

/// A speech recognition implementation.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Transcriber: Send + Sync {
    /// Produces a final transcript for the supplied audio.
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError>;
}

/// A transcription failure that a worker may retry.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TranscribeError(pub String);

impl TranscribeError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// One speaker turn produced by diarization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiarizationTurn {
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Speaker identifier within this recording.
    pub speaker: String,
}

/// A speaker diarization implementation.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Diarizer: Send + Sync {
    /// Returns speaker turns for the supplied audio.
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError>;
}

/// HTTP client for the existing sherpa-onnx diarization service.
pub struct HttpDiarizer {
    client: reqwest::Client,
    base_url: String,
}

impl HttpDiarizer {
    /// Creates a client targeting `/diarize`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct DiarizeResponse {
    turns: Vec<DiarizeTurnResponse>,
}

#[derive(Deserialize)]
struct DiarizeTurnResponse {
    start: f64,
    end: f64,
    speaker: String,
}

#[async_trait]
impl Diarizer for HttpDiarizer {
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
        let mut request = self
            .client
            .post(format!("{}/diarize", self.base_url))
            .body(audio.bytes.to_vec());
        if let Some(min) = policy.min_speakers {
            request = request.header("X-Min-Speakers", min.to_string());
        }
        if let Some(max) = policy.max_speakers {
            request = request.header("X-Max-Speakers", max.to_string());
        }
        let response = request.send().await.map_err(|error| {
            TranscribeError::new(format!("diarization request failed: {error}"))
        })?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "diarization service returned {}",
                response.status()
            )));
        }
        let parsed: DiarizeResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid diarization response: {error}"))
        })?;
        Ok(parsed
            .turns
            .into_iter()
            .map(|turn| DiarizationTurn {
                start_ms: seconds_to_ms(turn.start),
                end_ms: seconds_to_ms(turn.end),
                speaker: turn.speaker,
            })
            .collect())
    }
}

/// Transcription followed by optional diarization and speaker assignment.
pub struct ProcessingPipeline {
    transcriber: Box<dyn Transcriber>,
    diarizer: Option<Box<dyn Diarizer>>,
}

impl ProcessingPipeline {
    /// Creates a pipeline with an optional diarization stage.
    #[must_use]
    pub fn new(transcriber: Box<dyn Transcriber>, diarizer: Option<Box<dyn Diarizer>>) -> Self {
        Self {
            transcriber,
            diarizer,
        }
    }
}

#[async_trait]
impl Transcriber for ProcessingPipeline {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let mut transcript = self.transcriber.transcribe(audio, policy).await?;
        if let Some(diarizer) = &self.diarizer {
            let turns = diarizer
                .diarize(
                    AudioInput {
                        bytes: audio.bytes,
                        media_type: audio.media_type,
                    },
                    policy,
                )
                .await?;
            assign_speakers(&mut transcript.utterances, &turns);
        }
        Ok(transcript)
    }
}

fn assign_speakers(utterances: &mut Vec<Utterance>, turns: &[DiarizationTurn]) {
    if turns.is_empty() {
        return;
    }
    let mut result = Vec::new();
    for mut utterance in utterances.drain(..) {
        if utterance.words.is_empty() {
            if let Some(speaker) = best_speaker(utterance.start_ms, utterance.end_ms, turns) {
                utterance.speaker = Some(Speaker {
                    id: speaker,
                    external_id: None,
                    name: None,
                });
            }
            result.push(utterance);
            continue;
        }
        let mut groups: Vec<(Option<String>, Vec<Word>)> = Vec::new();
        for word in std::mem::take(&mut utterance.words) {
            let speaker = best_speaker(word.start_ms, word.end_ms, turns);
            match groups.last_mut() {
                Some((current, words)) if current == &speaker => words.push(word),
                _ => groups.push((speaker, vec![word])),
            }
        }
        if groups.len() == 1 {
            utterance.speaker = groups.pop().and_then(|(speaker, _)| {
                speaker.map(|id| Speaker {
                    id,
                    external_id: None,
                    name: None,
                })
            });
            result.push(utterance);
            continue;
        }
        for (speaker, words) in groups {
            let start_ms = words
                .first()
                .map_or(utterance.start_ms, |word| word.start_ms);
            let end_ms = words.last().map_or(utterance.end_ms, |word| word.end_ms);
            let text = words.iter().map(|word| word.text.as_str()).collect();
            result.push(Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms,
                end_ms,
                text,
                speaker: speaker.map(|id| Speaker {
                    id,
                    external_id: None,
                    name: None,
                }),
                words,
            });
        }
    }
    *utterances = result;
}

fn best_speaker(start_ms: u64, end_ms: u64, turns: &[DiarizationTurn]) -> Option<String> {
    let mut best: Option<(u64, &str)> = None;
    for turn in turns {
        let overlap_start = start_ms.max(turn.start_ms);
        let overlap_end = end_ms.max(start_ms).min(turn.end_ms);
        let overlap = overlap_end.saturating_sub(overlap_start);
        if overlap > 0 && best.is_none_or(|(current, _)| overlap > current) {
            best = Some((overlap, turn.speaker.as_str()));
        }
    }
    if best.is_none()
        && end_ms <= start_ms
        && let Some(turn) = turns
            .iter()
            .find(|turn| turn.start_ms <= start_ms && start_ms < turn.end_ms)
    {
        return Some(turn.speaker.clone());
    }
    best.map(|(_, speaker)| speaker.to_owned())
}

/// Computes a fixed-dimension speaker embedding from audio.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Embedder: Send + Sync {
    /// Returns the embedding for the supplied audio.
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError>;
}

/// HTTP client for a speaker embedding service exposing `POST /embed`.
pub struct HttpEmbedder {
    client: reqwest::Client,
    base_url: String,
}

impl HttpEmbedder {
    /// Creates a client targeting `/embed`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct EmbedResponse {
    embedding: Vec<f32>,
}

#[async_trait]
impl Embedder for HttpEmbedder {
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        let response = self
            .client
            .post(format!("{}/embed", self.base_url))
            .header("Content-Type", audio.media_type)
            .body(audio.bytes.to_vec())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("embedding request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "embedding service returned {}",
                response.status()
            )));
        }
        let parsed: EmbedResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid embedding response: {error}"))
        })?;
        Ok(parsed.embedding)
    }
}

/// Decodes encoded audio to mono 16 kHz WAV bytes using `ffmpeg`.
pub async fn decode_to_wav(bytes: &[u8], _media_type: &str) -> Result<Vec<u8>, TranscribeError> {
    run_ffmpeg(bytes, "wav").await
}

/// Decodes encoded audio and returns its duration in milliseconds.
pub async fn audio_duration_ms(bytes: &[u8], _media_type: &str) -> Result<u64, TranscribeError> {
    let pcm = run_ffmpeg(bytes, "s16le").await?;
    // Mono 16 kHz signed 16-bit PCM: two bytes per sample.
    let samples = u64::try_from(pcm.len() / 2).unwrap_or(0);
    Ok(samples * 1000 / 16_000)
}

async fn run_ffmpeg(bytes: &[u8], format: &str) -> Result<Vec<u8>, TranscribeError> {
    use std::process::Stdio;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-f",
            format,
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| TranscribeError::new(format!("cannot start ffmpeg: {error}")))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input = bytes.to_vec();
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&input).await;
        let _ = stdin.shutdown().await;
    });
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = tokio::spawn(async move {
        let mut output = Vec::new();
        let _ = stdout.read_to_end(&mut output).await;
        output
    });
    let mut stderr = child.stderr.take().expect("piped stderr");
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    let _ = writer.await;
    let output = reader.await.unwrap_or_default();
    let errors = errors.await.unwrap_or_default();
    let status = child
        .wait()
        .await
        .map_err(|error| TranscribeError::new(format!("ffmpeg wait failed: {error}")))?;
    if !status.success() {
        return Err(TranscribeError::new(format!(
            "ffmpeg decode failed: {}",
            errors.trim()
        )));
    }
    if output.is_empty() {
        return Err(TranscribeError::new("ffmpeg produced no audio"));
    }
    Ok(output)
}

/// Decodes encoded audio to mono 16 kHz signed 16-bit PCM samples.
pub async fn decode_pcm16k(bytes: &[u8], _media_type: &str) -> Result<Vec<i16>, TranscribeError> {
    let pcm = run_ffmpeg(bytes, "s16le").await?;
    Ok(pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect())
}

/// Encodes mono 16 kHz signed 16-bit PCM samples as WAV bytes.
pub fn pcm16k_to_wav(samples: &[i16]) -> Result<Vec<u8>, TranscribeError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut bytes = Vec::new();
    let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), spec)
        .map_err(|error| TranscribeError::new(format!("cannot encode wav: {error}")))?;
    for sample in samples {
        writer
            .write_sample(*sample)
            .map_err(|error| TranscribeError::new(format!("cannot encode wav: {error}")))?;
    }
    writer
        .finalize()
        .map_err(|error| TranscribeError::new(format!("cannot encode wav: {error}")))?;
    Ok(bytes)
}

/// Client for the existing sherpa-onnx secondary ASR HTTP service.
pub struct SecondaryHttpTranscriber {
    client: reqwest::Client,
    base_url: String,
}

impl SecondaryHttpTranscriber {
    /// Creates a client targeting the service's `/asr` endpoint.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct Response {
    text: String,
    #[serde(default)]
    tokens: Vec<Token>,
    #[serde(default)]
    language: String,
}

#[derive(Deserialize)]
struct Token {
    #[serde(default)]
    text: String,
    #[serde(default)]
    confidence: f64,
    #[serde(default)]
    start: f64,
    #[serde(default)]
    end: f64,
}

#[async_trait]
impl Transcriber for SecondaryHttpTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let response = self
            .client
            .post(format!("{}/asr", self.base_url))
            .header("X-Language", policy.language.as_deref().unwrap_or("auto"))
            .body(audio.bytes.to_vec())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("ASR request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "ASR service returned {}",
                response.status()
            )));
        }
        let parsed: Response = response
            .json()
            .await
            .map_err(|error| TranscribeError::new(format!("invalid ASR response: {error}")))?;

        let words: Vec<Word> = parsed
            .tokens
            .iter()
            .map(|token| Word {
                start_ms: seconds_to_ms(token.start),
                end_ms: seconds_to_ms(token.end),
                text: token.text.clone(),
                confidence: Some(token.confidence as f32),
            })
            .collect();
        let end_ms = wav_duration_ms(audio.bytes)
            .or_else(|| words.iter().map(|word| word.end_ms).max())
            .unwrap_or(0);
        let language = (!parsed.language.is_empty()).then_some(parsed.language);
        Ok(Transcript {
            status: TranscriptStatus::Final,
            language,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms,
                text: parsed.text,
                speaker: None,
                words,
            }],
        })
    }
}

fn seconds_to_ms(seconds: f64) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 1000.0).round() as u64
}

fn wav_duration_ms(bytes: &[u8]) -> Option<u64> {
    let reader = hound::WavReader::new(Cursor::new(bytes)).ok()?;
    let spec = reader.spec();
    let frames = u64::from(reader.duration());
    let sample_rate = u64::from(spec.sample_rate);
    if sample_rate == 0 || spec.channels == 0 {
        return None;
    }
    Some(frames * 1000 / sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn maps_secondary_response_to_final_transcript() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "en"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello world",
                "language": "en",
                "tokens": [
                    {"text": "hello", "confidence": 0.9, "start": 0.1, "end": 0.5},
                    {"text": " world", "confidence": 0.8, "start": 0.5, "end": 0.9}
                ]
            })))
            .mount(&server)
            .await;

        let transcriber = SecondaryHttpTranscriber::new(server.uri());
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    language: Some("en".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(result.status, TranscriptStatus::Final);
        assert_eq!(result.language.as_deref(), Some("en"));
        assert_eq!(result.utterances[0].text, "hello world");
        assert_eq!(result.utterances[0].end_ms, 900);
        assert_eq!(result.utterances[0].words.len(), 2);
    }

    #[tokio::test]
    async fn diarizer_assigns_speakers_by_word_overlap_and_splits_turns() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(header("X-Min-Speakers", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "turns": [
                    {"start": 0.0, "end": 0.5, "speaker": "speaker_00"},
                    {"start": 0.5, "end": 1.0, "speaker": "speaker_01"}
                ]
            })))
            .mount(&server)
            .await;
        let turns = HttpDiarizer::new(server.uri())
            .diarize(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    min_speakers: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 900,
            text: "hello world".into(),
            speaker: None,
            words: vec![
                Word {
                    start_ms: 0,
                    end_ms: 400,
                    text: "hello".into(),
                    confidence: None,
                },
                Word {
                    start_ms: 400,
                    end_ms: 900,
                    text: " world".into(),
                    confidence: None,
                },
            ],
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances.len(), 2);
        assert_eq!(utterances[0].speaker.as_ref().unwrap().id, "speaker_00");
        assert_eq!(utterances[1].speaker.as_ref().unwrap().id, "speaker_01");
        assert_eq!(utterances[1].text, " world");
    }

    #[tokio::test]
    async fn utterances_without_words_use_overlap_for_one_speaker() {
        let turns = vec![
            DiarizationTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "a".into(),
            },
            DiarizationTurn {
                start_ms: 500,
                end_ms: 1000,
                speaker: "b".into(),
            },
        ];
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 600,
            end_ms: 900,
            text: "only b".into(),
            speaker: None,
            words: Vec::new(),
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances[0].speaker.as_ref().unwrap().id, "b");
    }

    #[tokio::test]
    async fn embedding_client_posts_audio_and_parses_vector() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/embed"))
            .and(header("Content-Type", "audio/wav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "embedding": [0.1, 0.2, 0.3]
            })))
            .mount(&server)
            .await;
        let values = HttpEmbedder::new(server.uri())
            .embed(AudioInput {
                bytes: b"audio",
                media_type: "audio/wav",
            })
            .await
            .unwrap();
        assert_eq!(values, vec![0.1, 0.2, 0.3]);
    }
}
