//! JSON-lines protocol shared by the GPU worker parent and child process.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use base64::Engine as _;
use sap_domain::Transcript;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Protocol version exchanged during child startup.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum accepted JSON frame size (covers base64-encoded 30 second windows).
pub const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;

fn encode_bytes<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn decode_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let encoded = String::deserialize(deserializer)?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(D::Error::custom)
}

/// One model file the child should load into memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Stable model id.
    pub id: String,
    /// Immutable model version.
    pub version: String,
    /// Quantization/precision label recorded in manifests and audit logs.
    pub precision: String,
    /// Optional model architecture label.
    #[serde(default)]
    pub architecture: Option<String>,
    /// Verified local path to the GGUF or engine model file.
    pub weights_path: PathBuf,
    /// Requested compute backend (`auto`, `cpu`, `cuda`, ...).
    pub backend: String,
    /// Optional exact device selector.
    #[serde(default)]
    pub device: Option<String>,
    /// Optional configured accelerator memory requirement in MiB.
    #[serde(default)]
    pub gpu_memory_mb: Option<u64>,
}

/// One loaded model reported by the child after a load request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedModel {
    /// Stable model id.
    pub id: String,
    /// Immutable model version.
    pub version: String,
    /// Quantization/precision label.
    pub precision: String,
    /// Actual compute backend bound to the model, when known.
    #[serde(default)]
    pub backend: Option<String>,
    /// Actual compute device description, when known.
    #[serde(default)]
    pub device: Option<String>,
}

/// Transcription biasing inputs forwarded with one clip.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipPolicy {
    /// Requested or expected language.
    #[serde(default)]
    pub language: Option<String>,
    /// Languages the speaker may use when no single `language` is given.
    #[serde(default)]
    pub expected_languages: Vec<String>,
    /// Optional scene-setting prompt.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Audio-checked keyterm spellings, canonical spellings first.
    #[serde(default)]
    pub keyterms: Vec<String>,
    /// Sounds-like spellings mapped to existing keyterms by replace-enabled rules.
    #[serde(default)]
    pub sounds_like: Vec<sap_processing::KeytermSoundsLike>,
    /// Bounded untrusted draft hints.
    #[serde(default)]
    pub hints: Vec<String>,
}

impl ClipPolicy {
    /// Returns the expected language list when no single `language` hint takes precedence.
    #[must_use]
    pub fn effective_expected_languages(&self) -> Option<&[String]> {
        if self
            .language
            .as_deref()
            .is_some_and(|language| !language.trim().is_empty())
        {
            return None;
        }
        (!self.expected_languages.is_empty()).then_some(self.expected_languages.as_slice())
    }
}

/// One audio clip sent to the child.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clip {
    /// 16 kHz mono float32 little-endian PCM bytes.
    #[serde(serialize_with = "encode_bytes", deserialize_with = "decode_bytes")]
    pub audio: Vec<u8>,
    /// Biasing and language inputs for this clip.
    #[serde(default)]
    pub policy: ClipPolicy,
}

/// Per-clip transcription outcome returned by the child.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ClipResult {
    /// Successful transcription.
    Ok {
        /// Canonical transcript with text, language, segments, and words.
        transcript: Transcript,
    },
    /// Ordinary model/library error for this clip (not a child crash).
    Error {
        /// Human-readable failure message.
        message: String,
    },
}

/// Requests sent from the parent worker to the model child.
#[allow(clippy::derive_partial_eq_without_eq)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChildRequest {
    /// Load or replace models in the child.
    Load {
        /// Request correlation identifier.
        request_id: u64,
        /// Models to load.
        models: Vec<ModelSpec>,
    },
    /// Unload one model from the child to release its memory.
    Unload {
        /// Request correlation identifier.
        request_id: u64,
        /// Model id to release.
        model: String,
    },
    /// Transcribe one or more clips with a loaded model.
    Transcribe {
        /// Request correlation identifier.
        request_id: u64,
        /// Model id that must already be loaded.
        model: String,
        /// Clips to transcribe in order.
        clips: Vec<Clip>,
    },
    /// Request cooperative cancellation of an in-flight transcription.
    Cancel {
        /// Correlation identifier of the transcribe request to cancel.
        request_id: u64,
    },
    /// Liveness probe.
    Ping {
        /// Request correlation identifier.
        request_id: u64,
    },
    /// Ask the child to exit cleanly.
    Shutdown,
}

/// Responses sent from the model child to the parent worker.
#[allow(clippy::derive_partial_eq_without_eq)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChildResponse {
    /// First message written by a healthy child.
    Ready {
        /// Protocol version implemented by the child.
        protocol: u32,
    },
    /// Successful model load.
    Loaded {
        /// Request correlation identifier.
        request_id: u64,
        /// Models now loaded by the child.
        models: Vec<LoadedModel>,
    },
    /// Successful model unload.
    Unloaded {
        /// Request correlation identifier.
        request_id: u64,
        /// Model id released by the child.
        model: String,
    },
    /// Transcription response with one result per requested clip.
    Result {
        /// Request correlation identifier.
        request_id: u64,
        /// Per-clip outcomes in request order.
        clips: Vec<ClipResult>,
    },
    /// Liveness response.
    Pong {
        /// Request correlation identifier.
        request_id: u64,
    },
    /// Request-level error (for example a model load failure).
    Error {
        /// Request correlation identifier, when available.
        #[serde(default)]
        request_id: Option<u64>,
        /// Human-readable error message.
        message: String,
    },
}

/// Writes one compact JSON frame terminated by a newline and flushes it.
///
/// # Errors
///
/// Returns an I/O/encoding error when serialization fails, the frame exceeds
/// [`MAX_FRAME_BYTES`], or writing/flushing fails.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("protocol frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

/// Reads one JSON frame from a blocking reader; `Ok(None)` means EOF.
///
/// # Errors
///
/// Returns an I/O error on read failure, an oversized frame, or invalid JSON.
pub fn read_frame<R: BufRead, T: serde::de::DeserializeOwned>(
    reader: &mut R,
) -> std::io::Result<Option<T>> {
    read_frame_limited(reader, MAX_FRAME_BYTES)
}

pub(crate) fn read_frame_limited<R: BufRead, T: serde::de::DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            break;
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(buffer.len(), |index| index + 1);
        if line.len().saturating_add(take) > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("protocol frame exceeds {max_bytes} bytes"),
            ));
        }
        line.extend_from_slice(&buffer[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    serde_json::from_slice(line.trim_ascii())
        .map(Some)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Writes one JSON frame to an async stream.
///
/// # Errors
///
/// Returns an I/O/encoding error when serialization fails, the frame exceeds
/// [`MAX_FRAME_BYTES`], or writing/flushing fails.
pub async fn write_frame_async<W: AsyncWrite + Unpin + Send, T: Serialize + Sync>(
    writer: &mut W,
    value: &T,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("protocol frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// Reads one JSON frame from an async buffered reader; `Ok(None)` means EOF.
///
/// # Errors
///
/// Returns an I/O error on read failure, an oversized frame, or invalid JSON.
pub async fn read_frame_async<
    R: AsyncBufRead + Unpin + Send,
    T: serde::de::DeserializeOwned + Send,
>(
    reader: &mut R,
) -> std::io::Result<Option<T>> {
    read_frame_async_limited(reader, MAX_FRAME_BYTES).await
}

pub(crate) async fn read_frame_async_limited<
    R: AsyncBufRead + Unpin + Send,
    T: serde::de::DeserializeOwned + Send,
>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            break;
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(buffer.len(), |index| index + 1);
        if line.len().saturating_add(take) > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("protocol frame exceeds {max_bytes} bytes"),
            ));
        }
        line.extend_from_slice(&buffer[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    serde_json::from_slice(line.trim_ascii())
        .map(Some)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_sync_reader_rejects_oversized_frame_without_unbounded_buffering() {
        let data = vec![b'x'; 1024];
        let mut reader = Cursor::new(data);
        let error = read_frame_limited::<_, ChildRequest>(&mut reader, 16).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("exceeds 16"));
    }

    #[tokio::test]
    async fn bounded_async_reader_rejects_oversized_frame_without_unbounded_buffering() {
        let data = vec![b'x'; 1024];
        let mut reader = tokio::io::BufReader::new(&data[..]);
        let error = read_frame_async_limited::<_, ChildRequest>(&mut reader, 16)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("exceeds 16"));
    }

    #[test]
    fn cancel_request_round_trips_with_target_request_id() {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &ChildRequest::Cancel { request_id: 42 }).unwrap();
        let mut reader = Cursor::new(buffer);
        let request: Option<ChildRequest> = read_frame(&mut reader).unwrap();
        assert_eq!(request, Some(ChildRequest::Cancel { request_id: 42 }));
    }

    #[test]
    fn clip_policy_round_trips_expected_languages_and_defaults_legacy_json() {
        let policy = ClipPolicy {
            expected_languages: vec!["en".into(), "es".into()],
            ..ClipPolicy::default()
        };
        let value = serde_json::to_value(&policy).unwrap();
        assert_eq!(value["expected_languages"], serde_json::json!(["en", "es"]));
        let decoded: ClipPolicy = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, policy);

        let legacy: ClipPolicy = serde_json::from_value(serde_json::json!({
            "language": "fr"
        }))
        .unwrap();
        assert_eq!(legacy.expected_languages.len(), 0);
        assert_eq!(legacy.effective_expected_languages(), None);

        let with_language = ClipPolicy {
            language: Some("fr".into()),
            expected_languages: vec!["en".into()],
            ..ClipPolicy::default()
        };
        assert_eq!(with_language.effective_expected_languages(), None);
        assert_eq!(
            policy.effective_expected_languages(),
            Some(&["en".to_owned(), "es".to_owned()][..])
        );
    }

    #[test]
    fn clip_policy_round_trips_sounds_like_and_defaults_legacy_json() {
        let policy = ClipPolicy {
            keyterms: vec!["abattoir".into()],
            sounds_like: vec![sap_processing::KeytermSoundsLike {
                term: "abattoir".into(),
                spelling: "a bat war".into(),
            }],
            hints: vec!["draft".into()],
            ..ClipPolicy::default()
        };
        let value = serde_json::to_value(&policy).unwrap();
        assert_eq!(
            value["sounds_like"],
            serde_json::json!([{"term": "abattoir", "spelling": "a bat war"}])
        );
        let decoded: ClipPolicy = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, policy);

        let legacy: ClipPolicy = serde_json::from_value(serde_json::json!({
            "keyterms": ["CBT"],
            "hints": ["draft"]
        }))
        .unwrap();
        assert_eq!(
            legacy.sounds_like,
            Vec::<sap_processing::KeytermSoundsLike>::new()
        );
    }

    #[test]
    fn frame_round_trip_handles_empty_input_as_eof() {
        let mut reader = Cursor::new(Vec::<u8>::new());
        let frame: Option<ChildRequest> = read_frame_limited(&mut reader, 16).unwrap();
        assert!(frame.is_none());
    }
}
