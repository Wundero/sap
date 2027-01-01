//! Shared checked chunk upload path for WebSocket and HTTP transports.

use sap_domain::{ResourceOwner, SessionId};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::AppState;

/// Size of the fixed binary upload header: ids, sequence, length, and SHA-256.
pub const UPLOAD_HEADER_SIZE: usize = 48;

/// A validated upload chunk.
#[derive(Debug, Clone)]
pub struct UploadChunk<'a> {
    /// Stream identifier.
    pub stream_id: u16,
    /// Channel identifier.
    pub channel_index: u16,
    /// Client-assigned sequence.
    pub sequence_index: u64,
    /// SHA-256 digest bytes.
    pub checksum: [u8; 32],
    /// Encoded audio payload.
    pub payload: &'a [u8],
}

/// Upload failure with whether the connection should terminate.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct UploadError {
    /// Whether continuing the connection is pointless.
    pub fatal: bool,
    /// Stable machine-readable reason.
    pub code: &'static str,
    /// Human-readable message.
    pub message: String,
}

impl UploadError {
    fn protocol(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            fatal: false,
            code,
            message: message.into(),
        }
    }

    fn fatal(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            fatal: true,
            code,
            message: message.into(),
        }
    }
}

/// Parses and self-checks one upload frame, without touching storage.
pub fn parse_chunk(bytes: &[u8]) -> Result<UploadChunk<'_>, UploadError> {
    if bytes.len() < UPLOAD_HEADER_SIZE {
        return Err(UploadError::protocol(
            "invalid_chunk",
            format!("binary chunk must start with a {UPLOAD_HEADER_SIZE}-byte header"),
        ));
    }
    let stream_id = u16::from_be_bytes([bytes[0], bytes[1]]);
    let channel_index = u16::from_be_bytes([bytes[2], bytes[3]]);
    let sequence_index = u64::from_be_bytes(bytes[4..12].try_into().expect("eight bytes"));
    let payload_length = u32::from_be_bytes(bytes[12..16].try_into().expect("four bytes"));
    let checksum: [u8; 32] = bytes[16..48].try_into().expect("32 bytes");
    let payload = &bytes[UPLOAD_HEADER_SIZE..];
    if payload.len() != usize::try_from(payload_length).unwrap_or(usize::MAX) {
        return Err(UploadError::protocol(
            "invalid_length",
            "chunk payload length does not match its header",
        ));
    }
    let actual = Sha256::digest(payload);
    if actual.as_slice() != checksum {
        return Err(UploadError::protocol(
            "checksum_mismatch",
            "chunk checksum does not match its payload",
        ));
    }
    Ok(UploadChunk {
        stream_id,
        channel_index,
        sequence_index,
        checksum,
        payload,
    })
}

/// Encodes a payload into the wire frame understood by the server.
#[must_use]
pub fn encode_chunk(
    stream_id: u16,
    channel_index: u16,
    sequence_index: u64,
    payload: &[u8],
) -> Vec<u8> {
    let checksum = Sha256::digest(payload);
    let mut frame = Vec::with_capacity(UPLOAD_HEADER_SIZE + payload.len());
    frame.extend_from_slice(&stream_id.to_be_bytes());
    frame.extend_from_slice(&channel_index.to_be_bytes());
    frame.extend_from_slice(&sequence_index.to_be_bytes());
    frame.extend_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    frame.extend_from_slice(&checksum);
    frame.extend_from_slice(payload);
    frame
}

/// Hashes bytes to lowercase SHA-256 hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn checksum_hex(bytes: &[u8; 32]) -> String {
    let mut encoded = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

/// Stores one checked chunk after validating sequence and duplicate equality.
pub async fn store_chunk(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    session_id: SessionId,
    chunk: &UploadChunk<'_>,
) -> Result<Value, UploadError> {
    store_chunk_inner(state, owner, user_ref, session_id, chunk, true).await
}

/// Stores one checked chunk; WebSocket transports pass `record_network = false`
/// because the socket meter already records protocol bytes.
pub(crate) async fn store_chunk_inner(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    session_id: SessionId,
    chunk: &UploadChunk<'_>,
    record_network: bool,
) -> Result<Value, UploadError> {
    let session = state
        .store
        .get_session(owner, session_id)
        .await
        .map_err(|error| UploadError::fatal("store_error", error.to_string()))?
        .ok_or_else(|| UploadError::fatal("not_found", "session not found"))?;
    if session.status != sap_domain::SessionStatus::Open {
        return Err(UploadError::fatal("closed", "session is closed"));
    }
    let expected_checksum = checksum_hex(&chunk.checksum);
    let existing = state
        .store
        .get_session_chunk(
            owner,
            session_id,
            chunk.stream_id,
            chunk.channel_index,
            chunk.sequence_index,
        )
        .await
        .map_err(|error| UploadError::fatal("store_error", error.to_string()))?;
    if let Some(existing) = existing {
        if existing.size_bytes == i64::try_from(chunk.payload.len()).unwrap_or(-1)
            && existing.checksum_sha256.as_deref() == Some(expected_checksum.as_str())
        {
            append_chunk_usage(
                state,
                owner,
                user_ref,
                session_id,
                chunk,
                existing.size_bytes,
                record_network,
            )
            .await?;
            return ack_for_progress(state, owner, session_id, chunk).await;
        }
        return Err(UploadError::protocol(
            "sequence_conflict",
            "sequence already exists with different content",
        ));
    }
    let progress = state
        .store
        .upload_progress(owner, session_id)
        .await
        .map_err(|error| UploadError::fatal("store_error", error.to_string()))?;
    let next = progress
        .iter()
        .find(|part| part.stream_id == chunk.stream_id && part.channel_index == chunk.channel_index)
        .map_or(0, |part| part.next_sequence);
    if chunk.sequence_index != next {
        // Re-check: another writer may have committed this sequence between
        // the duplicate lookup and the progress read.
        if let Some(existing) = state
            .store
            .get_session_chunk(
                owner,
                session_id,
                chunk.stream_id,
                chunk.channel_index,
                chunk.sequence_index,
            )
            .await
            .map_err(|error| UploadError::fatal("store_error", error.to_string()))?
        {
            if existing.size_bytes == i64::try_from(chunk.payload.len()).unwrap_or(-1)
                && existing.checksum_sha256.as_deref() == Some(expected_checksum.as_str())
            {
                append_chunk_usage(
                    state,
                    owner,
                    user_ref,
                    session_id,
                    chunk,
                    existing.size_bytes,
                    record_network,
                )
                .await?;
                return ack_for_progress(state, owner, session_id, chunk).await;
            }
            return Err(UploadError::protocol(
                "sequence_conflict",
                "sequence already exists with different content",
            ));
        }
        return Err(UploadError::protocol(
            "sequence_gap",
            format!(
                "expected sequence {next} for stream {} channel {}, got {}",
                chunk.stream_id, chunk.channel_index, chunk.sequence_index
            ),
        ));
    }
    let reservation = crate::quotas::Reservation::create(
        state,
        owner,
        user_ref,
        "uploaded_bytes_month",
        i64::try_from(chunk.payload.len()).unwrap_or(i64::MAX),
        300,
    )
    .await
    .map_err(upload_error)?;
    let audio_store = state
        .audio_stores
        .get(&session.destination)
        .ok_or_else(|| {
            UploadError::fatal("destination_unavailable", "destination is unavailable")
        })?;
    let key = format!(
        "sessions/{session_id}/chunks/{}/{}/{sequence:020}-{id}",
        chunk.stream_id,
        chunk.channel_index,
        sequence = chunk.sequence_index,
        id = uuid::Uuid::new_v4()
    );
    crate::metering::begin_object_upload(
        &state.store,
        owner,
        user_ref,
        &session.destination,
        &key,
        sap_store::StorageObjectKind::SessionChunk,
        Some(session_id),
        None,
    )
    .await;
    let mut reader = chunk.payload;
    let stored = match audio_store.put(&key, &mut reader).await {
        Ok(stored) => stored,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            let _ = state
                .store
                .abort_storage_object(&session.destination, &key)
                .await;
            return Err(UploadError::protocol("store_failed", error.to_string()));
        }
    };
    let size = match i64::try_from(stored.size) {
        Ok(size) => size,
        Err(_) => {
            let _ = audio_store.delete(&key).await;
            let _ = state
                .store
                .abort_storage_object(&session.destination, &key)
                .await;
            return Err(UploadError::fatal("chunk_too_large", "chunk is too large"));
        }
    };
    match state
        .store
        .add_session_chunk_checked(
            owner,
            session_id,
            chunk.stream_id,
            chunk.channel_index,
            chunk.sequence_index,
            &key,
            size,
            Some(&expected_checksum),
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            let _ = audio_store.delete(&key).await;
            let _ = state
                .store
                .abort_storage_object(&session.destination, &key)
                .await;
            let existing = state
                .store
                .get_session_chunk(
                    owner,
                    session_id,
                    chunk.stream_id,
                    chunk.channel_index,
                    chunk.sequence_index,
                )
                .await
                .map_err(|error| UploadError::fatal("store_error", error.to_string()))?;
            if let Some(existing) = existing
                && existing.size_bytes == size
                && existing.checksum_sha256.as_deref() == Some(expected_checksum.as_str())
            {
                append_chunk_usage(
                    state,
                    owner,
                    user_ref,
                    session_id,
                    chunk,
                    size,
                    record_network,
                )
                .await?;
                return ack_for_progress(state, owner, session_id, chunk).await;
            }
            return Err(UploadError::protocol(
                "sequence_conflict",
                "chunk sequence was recorded concurrently",
            ));
        }
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            let _ = state
                .store
                .abort_storage_object(&session.destination, &key)
                .await;
            return Err(match error {
                sap_store::StoreError::Validation(message) => UploadError::fatal("closed", message),
                sap_store::StoreError::Database(ref database)
                    if database
                        .as_database_error()
                        .map(|db| db.message())
                        .is_some_and(|message| message.starts_with("quota_exceeded:")) =>
                {
                    UploadError::protocol("quota_exceeded", "recording upload quota exceeded")
                }
                other => UploadError::fatal("store_error", other.to_string()),
            });
        }
    }
    reservation.commit().await.map_err(upload_error)?;
    append_chunk_usage(
        state,
        owner,
        user_ref,
        session_id,
        chunk,
        size,
        record_network,
    )
    .await?;
    ack_for_progress(state, owner, session_id, chunk).await
}

#[allow(clippy::too_many_arguments)]
async fn append_chunk_usage(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    session_id: SessionId,
    chunk: &UploadChunk<'_>,
    size: i64,
    record_network: bool,
) -> Result<(), UploadError> {
    state
        .store
        .append_usage_record(
            &sap_store::NewUsageRecord::new(
                owner,
                "upload_chunk",
                sap_domain::usage_dimensions::BYTES,
                size as f64,
                sap_domain::UsageQuality::Measured,
            )
            .key(format!(
                "upload_chunk:{}:{}:{}:{}:bytes",
                session_id.0, chunk.stream_id, chunk.channel_index, chunk.sequence_index
            ))
            .user_ref(user_ref)
            .session(session_id.0),
        )
        .await
        .map_err(|error| UploadError::fatal("store_error", error.to_string()))?;
    if record_network {
        let record = sap_store::NetworkTransfer {
            owner,
            category: "upload".into(),
            direction: sap_domain::NetworkDirection::In,
            class: state.audio_stores.classifier().client_class,
            bytes: u64::try_from(size).unwrap_or(0),
            destination: None,
            user_ref: user_ref.map(str::to_owned),
            job_id: None,
            session_id: Some(session_id.0),
            recording_id: None,
            conversation_id: None,
            idempotency_key: format!(
                "network:upload_chunk:{}:{}:{}:{}:in",
                session_id.0, chunk.stream_id, chunk.channel_index, chunk.sequence_index
            ),
            occurred_at: None,
            machine: None,
            model: None,
            quality: sap_domain::UsageQuality::Measured,
        };
        state
            .store
            .record_network_transfer(&record)
            .await
            .map_err(|error| UploadError::fatal("store_error", error.to_string()))?;
    }
    Ok(())
}

fn upload_error(error: crate::api::ApiError) -> UploadError {
    if matches!(error, crate::api::ApiError::QuotaExceeded { .. }) {
        UploadError::protocol("quota_exceeded", "recording upload quota exceeded")
    } else {
        UploadError::fatal("store_error", "quota accounting failed")
    }
}

async fn ack_for_progress(
    state: &AppState,
    owner: ResourceOwner,
    session_id: SessionId,
    chunk: &UploadChunk<'_>,
) -> Result<Value, UploadError> {
    let progress = state
        .store
        .upload_progress(owner, session_id)
        .await
        .map_err(|error| UploadError::fatal("store_error", error.to_string()))?;
    let part = progress
        .iter()
        .find(|part| part.stream_id == chunk.stream_id && part.channel_index == chunk.channel_index)
        .cloned();
    let (watermark, bytes_acked) = part
        .map(|part| (part.next_sequence, part.bytes_acked))
        .unwrap_or((chunk.sequence_index, 0));
    Ok(json!({
        "type": "chunk_ack",
        "stream_id": chunk.stream_id,
        "channel_index": chunk.channel_index,
        "sequence_index": chunk.sequence_index,
        "watermark": watermark,
        "bytes_acked": bytes_acked,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_checked_frame() {
        let payload = b"hello";
        let frame = encode_chunk(3, 2, 7, payload);
        let parsed = parse_chunk(&frame).unwrap();
        assert_eq!(parsed.stream_id, 3);
        assert_eq!(parsed.channel_index, 2);
        assert_eq!(parsed.sequence_index, 7);
        assert_eq!(parsed.payload, payload);
    }

    #[test]
    fn rejects_bad_checksum_and_length() {
        let mut frame = encode_chunk(0, 0, 0, b"hello");
        frame[16] ^= 1;
        assert_eq!(parse_chunk(&frame).unwrap_err().code, "checksum_mismatch");
        let mut short = encode_chunk(0, 0, 0, b"hello");
        short[15] = 99;
        assert_eq!(parse_chunk(&short).unwrap_err().code, "invalid_length");
    }
}
