//! User-facing recording identity and lifecycle.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Identifies an app-facing recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecordingId(pub Uuid);

impl RecordingId {
    /// Creates a new time-ordered recording identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for RecordingId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for RecordingId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Queue for ordinary uploaded recording work.
pub const QUEUE_RECORDINGS: &str = "recordings";
/// Queue for the higher-priority final pass after a live session.
pub const QUEUE_LIVE_FINAL: &str = "live-final";

/// Where a recording's audio came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordingSource {
    /// Captured interactively through a live session.
    Live,
    /// Uploaded as a complete encoded audio file.
    Upload,
}

impl RecordingSource {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Upload => "upload",
        }
    }

    /// Returns the default queue and priority for final-pass work.
    #[must_use]
    pub const fn queue_priority(self) -> (&'static str, i16) {
        match self {
            Self::Live => (QUEUE_LIVE_FINAL, 2),
            Self::Upload => (QUEUE_RECORDINGS, 0),
        }
    }
}

/// Maximum number of caller-declared track relationship pairs on one session.
pub const MAX_TRACK_RELATIONSHIPS: usize = 8;

/// Identifies one stream/channel track in a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TrackRef {
    /// Stream identifier.
    pub stream_id: u16,
    /// Channel identifier.
    pub channel_index: u16,
}

/// Caller-declared relationship between a local microphone track and a remote track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackRelationship {
    /// Track that may pick up the other person's speaker echo.
    pub local: TrackRef,
    /// Track providing the clean remote voice.
    pub remote: TrackRef,
}

/// Validates declared track relationships without guessing any track roles.
///
/// # Errors
///
/// Returns a generic message when a relationship pair is not disjoint, repeats a
/// track, or exceeds [`MAX_TRACK_RELATIONSHIPS`].
pub fn validate_track_relationships(relationships: &[TrackRelationship]) -> Result<(), String> {
    if relationships.len() > MAX_TRACK_RELATIONSHIPS {
        return Err(format!(
            "track_relationships must contain at most {MAX_TRACK_RELATIONSHIPS} pairs"
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for relationship in relationships {
        if relationship.local == relationship.remote {
            return Err("track relationship must reference two distinct tracks".into());
        }
        for track in [relationship.local, relationship.remote] {
            if !seen.insert(track) {
                return Err("each track may appear in at most one relationship".into());
            }
        }
    }
    Ok(())
}

/// Overall recording lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    /// A live recording is accepting audio.
    Recording,
    /// A file upload has not been finalised.
    Uploading,
    /// Input is closed and final processing is active.
    Processing,
    /// Every part has a final transcript.
    Ready,
    /// Some parts have finals and others failed.
    Partial,
    /// No part has a final transcript and no work remains.
    Failed,
}

impl RecordingStatus {
    /// Returns the stable API representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Uploading => "uploading",
            Self::Processing => "processing",
            Self::Ready => "ready",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}

/// Lifecycle of one recording stream/channel part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordingPartStatus {
    /// No audio or work exists for the part yet.
    AwaitingUpload,
    /// The part is accumulating chunks.
    Uploading,
    /// The part has audio and final processing is active.
    Processing,
    /// The part has a final transcript.
    Ready,
    /// Final processing failed without a final transcript.
    Failed,
}

impl RecordingPartStatus {
    /// Returns the stable API representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingUpload => "awaiting_upload",
            Self::Uploading => "uploading",
            Self::Processing => "processing",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

/// Derives an overall status from input state and per-part statuses.
#[must_use]
pub fn derive_recording_status(
    input_open: bool,
    source: RecordingSource,
    parts: &[RecordingPartStatus],
    processing: bool,
) -> RecordingStatus {
    if input_open {
        return match source {
            RecordingSource::Live => RecordingStatus::Recording,
            RecordingSource::Upload => RecordingStatus::Uploading,
        };
    }
    let ready = parts
        .iter()
        .filter(|status| **status == RecordingPartStatus::Ready)
        .count();
    let failed = parts
        .iter()
        .filter(|status| **status == RecordingPartStatus::Failed)
        .count();
    if processing
        || parts.iter().any(|status| {
            matches!(
                status,
                RecordingPartStatus::Processing | RecordingPartStatus::AwaitingUpload
            )
        })
    {
        return RecordingStatus::Processing;
    }
    if ready > 0 && failed > 0 {
        return RecordingStatus::Partial;
    }
    if ready > 0 {
        return RecordingStatus::Ready;
    }
    RecordingStatus::Failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_relationships_validate_distinct_disjoint_pairs() {
        let local = TrackRef {
            stream_id: 0,
            channel_index: 0,
        };
        let remote = TrackRef {
            stream_id: 0,
            channel_index: 1,
        };
        assert!(validate_track_relationships(&[TrackRelationship { local, remote }]).is_ok());
        assert!(
            validate_track_relationships(&[TrackRelationship {
                local,
                remote: local,
            }])
            .is_err()
        );
        assert!(
            validate_track_relationships(&[
                TrackRelationship { local, remote },
                TrackRelationship {
                    local: remote,
                    remote: local,
                },
            ])
            .is_err()
        );
        let many: Vec<_> = (0..=MAX_TRACK_RELATIONSHIPS as u16)
            .map(|index| TrackRelationship {
                local: TrackRef {
                    stream_id: index,
                    channel_index: 0,
                },
                remote: TrackRef {
                    stream_id: index,
                    channel_index: 1,
                },
            })
            .collect();
        assert!(validate_track_relationships(&many).is_err());
    }

    #[test]
    fn overall_status_reflects_input_and_parts() {
        assert_eq!(
            derive_recording_status(true, RecordingSource::Live, &[], false),
            RecordingStatus::Recording
        );
        assert_eq!(
            derive_recording_status(true, RecordingSource::Upload, &[], false),
            RecordingStatus::Uploading
        );
        assert_eq!(
            derive_recording_status(
                false,
                RecordingSource::Upload,
                &[RecordingPartStatus::Ready, RecordingPartStatus::Failed],
                false
            ),
            RecordingStatus::Partial
        );
        assert_eq!(
            derive_recording_status(
                false,
                RecordingSource::Upload,
                &[RecordingPartStatus::Ready],
                false
            ),
            RecordingStatus::Ready
        );
        assert_eq!(
            derive_recording_status(
                false,
                RecordingSource::Upload,
                &[RecordingPartStatus::Failed],
                false
            ),
            RecordingStatus::Failed
        );
    }
}
