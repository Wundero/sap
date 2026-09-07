//! Live-to-async handoff: submit a session recording to the async pipeline.
//!
//! A closed session's raw PCM recording (`recording.raw`) is converted to a
//! WAV file (`recording.wav`) so the async pipeline's `sap_audio::io::read_audio`
//! (hound-based) can consume it. The live audio format is fixed at 16 kHz mono
//! 16-bit PCM per `docs/live-api.md`.

use std::path::{Path, PathBuf};

use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};

use sap_audio::io;
use sap_core::types::{
    JobId, KeytermEntry, SpeakerCountRange, SpeakerSource, TranscriptionRequest,
};
use sap_queue::messages::PreprocessMessage;
use sap_queue::streams::Q_PREPROCESS;
use sap_redis::producer::StreamProducer;

use crate::session::{SessionId, SessionState};
use crate::session_store::SessionStore;
use crate::state_machine::{SessionStateMachine, TransitionOutcome};

/// The sample rate (Hz) of live session audio. Fixed by `docs/live-api.md`.
const LIVE_SAMPLE_RATE: u32 = 16_000;

/// Request body for `POST /v1/live-sessions/{id}/submit-for-processing`.
///
/// Mirrors [`TranscriptionRequest`] minus the `audio_path` field, which is
/// supplied by the session recording on the shared volume.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmitForProcessingRequest {
    #[serde(default)]
    pub num_speakers: Option<u32>,
    #[serde(default)]
    pub keyterms: Option<Vec<String>>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub escalation_width: Option<u8>,
    #[serde(default)]
    pub escalation_threshold: Option<f64>,
    #[serde(default)]
    pub snr_threshold: Option<f64>,
    #[serde(default)]
    pub qa_flag_threshold: Option<f64>,
    #[serde(default)]
    pub speaker_source: Option<SpeakerSource>,
}

/// Stored handoff config kept under `session:{id}:handoff` while a session is
/// `awaiting_close_and_process`. Consumed by [`auto_fire_on_close`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredHandoffConfig {
    pub job_id: JobId,
    pub request: SubmitForProcessingRequest,
}

/// Result of [`handle_submit_for_processing`], mapped to HTTP by the router.
#[derive(Debug, Clone, PartialEq)]
pub enum SubmitOutcome {
    /// Closed session: job enqueued immediately. HTTP 202 `queued_immediate`.
    QueuedImmediate { job_id: JobId },
    /// Open session: job pre-allocated, fires on close. HTTP 202 `queued_at_close`.
    QueuedAtClose { job_id: JobId },
    /// Already awaiting close-and-process: return the pre-allocated job.
    /// HTTP 200 `queued_at_close`.
    AlreadyQueuedAtClose { job_id: JobId },
    /// Already submitted: return the existing job. HTTP 200 `submitted`.
    AlreadySubmitted { job_id: JobId },
    /// Session expired. HTTP 410.
    SessionExpired,
    /// Session never existed. HTTP 404.
    SessionNotFound,
    /// Session closed but no recording file present. HTTP 422.
    RecordingMissing,
}

fn handoff_key(session_id: SessionId) -> String {
    format!("session:{session_id}:handoff")
}

fn job_id_key(session_id: SessionId) -> String {
    format!("session:{session_id}:job_id")
}

fn job_key(job_id: &JobId) -> String {
    format!("job:{job_id}")
}

/// Path to the raw PCM recording for a session on the shared volume.
pub fn recording_raw_path(shared_volume_root: &Path, session_id: SessionId) -> PathBuf {
    shared_volume_root
        .join("live")
        .join(session_id.to_string())
        .join("recording.raw")
}

fn recording_wav_path(shared_volume_root: &Path, session_id: SessionId) -> PathBuf {
    shared_volume_root
        .join("live")
        .join(session_id.to_string())
        .join("recording.wav")
}

/// Handle `submit-for-processing` for a session across all five states.
///
/// # Errors
///
/// Returns an error on Redis I/O failure or serialization failure.
pub async fn handle_submit_for_processing(
    session_id: SessionId,
    request: SubmitForProcessingRequest,
    sessions: &SessionStore,
    state_machine: &SessionStateMachine,
    conn: &mut ConnectionManager,
    shared_volume_root: &Path,
) -> anyhow::Result<SubmitOutcome> {
    let record = match sessions.load_session(&session_id).await? {
        Some(record) => record,
        None => return Ok(SubmitOutcome::SessionNotFound),
    };

    match record.state {
        SessionState::Open => {
            let job_id = JobId::new();
            let config = StoredHandoffConfig {
                job_id,
                request: request.clone(),
            };
            store_handoff_config(conn, session_id, &config).await?;

            match state_machine.transition_to_awaiting(session_id).await? {
                TransitionOutcome::Transitioned => Ok(SubmitOutcome::QueuedAtClose { job_id }),
                TransitionOutcome::AlreadyInTarget => {
                    let existing = load_handoff_config(conn, session_id).await?;
                    Ok(SubmitOutcome::QueuedAtClose {
                        job_id: existing.map_or(job_id, |c| c.job_id),
                    })
                }
                TransitionOutcome::NotFound => Ok(SubmitOutcome::SessionNotFound),
            }
        }
        SessionState::AwaitingCloseAndProcess => {
            let config = load_handoff_config(conn, session_id).await?;
            match config {
                Some(config) => Ok(SubmitOutcome::AlreadyQueuedAtClose {
                    job_id: config.job_id,
                }),
                None => Ok(SubmitOutcome::SessionNotFound),
            }
        }
        SessionState::Closed => {
            let wav_path = ensure_wav(shared_volume_root, session_id).await?;
            let Some(wav_path) = wav_path else {
                return Ok(SubmitOutcome::RecordingMissing);
            };

            match state_machine
                .transition_closed_to_submitted(session_id)
                .await?
            {
                TransitionOutcome::Transitioned => {}
                TransitionOutcome::AlreadyInTarget => {
                    return Ok(SubmitOutcome::AlreadySubmitted {
                        job_id: read_job_id(conn, session_id).await?,
                    });
                }
                TransitionOutcome::NotFound => return Ok(SubmitOutcome::SessionNotFound),
            }

            let job_id = JobId::new();
            let transcription = to_transcription_request(&request, &wav_path);
            write_job_record(conn, &job_id, session_id, &transcription).await?;
            enqueue_preprocess(conn, job_id, &wav_path).await?;
            set_job_id(conn, session_id, job_id).await?;

            Ok(SubmitOutcome::QueuedImmediate { job_id })
        }
        SessionState::Submitted => Ok(SubmitOutcome::AlreadySubmitted {
            job_id: read_job_id(conn, session_id).await?,
        }),
        SessionState::Expired => Ok(SubmitOutcome::SessionExpired),
    }
}

/// Fire the handoff for a session that closed while `awaiting_close_and_process`.
///
/// Reuses the pre-allocated job id, creates the job record, and enqueues the
/// async pipeline. Consumes (deletes) the stored handoff config on success.
///
/// # Errors
///
/// Returns an error if the handoff config is missing, the recording cannot be
/// converted, or Redis/enqueue fails.
pub async fn auto_fire_on_close(
    session_id: SessionId,
    conn: &mut ConnectionManager,
    shared_volume_root: &Path,
) -> anyhow::Result<()> {
    let config = load_handoff_config(conn, session_id).await?;
    let Some(config) = config else {
        anyhow::bail!("session {session_id} has no handoff config to auto-fire");
    };

    let wav_path = ensure_wav(shared_volume_root, session_id).await?;
    let Some(wav_path) = wav_path else {
        anyhow::bail!("session {session_id} recording missing at close, cannot auto-fire");
    };

    let transcription = to_transcription_request(&config.request, &wav_path);
    write_job_record(conn, &config.job_id, session_id, &transcription).await?;
    enqueue_preprocess(conn, config.job_id, &wav_path).await?;
    set_job_id(conn, session_id, config.job_id).await?;
    delete_handoff_config(conn, session_id).await?;

    tracing::info!(
        %session_id,
        job_id = %config.job_id,
        "session auto-submitted to async pipeline"
    );
    Ok(())
}

/// Build the full [`TranscriptionRequest`] from the submit payload plus the
/// resolved recording path.
fn to_transcription_request(
    request: &SubmitForProcessingRequest,
    audio_path: &Path,
) -> TranscriptionRequest {
    TranscriptionRequest {
        audio_path: audio_path.to_string_lossy().to_string(),
        num_speakers: request.num_speakers.map(|n| SpeakerCountRange {
            min: Some(n),
            max: Some(n),
        }),
        keyterms: request
            .keyterms
            .clone()
            .map(|keys| keys.into_iter().map(KeytermEntry::Plain).collect()),
        language: request.language.clone(),
        webhook_url: request.webhook_url.clone(),
        escalation_width: request.escalation_width,
        escalation_threshold: request.escalation_threshold,
        snr_threshold: request.snr_threshold,
        qa_flag_threshold: request.qa_flag_threshold,
        speaker_source: request.speaker_source.clone(),
        // V2-only fields: the live handoff mirror stays V1, so every V2 knob
        // is left at its default (the async pipeline treats them as absent).
        prompt: None,
        find_replace: None,
        mode: None,
        filter_filler_words: false,
        speaker_labels: None,
        replace_labels_in_transcript: true,
        channel_speakers: None,
    }
}

/// Convert the session's raw PCM recording to a WAV file, returning its path.
///
/// Returns `Ok(None)` when the raw recording does not exist.
async fn ensure_wav(
    shared_volume_root: &Path,
    session_id: SessionId,
) -> anyhow::Result<Option<PathBuf>> {
    let raw_path = recording_raw_path(shared_volume_root, session_id);
    let wav_path = recording_wav_path(shared_volume_root, session_id);

    let raw = match tokio::fs::read(&raw_path).await {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::anyhow!("failed to read recording: {e}")),
    };

    let samples = raw_pcm_to_f32(&raw);
    io::write_wav(&wav_path, &samples, LIVE_SAMPLE_RATE)
        .map_err(|e| anyhow::anyhow!("failed to write recording WAV: {e}"))?;

    Ok(Some(wav_path))
}

/// Convert little-endian 16-bit mono PCM bytes to normalized f32 samples.
#[must_use]
fn raw_pcm_to_f32(raw: &[u8]) -> Vec<f32> {
    raw.chunks_exact(2)
        .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32_768.0)
        .collect()
}

async fn store_handoff_config(
    conn: &mut ConnectionManager,
    session_id: SessionId,
    config: &StoredHandoffConfig,
) -> anyhow::Result<()> {
    let json = serde_json::to_string(config)?;
    redis::cmd("SET")
        .arg(handoff_key(session_id))
        .arg(&json)
        .query_async::<_, ()>(conn)
        .await?;
    Ok(())
}

async fn load_handoff_config(
    conn: &mut ConnectionManager,
    session_id: SessionId,
) -> anyhow::Result<Option<StoredHandoffConfig>> {
    let json: Option<String> = redis::cmd("GET")
        .arg(handoff_key(session_id))
        .query_async(conn)
        .await?;
    json.map(|s| serde_json::from_str(&s).map_err(Into::into))
        .transpose()
}

async fn delete_handoff_config(
    conn: &mut ConnectionManager,
    session_id: SessionId,
) -> anyhow::Result<()> {
    redis::cmd("DEL")
        .arg(handoff_key(session_id))
        .query_async::<_, ()>(conn)
        .await?;
    Ok(())
}

async fn set_job_id(
    conn: &mut ConnectionManager,
    session_id: SessionId,
    job_id: JobId,
) -> anyhow::Result<()> {
    redis::cmd("SET")
        .arg(job_id_key(session_id))
        .arg(job_id.to_string())
        .query_async::<_, ()>(conn)
        .await?;
    Ok(())
}

async fn read_job_id(conn: &mut ConnectionManager, session_id: SessionId) -> anyhow::Result<JobId> {
    let raw: Option<String> = redis::cmd("GET")
        .arg(job_id_key(session_id))
        .query_async(conn)
        .await?;
    let raw = raw.ok_or_else(|| anyhow::anyhow!("session {session_id} has no job_id"))?;
    let uuid =
        uuid::Uuid::parse_str(&raw).map_err(|e| anyhow::anyhow!("invalid stored job_id: {e}"))?;
    Ok(JobId::from(uuid))
}

/// Write the async pipeline job record, mirroring the gateway's ingestion
/// plus `source`/`session_id` observability fields.
async fn write_job_record(
    conn: &mut ConnectionManager,
    job_id: &JobId,
    session_id: SessionId,
    request: &TranscriptionRequest,
) -> anyhow::Result<()> {
    let request_json = serde_json::to_string(request)?;
    let mut cmd = redis::cmd("HSET");
    cmd.arg(job_key(job_id))
        .arg("status")
        .arg("pending")
        .arg("source")
        .arg("live_session")
        .arg("session_id")
        .arg(session_id.to_string())
        .arg("created_at")
        .arg(chrono::Utc::now().to_rfc3339())
        .arg("request_json")
        .arg(&request_json);
    if let Some(url) = &request.webhook_url {
        cmd.arg("webhook_url").arg(url);
    }
    cmd.query_async::<_, ()>(conn).await?;
    Ok(())
}

async fn enqueue_preprocess(
    conn: &mut ConnectionManager,
    job_id: JobId,
    wav_path: &Path,
) -> anyhow::Result<()> {
    let mut producer = StreamProducer::new(conn.clone());
    let msg = PreprocessMessage {
        job_id,
        audio_path: wav_path.to_string_lossy().to_string(),
    };
    producer.enqueue(Q_PREPROCESS, &msg).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{RollingCorrectionConfig, SessionConfig, SessionRecord, SessionState};
    use crate::session_store::SessionStore;
    use crate::state_machine::{CloseOutcome, SessionStateMachine};
    use chrono::Utc;

    async fn setup() -> (
        ConnectionManager,
        SessionStore,
        SessionStateMachine,
        tempfile::TempDir,
    ) {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        let conn = client.get_connection_manager().await.unwrap();
        let store = SessionStore::new(conn.clone());
        let machine = SessionStateMachine::new(client);
        let dir = tempfile::tempdir().unwrap();
        (conn, store, machine, dir)
    }

    async fn store_session(store: &SessionStore, sid: SessionId, state: SessionState) {
        store
            .store_session(&SessionRecord {
                session_id: sid,
                state,
                created_at: Utc::now(),
                access_token_hash: "hash".to_string(),
                config: SessionConfig {
                    rolling_correction: RollingCorrectionConfig::default(),
                    progressive_offline_quality: false,
                },
            })
            .await
            .unwrap();
    }

    fn raw_path(dir: &tempfile::TempDir, sid: SessionId) -> PathBuf {
        dir.path()
            .join("live")
            .join(sid.to_string())
            .join("recording.raw")
    }

    async fn write_recording(dir: &tempfile::TempDir, sid: SessionId, samples: &[f32]) {
        let path = raw_path(dir, sid);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        let raw: Vec<u8> = samples
            .iter()
            .flat_map(|s| ((s * 32_767.0) as i16).to_le_bytes())
            .collect();
        tokio::fs::write(&path, raw).await.unwrap();
    }

    async fn append_recording(dir: &tempfile::TempDir, sid: SessionId, samples: &[f32]) {
        use tokio::io::AsyncWriteExt;
        let path = raw_path(dir, sid);
        let raw: Vec<u8> = samples
            .iter()
            .flat_map(|s| ((s * 32_767.0) as i16).to_le_bytes())
            .collect();
        let mut f = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .await
            .unwrap();
        f.write_all(&raw).await.unwrap();
    }

    async fn cleanup_session(conn: &mut ConnectionManager, sid: SessionId) {
        for suffix in ["", ":handoff", ":job_id"] {
            let _: () = redis::cmd("DEL")
                .arg(format!("session:{sid}{suffix}"))
                .query_async(conn)
                .await
                .unwrap();
        }
    }

    async fn count_preprocess_for_job(conn: &mut ConnectionManager, job_id: &JobId) -> usize {
        let reply: redis::streams::StreamRangeReply = redis::cmd("XRANGE")
            .arg(Q_PREPROCESS)
            .arg("-")
            .arg("+")
            .query_async(conn)
            .await
            .unwrap();
        let needle = job_id.to_string();
        reply
            .ids
            .iter()
            .filter(|id| {
                id.get::<String>("data")
                    .is_some_and(|d| d.contains(&needle))
            })
            .count()
    }

    async fn job_field(
        conn: &mut ConnectionManager,
        job_id: &JobId,
        field: &str,
    ) -> Option<String> {
        redis::cmd("HGET")
            .arg(job_key(job_id))
            .arg(field)
            .query_async::<_, Option<String>>(conn)
            .await
            .unwrap()
    }

    fn sine(count: usize) -> Vec<f32> {
        (0..count).map(|i| (i as f32 * 0.3).sin() * 0.5).collect()
    }

    #[test]
    fn raw_pcm_to_f32_converts_little_endian_i16() {
        let raw = [0x00, 0x80, 0xff, 0x7f]; // -32768, 32767
        let samples = raw_pcm_to_f32(&raw);
        assert_eq!(samples.len(), 2);
        assert!((samples[0] - (-1.0)).abs() < f32::EPSILON);
        assert!((samples[1] - (32_767.0 / 32_768.0)).abs() < f32::EPSILON);
    }

    #[test]
    fn to_transcription_request_maps_all_fields() {
        let req = SubmitForProcessingRequest {
            num_speakers: Some(3),
            keyterms: Some(vec!["meeting".into()]),
            language: Some("en".into()),
            webhook_url: Some("https://example.com/hook".into()),
            escalation_width: Some(2),
            escalation_threshold: Some(0.8),
            snr_threshold: Some(10.0),
            qa_flag_threshold: Some(0.9),
            speaker_source: Some(SpeakerSource::InCluster {
                ids: Some(vec!["spk-1".into()]),
                enrollment_confidence_floor: None,
                enrollment_sample_cap: None,
            }),
        };
        let tr = to_transcription_request(&req, Path::new("/data/audio/recording.wav"));
        assert_eq!(tr.audio_path, "/data/audio/recording.wav");
        assert_eq!(
            tr.num_speakers,
            Some(SpeakerCountRange {
                min: Some(3),
                max: Some(3),
            })
        );
        assert_eq!(
            tr.keyterms,
            Some(vec![KeytermEntry::Plain("meeting".into())])
        );
        assert_eq!(tr.language, Some("en".into()));
        assert_eq!(tr.webhook_url, Some("https://example.com/hook".into()));
        assert_eq!(tr.escalation_width, Some(2));
        assert_eq!(tr.escalation_threshold, Some(0.8));
        assert_eq!(tr.snr_threshold, Some(10.0));
        assert_eq!(tr.qa_flag_threshold, Some(0.9));
        assert!(tr.speaker_source.is_some());
    }

    // --- Task 1: submit-for-processing endpoint tests ---

    #[tokio::test]
    async fn submit_closed_session_enqueues_immediately() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Closed).await;
        write_recording(&dir, sid, &sine(1600)).await;

        let req = SubmitForProcessingRequest {
            num_speakers: Some(2),
            keyterms: None,
            language: None,
            webhook_url: None,
            escalation_width: Some(1),
            escalation_threshold: None,
            snr_threshold: None,
            qa_flag_threshold: None,
            speaker_source: None,
        };
        let outcome =
            handle_submit_for_processing(sid, req, &store, &machine, &mut conn, dir.path())
                .await
                .unwrap();

        let job_id = match outcome {
            SubmitOutcome::QueuedImmediate { job_id } => job_id,
            other => panic!("expected QueuedImmediate, got {other:?}"),
        };
        assert_eq!(
            job_field(&mut conn, &job_id, "status").await.as_deref(),
            Some("pending")
        );
        assert_eq!(
            job_field(&mut conn, &job_id, "source").await.as_deref(),
            Some("live_session")
        );
        assert_eq!(
            job_field(&mut conn, &job_id, "session_id").await.as_deref(),
            Some(sid.to_string().as_str())
        );
        assert_eq!(count_preprocess_for_job(&mut conn, &job_id).await, 1);

        cleanup_session(&mut conn, sid).await;
        let _: () = redis::cmd("DEL")
            .arg(job_key(&job_id))
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn submit_open_session_preallocates_job() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();

        let job_id = match outcome {
            SubmitOutcome::QueuedAtClose { job_id } => job_id,
            other => panic!("expected QueuedAtClose, got {other:?}"),
        };
        let loaded = store.load_session(&sid).await.unwrap().unwrap();
        assert_eq!(loaded.state, SessionState::AwaitingCloseAndProcess);
        assert_eq!(
            count_preprocess_for_job(&mut conn, &job_id).await,
            0,
            "no enqueue while open"
        );

        let config: Option<String> = redis::cmd("GET")
            .arg(handoff_key(sid))
            .query_async(&mut conn)
            .await
            .unwrap();
        assert!(config.is_some(), "handoff config stored");

        cleanup_session(&mut conn, sid).await;
    }

    #[tokio::test]
    async fn submit_awaiting_close_and_process_is_idempotent() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;

        let first = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        let first_id = match first {
            SubmitOutcome::QueuedAtClose { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };

        let second = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        let second_id = match second {
            SubmitOutcome::AlreadyQueuedAtClose { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(first_id, second_id, "idempotent: same job_id");

        cleanup_session(&mut conn, sid).await;
    }

    #[tokio::test]
    async fn submit_already_submitted_returns_existing() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Submitted).await;
        let job_id = JobId::new();
        let _: () = redis::cmd("SET")
            .arg(job_id_key(sid))
            .arg(job_id.to_string())
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();

        assert_eq!(outcome, SubmitOutcome::AlreadySubmitted { job_id });
        cleanup_session(&mut conn, sid).await;
    }

    #[tokio::test]
    async fn submit_expired_session_returns_expired() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Expired).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(outcome, SubmitOutcome::SessionExpired);
        cleanup_session(&mut conn, sid).await;
    }

    #[tokio::test]
    async fn submit_not_found_returns_not_found() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(outcome, SubmitOutcome::SessionNotFound);
    }

    #[tokio::test]
    async fn submit_closed_no_recording_returns_missing() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Closed).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(outcome, SubmitOutcome::RecordingMissing);
        cleanup_session(&mut conn, sid).await;
    }

    #[tokio::test]
    async fn submit_closed_then_resubmit_idempotent() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Closed).await;
        write_recording(&dir, sid, &sine(1600)).await;

        let req = SubmitForProcessingRequest {
            num_speakers: None,
            keyterms: None,
            language: None,
            webhook_url: None,
            escalation_width: None,
            escalation_threshold: None,
            snr_threshold: None,
            qa_flag_threshold: None,
            speaker_source: None,
        };
        let first =
            handle_submit_for_processing(sid, req.clone(), &store, &machine, &mut conn, dir.path())
                .await
                .unwrap();
        let first_id = match first {
            SubmitOutcome::QueuedImmediate { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };

        let second =
            handle_submit_for_processing(sid, req, &store, &machine, &mut conn, dir.path())
                .await
                .unwrap();
        let second_id = match second {
            SubmitOutcome::AlreadySubmitted { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(first_id, second_id);
        assert_eq!(
            count_preprocess_for_job(&mut conn, &first_id).await,
            1,
            "exactly one enqueue"
        );

        cleanup_session(&mut conn, sid).await;
        let _: () = redis::cmd("DEL")
            .arg(job_key(&first_id))
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();
    }

    // --- Task 2: auto-fire on close tests ---

    #[tokio::test]
    async fn auto_fire_on_close_with_awaiting_session() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;
        write_recording(&dir, sid, &sine(1600)).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: Some(3),
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: Some(1),
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        let job_id = match outcome {
            SubmitOutcome::QueuedAtClose { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };

        let close = machine.close_session(sid).await.unwrap();
        assert_eq!(close, CloseOutcome::AwaitingHandoff);

        auto_fire_on_close(sid, &mut conn, dir.path())
            .await
            .unwrap();

        assert_eq!(
            job_field(&mut conn, &job_id, "status").await.as_deref(),
            Some("pending")
        );
        assert_eq!(count_preprocess_for_job(&mut conn, &job_id).await, 1);
        let loaded = store.load_session(&sid).await.unwrap().unwrap();
        assert_eq!(loaded.state, SessionState::Submitted);

        cleanup_session(&mut conn, sid).await;
        let _: () = redis::cmd("DEL")
            .arg(job_key(&job_id))
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn auto_fire_recording_file_path_correct() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;
        write_recording(&dir, sid, &sine(1600)).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        let job_id = match outcome {
            SubmitOutcome::QueuedAtClose { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };

        machine.close_session(sid).await.unwrap();
        auto_fire_on_close(sid, &mut conn, dir.path())
            .await
            .unwrap();

        let reply: redis::streams::StreamRangeReply = redis::cmd("XRANGE")
            .arg(Q_PREPROCESS)
            .arg("-")
            .arg("+")
            .query_async(&mut conn)
            .await
            .unwrap();
        let needle = job_id.to_string();
        let data = reply
            .ids
            .iter()
            .find(|id| {
                id.get::<String>("data")
                    .is_some_and(|d| d.contains(&needle))
            })
            .and_then(|id| id.get::<String>("data"))
            .unwrap();
        let msg: PreprocessMessage = serde_json::from_str(&data).unwrap();
        let expected = dir
            .path()
            .join("live")
            .join(sid.to_string())
            .join("recording.wav");
        assert_eq!(msg.audio_path, expected.to_string_lossy());

        cleanup_session(&mut conn, sid).await;
        let _: () = redis::cmd("DEL")
            .arg(job_key(&job_id))
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn no_auto_fire_without_submit() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;
        write_recording(&dir, sid, &sine(1600)).await;

        let close = machine.close_session(sid).await.unwrap();
        assert_eq!(
            close,
            CloseOutcome::Closed,
            "no handoff for unsubmitted session"
        );

        let loaded = store.load_session(&sid).await.unwrap().unwrap();
        assert_eq!(loaded.state, SessionState::Closed);
        let job_id: Option<String> = redis::cmd("GET")
            .arg(job_id_key(sid))
            .query_async(&mut conn)
            .await
            .unwrap();
        assert!(job_id.is_none(), "no job_id stored");

        cleanup_session(&mut conn, sid).await;
    }

    #[tokio::test]
    async fn auto_fire_all_audio_included() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;
        let pre = sine(1600);
        let post = sine(800);
        write_recording(&dir, sid, &pre).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        let job_id = match outcome {
            SubmitOutcome::QueuedAtClose { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };

        append_recording(&dir, sid, &post).await;

        machine.close_session(sid).await.unwrap();
        auto_fire_on_close(sid, &mut conn, dir.path())
            .await
            .unwrap();

        let wav_path = dir
            .path()
            .join("live")
            .join(sid.to_string())
            .join("recording.wav");
        let audio = sap_audio::io::read_audio(&wav_path).unwrap();
        assert_eq!(
            audio.samples.len(),
            pre.len() + post.len(),
            "all audio included"
        );

        cleanup_session(&mut conn, sid).await;
        let _: () = redis::cmd("DEL")
            .arg(job_key(&job_id))
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn race_condition_double_close_single_fire() {
        let (mut conn, store, machine, dir) = setup().await;
        let sid = SessionId::new();
        store_session(&store, sid, SessionState::Open).await;
        write_recording(&dir, sid, &sine(1600)).await;

        let outcome = handle_submit_for_processing(
            sid,
            SubmitForProcessingRequest {
                num_speakers: None,
                keyterms: None,
                language: None,
                webhook_url: None,
                escalation_width: None,
                escalation_threshold: None,
                snr_threshold: None,
                qa_flag_threshold: None,
                speaker_source: None,
            },
            &store,
            &machine,
            &mut conn,
            dir.path(),
        )
        .await
        .unwrap();
        let job_id = match outcome {
            SubmitOutcome::QueuedAtClose { job_id } => job_id,
            other => panic!("unexpected {other:?}"),
        };

        // Two concurrent close attempts.
        let (r1, r2) = tokio::join!(machine.close_session(sid), machine.close_session(sid));
        let outcomes = [r1.unwrap(), r2.unwrap()];
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| **o == CloseOutcome::AwaitingHandoff)
                .count(),
            1,
            "exactly one close wins the handoff"
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| **o == CloseOutcome::NoOp)
                .count(),
            1,
            "the other close is a no-op"
        );

        auto_fire_on_close(sid, &mut conn, dir.path())
            .await
            .unwrap();
        assert_eq!(
            count_preprocess_for_job(&mut conn, &job_id).await,
            1,
            "exactly one fire"
        );

        cleanup_session(&mut conn, sid).await;
        let _: () = redis::cmd("DEL")
            .arg(job_key(&job_id))
            .query_async::<_, ()>(&mut conn)
            .await
            .unwrap();
    }
}
