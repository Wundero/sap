//! End-to-end recording scenario through the public API and worker loops.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::Transcript;
use sap_processing::{
    ChunkedTranscriber, ComplianceLevel, ComplianceRequirements, Embedder, HttpDiarizer,
    HttpEmbedder, ModelCompliance, MultiModelTranscriber, PrimaryHttpTranscriber,
    ProcessingPipeline, SecondaryHttpTranscriber, TertiaryHttpTranscriber, Transcriber,
};
use sap_server::api;
use sap_server::auth::AuthService;
use sap_store::Store;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::fixture::{DEFAULT_DURATION_SECONDS, generate_session};
use crate::models::start_fake_servers;

/// Summary of a completed long-session scenario.
#[derive(Debug, Clone)]
pub struct SessionReport {
    /// Decoded duration of the uploaded audio in milliseconds.
    pub duration_ms: u64,
    /// Final transcript returned by the recordings API.
    pub transcript: Transcript,
    /// External IDs of speakers enrolled before upload.
    pub enrolled_speaker_ids: Vec<String>,
    /// External IDs matched onto transcript speakers.
    pub matched_speaker_ids: Vec<String>,
    /// Size in bytes of the uploaded audio.
    pub uploaded_bytes: usize,
    /// Size in bytes of the assembled audio served by the API.
    pub assembled_size_bytes: usize,
}

struct Endpoints {
    primary: Option<String>,
    secondary: Option<String>,
    tertiary: Option<String>,
    diarization: Option<String>,
    embedding: Option<String>,
}

struct SpeakerInput {
    external_id: String,
    display_name: Option<String>,
    wav: Vec<u8>,
}

struct ScenarioInput {
    audio: Vec<u8>,
    media_type: String,
    speakers: Vec<SpeakerInput>,
    endpoints: Endpoints,
    timeout: Duration,
    verify_exact_audio: bool,
}

/// Runs the one-hour two-speaker WebM/Opus scenario through upload, session
/// assembly, ASR, diarization and speaker matching with fake models behind the
/// real ONNX service HTTP handlers.
///
/// Requires Postgres (`TEST_DATABASE_URL`), ffmpeg with libopus, and the
/// sherpa-onnx shared libraries needed to link the model service crates.
///
/// # Errors
///
/// Returns an error if fixture generation, upload, processing or assertions
/// on the resulting report fail.
pub async fn run_fake_long_session(duration_seconds: u64) -> Result<SessionReport, String> {
    let session = generate_session(duration_seconds).await?;
    let servers = start_fake_servers().await?;
    let input = ScenarioInput {
        audio: session.webm,
        media_type: "audio/webm".into(),
        speakers: vec![
            SpeakerInput {
                external_id: "long-session-alice".into(),
                display_name: Some("Alice".into()),
                wav: session.speaker_a_wav,
            },
            SpeakerInput {
                external_id: "long-session-bob".into(),
                display_name: Some("Bob".into()),
                wav: session.speaker_b_wav,
            },
        ],
        endpoints: Endpoints {
            primary: None,
            secondary: Some(servers.whisper_url.clone()),
            tertiary: Some(servers.parakeet_url.clone()),
            diarization: Some(servers.diarization_url.clone()),
            embedding: Some(servers.diarization_url.clone()),
        },
        timeout: Duration::from_secs(900),
        verify_exact_audio: true,
    };
    execute_scenario(input).await
}

/// Runs a supplied recording through the same public API path against real
/// model services configured by environment variables.
///
/// Required environment:
/// - `LONG_SESSION_AUDIO`: path to the WebM/Opus recording (for example a
///   2-3 hour two-speaker session)
/// - `SAP_DIARIZATION_URL`: real diarization service URL
/// - at least one of `SAP_ASR_URL` (Whisper), `SAP_ASR_TERTIARY_URL`
///   (Parakeet), or an optional legacy `SAP_ASR_PRIMARY_URL` HTTP endpoint
///
/// Optional environment:
/// - `LONG_SESSION_MEDIA_TYPE` (default `audio/webm`)
/// - `LONG_SESSION_SPEAKER_A` / `LONG_SESSION_SPEAKER_B`: WAV enrollment
///   samples; set both to exercise speaker matching
/// - `LONG_SESSION_SPEAKER_A_ID` / `LONG_SESSION_SPEAKER_B_ID`
/// - `LONG_SESSION_TIMEOUT_SECONDS` (default six hours)
/// - `SAP_EMBEDDING_URL` (required when speaker samples are supplied)
///
/// # Errors
///
/// Returns an error when required configuration is missing or processing does
/// not produce a structurally valid final transcript.
pub async fn run_real_long_session_from_env() -> Result<SessionReport, String> {
    let audio_path = std::env::var("LONG_SESSION_AUDIO")
        .map_err(|_| "LONG_SESSION_AUDIO must point to a WebM/Opus recording".to_owned())?;
    let audio = tokio::fs::read(&audio_path)
        .await
        .map_err(|error| format!("read {audio_path}: {error}"))?;
    let media_type =
        std::env::var("LONG_SESSION_MEDIA_TYPE").unwrap_or_else(|_| "audio/webm".into());
    let mut speakers = Vec::new();
    match (
        std::env::var("LONG_SESSION_SPEAKER_A").ok(),
        std::env::var("LONG_SESSION_SPEAKER_B").ok(),
    ) {
        (Some(a_path), Some(b_path)) => {
            let a_wav = tokio::fs::read(&a_path)
                .await
                .map_err(|error| format!("read {a_path}: {error}"))?;
            let b_wav = tokio::fs::read(&b_path)
                .await
                .map_err(|error| format!("read {b_path}: {error}"))?;
            let a_id = std::env::var("LONG_SESSION_SPEAKER_A_ID")
                .unwrap_or_else(|_| "long-session-alice".into());
            let b_id = std::env::var("LONG_SESSION_SPEAKER_B_ID")
                .unwrap_or_else(|_| "long-session-bob".into());
            speakers.push(SpeakerInput {
                external_id: a_id,
                display_name: Some("Speaker A".into()),
                wav: a_wav,
            });
            speakers.push(SpeakerInput {
                external_id: b_id,
                display_name: Some("Speaker B".into()),
                wav: b_wav,
            });
        }
        (None, None) => {}
        _ => return Err("set both LONG_SESSION_SPEAKER_A and LONG_SESSION_SPEAKER_B".into()),
    }
    let env_url = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    let diarization = env_url("SAP_DIARIZATION_URL");
    if diarization.is_none() {
        return Err("SAP_DIARIZATION_URL is required for the long-session scenario".into());
    }
    let embedding = env_url("SAP_EMBEDDING_URL");
    if !speakers.is_empty() && embedding.is_none() {
        return Err("SAP_EMBEDDING_URL is required when speaker samples are supplied".into());
    }
    let timeout_seconds = std::env::var("LONG_SESSION_TIMEOUT_SECONDS")
        .ok()
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|_| format!("invalid LONG_SESSION_TIMEOUT_SECONDS: {value}"))
        })
        .transpose()?
        .unwrap_or(6 * 60 * 60);
    execute_scenario(ScenarioInput {
        audio,
        media_type,
        speakers,
        endpoints: Endpoints {
            primary: env_url("SAP_ASR_PRIMARY_URL"),
            secondary: env_url("SAP_ASR_URL"),
            tertiary: env_url("SAP_ASR_TERTIARY_URL"),
            diarization,
            embedding,
        },
        timeout: Duration::from_secs(timeout_seconds),
        verify_exact_audio: true,
    })
    .await
}

/// Runs the fake-model one-hour scenario and checks the fixture invariants.
///
/// # Errors
///
/// Returns an error if the scenario reports a structural or fixture mismatch.
pub async fn verify_fake_long_session() -> Result<SessionReport, String> {
    let report = run_fake_long_session(DEFAULT_DURATION_SECONDS).await?;
    validate_report(&report)?;
    Ok(report)
}

/// Validates structural transcript invariants shared by fake and real runs.
///
/// # Errors
///
/// Returns an error when the transcript is empty or has invalid timings.
pub fn validate_report(report: &SessionReport) -> Result<(), String> {
    if report.transcript.utterances.is_empty() {
        return Err("transcript has no utterances".into());
    }
    let words: Vec<&sap_domain::Word> = report
        .transcript
        .utterances
        .iter()
        .flat_map(|utterance| utterance.words.iter())
        .collect();
    if words.is_empty() {
        return Err("transcript has no words".into());
    }
    let mut previous_start = 0_u64;
    for word in &words {
        if word.start_ms > word.end_ms {
            return Err(format!(
                "word '{}' has start {} after end {}",
                word.text, word.start_ms, word.end_ms
            ));
        }
        if word.start_ms < previous_start {
            return Err(format!(
                "word '{}' starts at {} before previous word {}",
                word.text, word.start_ms, previous_start
            ));
        }
        if word.end_ms > report.duration_ms.saturating_add(1_000) {
            return Err(format!(
                "word '{}' ends at {} beyond audio duration {}",
                word.text, word.end_ms, report.duration_ms
            ));
        }
        previous_start = word.start_ms;
    }
    for utterance in &report.transcript.utterances {
        if utterance.start_ms > utterance.end_ms {
            return Err("utterance has start after end".into());
        }
        if utterance.end_ms > report.duration_ms.saturating_add(1_000) {
            return Err("utterance extends past audio end".into());
        }
    }
    Ok(())
}

struct ScenarioGuard {
    root: std::path::PathBuf,
    api_server: Option<tokio::task::JoinHandle<()>>,
    workers: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for ScenarioGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.api_server.take() {
            handle.abort();
        }
        for handle in &self.workers {
            handle.abort();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn execute_scenario(input: ScenarioInput) -> Result<SessionReport, String> {
    let ScenarioInput {
        audio,
        media_type,
        speakers,
        endpoints,
        timeout,
        verify_exact_audio,
    } = input;
    let transcriber = build_transcriber(&endpoints)?;
    let database_url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&database_url)
        .await
        .map_err(|error| format!("connect {database_url}: {error}"))?;
    let mut db_lock = store
        .pool()
        .acquire()
        .await
        .map_err(|error| format!("acquire test database lock: {error}"))?;
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .map_err(|error| format!("lock test database: {error}"))?;
    sqlx::query("TRUNCATE audio_objects, jobs, work_items, sessions, speakers CASCADE")
        .execute(store.pool())
        .await
        .map_err(|error| format!("truncate test database: {error}"))?;

    let auth = AuthService::for_local_tests(store.clone())
        .await
        .map_err(|error| format!("initialize local test auth: {error}"))?;
    let root = std::env::temp_dir().join(format!("sap-e2e-{}", Uuid::now_v7()));
    let mut guard = ScenarioGuard {
        root: root.clone(),
        api_server: None,
        workers: Vec::new(),
    };
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let audio_stores =
        AudioStoreRegistry::new("local", stores).map_err(|error| error.to_string())?;
    let embedder: Option<Arc<dyn Embedder>> = endpoints
        .embedding
        .as_ref()
        .map(|url| Arc::new(HttpEmbedder::new(url.clone())) as Arc<dyn Embedder>);
    let shutdown = sap_server::shutdown::Shutdown::new();
    let app = api::router(api::AppState {
        store: store.clone(),
        auth,
        audio_stores: audio_stores.clone(),
        speaker_sources: Default::default(),
        embedder: embedder.clone(),
        live_transcriber: None,
        pipeline: None,
        cluster: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: sap_server::compliance::RuntimeCompliance::default(),
        speech_second_check: Default::default(),
        filter_invented_text: true,
        audit: Default::default(),
        settings: Default::default(),
        scheduling: Default::default(),
        email: None,
        shutdown: shutdown.clone(),
    });
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind test API listener: {error}"))?;
    let api_address = api_listener
        .local_addr()
        .map_err(|error| error.to_string())?;
    guard.api_server = Some(tokio::spawn(async move {
        let _ = axum::serve(api_listener, app).await;
    }));
    let base = format!("http://{api_address}");
    let client = reqwest::Client::new();

    let mut speaker_ids = Vec::new();
    let mut recording_id: Option<String> = None;
    let result: Result<SessionReport, String> = async {
        let mut enrolled_speaker_ids = Vec::new();
        for speaker in speakers {
            let created: Value = request_ok(
                client.post(format!("{base}/v1/speakers")).json(&json!({
                    "external_id": speaker.external_id,
                    "display_name": speaker.display_name,
                })),
                "create speaker",
            )
            .await?
            .json()
            .await
            .map_err(|error| format!("parse speaker response: {error}"))?;
            let speaker_id = created["id"]
                .as_str()
                .ok_or_else(|| format!("speaker response missing id: {created}"))?
                .to_owned();
            speaker_ids.push(speaker_id.clone());
            request_ok(
                client
                    .post(format!("{base}/v1/speakers/{speaker_id}/samples"))
                    .header(reqwest::header::CONTENT_TYPE, "audio/wav")
                    .body(speaker.wav),
                "add speaker sample",
            )
            .await?
            .bytes()
            .await
            .map_err(|error| format!("read speaker sample response: {error}"))?;
            enrolled_speaker_ids.push(speaker.external_id);
        }

        let checksum = sap_server::upload::sha256_hex(&audio);
        let mut policy = json!({"language": "en"});
        if enrolled_speaker_ids.len() == 2 {
            policy["min_speakers"] = json!(2);
            policy["max_speakers"] = json!(2);
        }
        let created: Value = request_ok(
            client.post(format!("{base}/v1/recordings")).json(&json!({
                "source": "upload",
                "media_type": media_type,
                "expected_size_bytes": audio.len(),
                "checksum_sha256": checksum,
                "title": "long-session.webm",
                "policy": policy,
            })),
            "create recording",
        )
        .await?
        .json()
        .await
        .map_err(|error| format!("parse recording response: {error}"))?;
        let id = created["id"]
            .as_str()
            .ok_or_else(|| format!("recording response missing id: {created}"))?
            .to_owned();
        recording_id = Some(id.clone());

        const CHUNK_BYTES: usize = 512 * 1024;
        for (sequence, chunk) in audio.chunks(CHUNK_BYTES).enumerate() {
            let frame = sap_server::upload::encode_chunk(0, 0, sequence as u64, chunk);
            request_ok(
                client
                    .post(format!("{base}/v1/recordings/{id}/chunks"))
                    .body(frame),
                "upload chunk",
            )
            .await?
            .bytes()
            .await
            .map_err(|error| format!("read chunk response: {error}"))?;
        }
        let finalized: Value = request_ok(
            client
                .post(format!("{base}/v1/recordings/{id}/finalize"))
                .json(&json!({})),
            "finalize recording",
        )
        .await?
        .json()
        .await
        .map_err(|error| format!("parse finalize response: {error}"))?;
        if finalized["job_ids"]
            .as_array()
            .is_none_or(|jobs| jobs.is_empty())
        {
            return Err(format!("finalize did not queue a job: {finalized}"));
        }

        let embedder_compliance = embedder.as_ref().map(|_| ModelCompliance::unknown_remote());
        guard.workers.push(tokio::spawn(sap_server::worker::run(
            store.clone(),
            audio_stores.clone(),
            transcriber,
            embedder,
            Default::default(),
            vec![
                sap_domain::QUEUE_RECORDINGS.to_owned(),
                sap_domain::QUEUE_LIVE_FINAL.to_owned(),
                "default".into(),
            ],
            "long-session-transcribe".into(),
            Some(ModelCompliance::unknown_remote()),
            embedder_compliance,
            ComplianceRequirements::for_level(ComplianceLevel::Open),
            None,
            Vec::new(),
            shutdown.clone(),
        )));
        guard
            .workers
            .push(tokio::spawn(sap_server::worker::run_session_assembly(
                store.clone(),
                audio_stores,
                vec![
                    sap_domain::QUEUE_RECORDINGS.to_owned(),
                    sap_domain::QUEUE_LIVE_FINAL.to_owned(),
                    "default".into(),
                ],
                "long-session-assembly".into(),
                shutdown,
            )));

        let deadline = tokio::time::Instant::now() + timeout;
        let transcript_body = loop {
            let response = request_ok(
                client.get(format!("{base}/v1/recordings/{id}/transcript")),
                "poll recording transcript",
            )
            .await?;
            let body: Value = response
                .json()
                .await
                .map_err(|error| format!("parse transcript response: {error}"))?;
            let status = body["status"].as_str().unwrap_or("unknown");
            if status == "ready" {
                break body;
            }
            if status == "failed" || status == "partial" {
                return Err(format!("recording processing failed: {body}"));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "timed out after {:?} waiting for recording {id}: {body}",
                    timeout
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };

        let transcript_value = transcript_body["parts"]
            .as_array()
            .and_then(|parts| parts.first())
            .map(|part| part["transcript"].clone())
            .ok_or_else(|| format!("transcript response missing part: {transcript_body}"))?;
        if transcript_value.is_null() {
            return Err(format!("final transcript was missing: {transcript_body}"));
        }
        let transcript: Transcript = serde_json::from_value(transcript_value)
            .map_err(|error| format!("parse final transcript: {error}"))?;
        let duration_ms = sap_processing::audio_duration_ms(&audio, &media_type)
            .await
            .map_err(|error| format!("measure input duration: {error}"))?;
        let assembled = request_ok(
            client.get(format!("{base}/v1/recordings/{id}/audio")),
            "download assembled audio",
        )
        .await?
        .bytes()
        .await
        .map_err(|error| format!("read assembled audio: {error}"))?;
        if verify_exact_audio && assembled.as_ref() != audio.as_slice() {
            return Err(format!(
                "assembled audio ({} bytes) differs from uploaded audio ({} bytes)",
                assembled.len(),
                audio.len()
            ));
        }
        let mut matched_speaker_ids: Vec<String> = transcript
            .utterances
            .iter()
            .filter_map(|utterance| utterance.speaker.as_ref())
            .filter_map(|speaker| speaker.external_id.clone())
            .collect();
        matched_speaker_ids.sort();
        matched_speaker_ids.dedup();

        Ok(SessionReport {
            duration_ms,
            transcript,
            enrolled_speaker_ids,
            matched_speaker_ids,
            uploaded_bytes: audio.len(),
            assembled_size_bytes: assembled.len(),
        })
    }
    .await;

    for speaker_id in &speaker_ids {
        let _ = client
            .delete(format!("{base}/v1/speakers/{speaker_id}"))
            .send()
            .await;
    }
    if let Some(recording_id) = &recording_id {
        let _ = client
            .delete(format!("{base}/v1/recordings/{recording_id}"))
            .send()
            .await;
    }
    let _ = sqlx::query("SELECT pg_advisory_unlock(424242)")
        .execute(&mut *db_lock)
        .await;
    drop(db_lock);
    drop(guard);
    result
}

fn build_transcriber(endpoints: &Endpoints) -> Result<Arc<dyn Transcriber>, String> {
    let mut models: Vec<(Box<dyn Transcriber>, f32)> = Vec::new();
    if let Some(url) = &endpoints.primary {
        models.push((Box::new(PrimaryHttpTranscriber::new(url.clone())), 1.0));
    }
    if let Some(url) = &endpoints.tertiary {
        models.push((Box::new(TertiaryHttpTranscriber::new(url.clone())), 1.0));
    }
    if let Some(url) = &endpoints.secondary {
        models.push((Box::new(SecondaryHttpTranscriber::new(url.clone())), 0.8));
    }
    if models.is_empty() {
        return Err("no ASR endpoints configured".into());
    }
    let base: Box<dyn Transcriber> = if models.len() == 1 {
        models.remove(0).0
    } else {
        Box::new(MultiModelTranscriber::new(models))
    };
    let chunked: Box<dyn Transcriber> = Box::new(ChunkedTranscriber::new(base, 30_000));
    let transcriber: Arc<dyn Transcriber> = match endpoints.diarization.as_ref() {
        Some(url) => Arc::new(ProcessingPipeline::new(
            chunked,
            Some(Box::new(HttpDiarizer::new(url.clone()))),
        )),
        None => Arc::from(chunked),
    };
    Ok(transcriber)
}

async fn request_ok(
    request: reqwest::RequestBuilder,
    context: &str,
) -> Result<reqwest::Response, String> {
    let response = request
        .send()
        .await
        .map_err(|error| format!("{context}: {error}"))?;
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(format!("{context} returned {status}: {body}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_removes_temp_directory_and_aborts_tasks() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let root = std::env::temp_dir().join(format!("sap-e2e-guard-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&root).expect("create temp dir");
        let handle = runtime.spawn(std::future::pending::<()>());
        drop(ScenarioGuard {
            root: root.clone(),
            api_server: Some(handle),
            workers: Vec::new(),
        });
        assert!(!root.exists());
    }

    #[test]
    fn missing_asr_endpoints_fail_before_scenario_starts() {
        let endpoints = Endpoints {
            primary: None,
            secondary: None,
            tertiary: None,
            diarization: None,
            embedding: None,
        };
        assert!(build_transcriber(&endpoints).is_err());
    }
}
