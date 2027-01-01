//! End-to-end evaluation through the public `sap-server` API.
//!
//! This module checks readiness of the server, Postgres, and model services, then
//! uploads corpus recordings through the file-upload and live-session APIs. Results
//! are read back through the API and compared with reference words, language,
//! speakers, turns, and timing. Structural failures always fail.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::Response;
use sap_domain::{Transcript, TranscriptStatus, Utterance};
use sap_processing::{audio_duration_ms, decode_pcm16k, pcm16k_to_wav};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::capture::{DiarizationResult, RecordedTurn, SystemResult};
use crate::checks::CheckOutcome;
use crate::keyterms::{KeytermCondition, keyterm_entries};
use crate::manifest::{AllowedUse, Corpus, ExcludedItems, Item, ReferenceKind, Segment};
use crate::normalize::same_language;
use crate::runner::{
    EvaluationMode, LanguageMode, ModelConfig, ModelSpec, ModelStage, RunRecord, RunnerConfig,
};
use crate::score::score_item;

/// Default upload chunk payload size. Kept below axum's default 2 MiB body limit.
pub const DEFAULT_CHUNK_BYTES: usize = 512 * 1024;
/// Default maximum word error rate allowed for one recording.
pub const DEFAULT_MAX_WER: f64 = 0.25;
/// Default allowed timing difference between reference and output boundaries.
pub const DEFAULT_TIMING_MARGIN_MS: u64 = 2_000;
/// Default minimum overlap fraction for matched speaker turns.
pub const DEFAULT_TURN_OVERLAP: f64 = 0.5;
/// Default poll interval while waiting for processing.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 1_000;
/// Default per-recording timeout in seconds.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 14_400;

/// Pipeline stage or check that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum E2eStage {
    /// Service readiness check.
    Readiness,
    /// Local audio preparation or decoding.
    PrepareAudio,
    /// Recording creation request.
    CreateRecording,
    /// File chunk upload.
    UploadAudio,
    /// Live session streaming or close.
    LiveSession,
    /// Recording finalization request.
    Finalize,
    /// Session assembly into one audio object.
    Assembly,
    /// Model transcription.
    Transcription,
    /// Reading the result back through the API.
    Readback,
    /// Output transcript timestamp structure.
    Timing,
    /// Reference timing margin check.
    ReferenceTiming,
    /// Language check.
    Language,
    /// Word error rate check.
    Words,
    /// Speaker count check.
    SpeakerCount,
    /// Speaker turn check.
    SpeakerTurns,
    /// Enrolled speaker matching check.
    SpeakerMatching,
    /// Test-data cleanup.
    Cleanup,
}

impl std::fmt::Display for E2eStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Readiness => "readiness",
            Self::PrepareAudio => "prepare_audio",
            Self::CreateRecording => "create_recording",
            Self::UploadAudio => "upload_audio",
            Self::LiveSession => "live_session",
            Self::Finalize => "finalize",
            Self::Assembly => "assembly",
            Self::Transcription => "transcription",
            Self::Readback => "readback",
            Self::Timing => "timing",
            Self::ReferenceTiming => "reference_timing",
            Self::Language => "language",
            Self::Words => "words",
            Self::SpeakerCount => "speaker_count",
            Self::SpeakerTurns => "speaker_turns",
            Self::SpeakerMatching => "speaker_matching",
            Self::Cleanup => "cleanup",
        };
        formatter.write_str(value)
    }
}

/// One failed stage or check for a recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct E2eFailure {
    /// Failed stage.
    pub stage: E2eStage,
    /// Human-readable failure detail.
    pub message: String,
}

impl E2eFailure {
    fn new(stage: E2eStage, message: impl Into<String>) -> Self {
        Self {
            stage,
            message: message.into(),
        }
    }
}

/// Allowed margins for end-to-end comparisons.
#[derive(Debug, Clone, PartialEq)]
pub struct E2eMargins {
    /// Maximum allowed word error rate per recording.
    pub max_wer: f64,
    /// Allowed absolute difference between expected and observed speaker count.
    pub speaker_count_margin: u32,
    /// Allowed millisecond difference around reference turn timing.
    pub timing_margin_ms: u64,
    /// Minimum overlap fraction for a reference turn to count as matched.
    pub turn_overlap: f64,
}

impl Default for E2eMargins {
    fn default() -> Self {
        Self {
            max_wer: DEFAULT_MAX_WER,
            speaker_count_margin: 0,
            timing_margin_ms: DEFAULT_TIMING_MARGIN_MS,
            turn_overlap: DEFAULT_TURN_OVERLAP,
        }
    }
}

impl E2eMargins {
    fn validate(&self) -> Result<(), String> {
        if !self.max_wer.is_finite() || self.max_wer < 0.0 {
            return Err("--max-wer must be a non-negative finite number".into());
        }
        if !self.turn_overlap.is_finite() || !(0.0..=1.0).contains(&self.turn_overlap) {
            return Err("--turn-overlap must be between 0 and 1".into());
        }
        Ok(())
    }
}

/// Configuration for one end-to-end run.
#[derive(Debug, Clone)]
pub struct E2eConfig {
    /// Base URL of `sap-server`.
    pub server_url: String,
    /// Postgres URL checked for readiness.
    pub database_url: String,
    /// Optional API bearer token.
    pub api_key: Option<String>,
    /// Optional diarization service URL checked for readiness.
    pub diarization_url: Option<String>,
    /// Optional embedding service URL checked for readiness.
    pub embedding_url: Option<String>,
    /// Allowed comparison margins.
    pub margins: E2eMargins,
    /// Poll interval while waiting for recordings.
    pub poll_interval: Duration,
    /// Per-recording timeout.
    pub timeout: Duration,
    /// Chunk payload bytes used for upload and live frames.
    pub chunk_bytes: usize,
    /// Exercise live-session streaming.
    pub live_sessions: bool,
    /// Exercise a WebM/Opus variant.
    pub webm_opus: bool,
    /// Exercise speaker enrollment and matching.
    pub speaker_matching: bool,
    /// Optional speaker matching threshold policy override.
    pub speaker_match_threshold: Option<f32>,
    /// Fail instead of leaving out items not allowed for evaluation.
    pub strict_allowed_uses: bool,
}

impl E2eConfig {
    fn validate(&self) -> Result<(), String> {
        self.margins.validate()?;
        if self.chunk_bytes == 0 || self.chunk_bytes > 1_500_000 {
            return Err("--chunk-bytes must be between 1 and 1500000".into());
        }
        if self.poll_interval < Duration::from_millis(10) {
            return Err("--poll-interval-ms must be at least 10".into());
        }
        if self.timeout < Duration::from_secs(1) {
            return Err("--timeout-seconds must be at least 1".into());
        }
        if let Some(threshold) = self.speaker_match_threshold
            && (!threshold.is_finite() || !(0.0..=1.0).contains(&threshold))
        {
            return Err("--speaker-threshold must be between 0 and 1".into());
        }
        Ok(())
    }
}

impl Default for E2eConfig {
    fn default() -> Self {
        Self {
            server_url: "http://127.0.0.1:8080".into(),
            database_url: String::new(),
            api_key: None,
            diarization_url: None,
            embedding_url: None,
            margins: E2eMargins::default(),
            poll_interval: Duration::from_millis(DEFAULT_POLL_INTERVAL_MS),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECONDS),
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            live_sessions: true,
            webm_opus: true,
            speaker_matching: true,
            speaker_match_threshold: None,
            strict_allowed_uses: false,
        }
    }
}

/// Overall status of one recording scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingOutcome {
    /// All structural and quality checks passed.
    Passed,
    /// One or more structural or quality checks failed.
    Failed,
}

/// Report for one recording scenario.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingReport {
    /// Recording label, including item id and scenario.
    pub recording: String,
    /// Corpus item identifier.
    pub item_id: String,
    /// Transport or scenario kind (`upload`, `live`, `upload_variant`, `speaker_match`).
    pub transport: String,
    /// Whether the recording passed all checks.
    pub outcome: RecordingOutcome,
    /// Word error rate when scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer: Option<f64>,
    /// Named check outcomes.
    #[serde(default)]
    pub checks: Vec<CheckOutcome>,
    /// Failed stages or checks.
    #[serde(default)]
    pub failures: Vec<E2eFailure>,
}

/// Aggregated end-to-end report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E2eReport {
    /// Corpus version evaluated.
    pub corpus_version: String,
    /// System name saved in the run record.
    pub system: String,
    /// Recording reports in execution order.
    pub recordings: Vec<RecordingReport>,
    /// Scenarios skipped because the selected corpus had no matching metadata.
    #[serde(default)]
    pub skipped: Vec<String>,
    /// Cleanup failures recorded after all scenarios.
    #[serde(default)]
    pub cleanup_failures: Vec<E2eFailure>,
    /// Items left out by allowed-use checks applied to this run.
    #[serde(default)]
    pub excluded_by_allowed_uses: Vec<ExcludedItems>,
}

impl E2eReport {
    /// Returns all failed recording reports.
    #[must_use]
    pub fn failed_recordings(&self) -> Vec<&RecordingReport> {
        self.recordings
            .iter()
            .filter(|recording| recording.outcome == RecordingOutcome::Failed)
            .collect()
    }

    /// Returns all failure entries.
    #[must_use]
    pub fn failures(&self) -> Vec<(String, &E2eFailure)> {
        let mut failures = Vec::new();
        for recording in &self.recordings {
            for failure in &recording.failures {
                failures.push((recording.recording.clone(), failure));
            }
        }
        for failure in &self.cleanup_failures {
            failures.push(("cleanup".into(), failure));
        }
        failures
    }

    /// Renders a text report naming each failed recording and stage.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut output = format!(
            "End-to-end evaluation for corpus {} (system {})\n",
            self.corpus_version, self.system
        );
        let failures = self.failures();
        let passed = self
            .recordings
            .iter()
            .filter(|recording| recording.outcome == RecordingOutcome::Passed)
            .count();
        output.push_str(&format!(
            "{} recording(s) passed, {} failed, {} skipped\n",
            passed,
            self.failed_recordings().len() + usize::from(!self.cleanup_failures.is_empty()),
            self.skipped.len()
        ));
        for excluded in &self.excluded_by_allowed_uses {
            output.push_str(&format!("Filtered data: {}\n", excluded.message()));
        }
        for skipped in &self.skipped {
            output.push_str(&format!("SKIPPED {skipped}\n"));
        }
        for (recording, failure) in failures {
            output.push_str(&format!(
                "FAILED {recording} at {}: {}\n",
                failure.stage, failure.message
            ));
        }
        if self.failures().is_empty() {
            output.push_str("End-to-end evaluation passed.\n");
        }
        output
    }
}

/// Result of an end-to-end run.
#[derive(Debug, Clone)]
pub struct E2eOutcome {
    /// Detailed per-recording checks and failures.
    pub report: E2eReport,
    /// Saved run record compatible with `report`, `compare`, and acceptance checks.
    pub run: RunRecord,
}

/// Checks readiness of sap-server, Postgres, and the configured model services.
pub async fn check_readiness(config: &E2eConfig, models: &[ModelConfig]) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("cannot create readiness client: {error}"))?;
    let mut failures = Vec::new();
    let server = config.server_url.trim_end_matches('/');
    match get_readiness(&client, &format!("{server}/health"), None).await {
        Ok(()) => {}
        Err(error) => failures.push(format!("sap-server health: {error}")),
    }
    match get_readiness(
        &client,
        &format!("{server}/v1/recordings?limit=1"),
        config.api_key.as_deref(),
    )
    .await
    {
        Ok(()) => {}
        Err(error) => failures.push(format!("sap-server API: {error}")),
    }
    match check_postgres(&config.database_url).await {
        Ok(()) => {}
        Err(error) => failures.push(format!("postgres: {error}")),
    }
    for model in models {
        let url = format!("{}/health", model.url.trim_end_matches('/'));
        if let Err(error) = get_readiness(&client, &url, None).await {
            failures.push(format!("model {} health: {error}", model.name));
        }
    }
    for (name, url) in [
        ("diarization", config.diarization_url.as_deref()),
        ("embedding", config.embedding_url.as_deref()),
    ] {
        let Some(url) = url else {
            continue;
        };
        let url = format!("{}/health", url.trim_end_matches('/'));
        if let Err(error) = get_readiness(&client, &url, None).await {
            failures.push(format!("{name} service health: {error}"));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("readiness failed: {}", failures.join("; ")))
    }
}

async fn get_readiness(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
) -> Result<(), String> {
    let mut request = client.get(url);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("{url}: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url} returned {status}"));
    }
    Ok(())
}

async fn check_postgres(database_url: &str) -> Result<(), String> {
    let (host, port) = postgres_target(database_url)?;
    let address = (host.as_str(), port);
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect(address),
    )
    .await
    .map_err(|_| format!("timed out connecting to {host}:{port}"))?
    .map_err(|error| format!("cannot connect to {host}:{port}: {error}"))?;
    Ok(())
}

fn postgres_target(database_url: &str) -> Result<(String, u16), String> {
    if database_url.trim().is_empty() {
        return Err("database URL is required (pass --database-url or set DATABASE_URL)".into());
    }
    let url =
        url::Url::parse(database_url).map_err(|error| format!("invalid database URL: {error}"))?;
    if !matches!(url.scheme(), "postgres" | "postgresql") {
        return Err(format!(
            "database URL must use postgres:// or postgresql://, got {}://",
            url.scheme()
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| "database URL has no host".to_owned())?;
    let port = url.port().unwrap_or(5432);
    Ok((host.to_owned(), port))
}

/// Runs the end-to-end evaluation through the public API.
///
/// The server, Postgres, and model endpoints are checked before any test data is
/// created. All created recordings and enrolled speakers are deleted afterwards.
pub async fn run_e2e<F>(
    corpus: &Corpus,
    data_dir: impl AsRef<Path>,
    runner: &RunnerConfig,
    config: &E2eConfig,
    existing: Option<RunRecord>,
    mut on_progress: F,
) -> Result<E2eOutcome, String>
where
    F: FnMut(&RunRecord) -> Result<(), String>,
{
    runner.validate().map_err(|error| error.to_string())?;
    config.validate()?;
    let data_dir = data_dir.as_ref();
    let (corpus, excluded) = corpus
        .filter_allowed(AllowedUse::Evaluation, config.strict_allowed_uses)
        .map_err(|error| error.to_string())?;
    check_readiness(config, &runner.models).await?;
    let corpus = corpus
        .resolve_references(data_dir)
        .map_err(|error| error.to_string())?;
    let mut session = E2eSession::new(
        config,
        runner,
        &corpus,
        excluded.into_iter().collect(),
        existing,
    )?;
    let run_result = session
        .execute(&corpus, data_dir, runner, &mut on_progress)
        .await;
    let cleanup_failures = session.cleanup().await;
    session.report.cleanup_failures.extend(cleanup_failures);
    match run_result {
        Ok(()) => Ok(E2eOutcome {
            report: session.report,
            run: session.record,
        }),
        Err(error) => Err(error),
    }
}

#[derive(Debug)]
struct AttemptFailure {
    stage: E2eStage,
    message: String,
}

impl AttemptFailure {
    fn new(stage: E2eStage, message: impl Into<String>) -> Self {
        Self {
            stage,
            message: message.into(),
        }
    }

    fn into_failure(self) -> E2eFailure {
        E2eFailure::new(self.stage, self.message)
    }
}

struct AttemptSuccess {
    transcript: Transcript,
    text: String,
    wall_ms: u64,
    audio_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Upload,
    UploadKeytermOwn,
    UploadKeytermLong,
    Live,
    UploadVariant,
    SpeakerMatch,
}

impl Transport {
    fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::UploadKeytermOwn => "upload_keyterm_own",
            Self::UploadKeytermLong => "upload_keyterm_long",
            Self::Live => "live",
            Self::UploadVariant => "upload_variant",
            Self::SpeakerMatch => "speaker_match",
        }
    }
}

struct E2eSession {
    config: E2eConfig,
    client: ApiClient,
    run_id: String,
    system: String,
    record: RunRecord,
    report: E2eReport,
    created_recordings: Vec<String>,
    created_speakers: Vec<String>,
    temp_dir: PathBuf,
}

impl E2eSession {
    fn new(
        config: &E2eConfig,
        runner: &RunnerConfig,
        corpus: &Corpus,
        excluded: Vec<ExcludedItems>,
        existing: Option<RunRecord>,
    ) -> Result<Self, String> {
        let corpus_version = corpus.version.clone();
        let item_ids: Vec<String> = corpus.items.iter().map(|item| item.id.clone()).collect();
        let specs: Vec<ModelSpec> = runner.models.iter().map(ModelSpec::from).collect();
        let system = system_name(runner);
        let recorded_uses = corpus.recorded_uses();
        let record = match existing {
            Some(mut record) => {
                validate_resume(&record, &corpus_version, &item_ids, runner, &specs)?;
                let item_id_set: BTreeSet<&str> =
                    corpus.items.iter().map(|item| item.id.as_str()).collect();
                for items in record.systems.values_mut() {
                    items.retain(|item_id, _| item_id_set.contains(item_id.as_str()));
                }
                for items in record.diarization.values_mut() {
                    items.retain(|item_id, _| item_id_set.contains(item_id.as_str()));
                }
                for items in record.keyterm_results.values_mut() {
                    items.retain(|item_id, _| item_id_set.contains(item_id.as_str()));
                }
                record
                    .e2e_failed_items
                    .retain(|item_id| item_id_set.contains(item_id.as_str()));
                record
                    .e2e_failed_conditions
                    .retain(|item_id, _| item_id_set.contains(item_id.as_str()));
                record
                    .allowed_uses
                    .retain(|item_id, _| item_id_set.contains(item_id.as_str()));
                record.allowed_uses.extend(recorded_uses);
                record.excluded_by_allowed_uses.clear();
                record.excluded_by_allowed_uses.extend(excluded.clone());
                record.keyterm_policy = runner.keyterms.clone();
                if runner.stage == ModelStage::Asr {
                    record.systems.entry(system.clone()).or_default();
                } else {
                    record.diarization.entry(system.clone()).or_default();
                }
                record
            }
            None => RunRecord {
                corpus_version: corpus_version.clone(),
                corpus_commit: None,
                item_ids: item_ids.clone(),
                window_ms: runner.window_ms,
                settings: runner.settings.clone(),
                stage: runner.stage,
                mode: runner.mode,
                language_mode: runner.language_mode,
                hardware: None,
                peak_gpu_memory_mb: None,
                models: specs,
                allowed_uses: recorded_uses,
                excluded_by_allowed_uses: excluded.clone(),
                systems: if runner.stage == ModelStage::Asr {
                    BTreeMap::from([(system.clone(), BTreeMap::new())])
                } else {
                    BTreeMap::new()
                },
                e2e_failed_items: BTreeSet::new(),
                diarization: if runner.stage == ModelStage::Diarization {
                    BTreeMap::from([(system.clone(), BTreeMap::new())])
                } else {
                    BTreeMap::new()
                },
                keyterm_policy: runner.keyterms.clone(),
                keyterm_results: BTreeMap::new(),

                e2e_failed_conditions: BTreeMap::new(),
            },
        };
        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let temp_dir = std::env::temp_dir().join(format!("sap-e2e-{run_id}"));
        let client = ApiClient::new(config)?;
        Ok(Self {
            config: config.clone(),
            client,
            run_id,
            system: system.clone(),
            record,
            report: E2eReport {
                corpus_version,
                system,
                recordings: Vec::new(),
                skipped: Vec::new(),
                cleanup_failures: Vec::new(),
                excluded_by_allowed_uses: excluded,
            },
            created_recordings: Vec::new(),
            created_speakers: Vec::new(),
            temp_dir,
        })
    }

    async fn execute<F>(
        &mut self,
        corpus: &Corpus,
        data_dir: &Path,
        runner: &RunnerConfig,
        on_progress: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(&RunRecord) -> Result<(), String>,
    {
        let skip_asr = runner.stage == ModelStage::Diarization;
        for item in &corpus.items {
            let conditions: Vec<KeytermCondition> = if !skip_asr && item.keyterms.is_some() {
                vec![
                    KeytermCondition::None,
                    KeytermCondition::Own,
                    KeytermCondition::Long,
                ]
            } else {
                vec![KeytermCondition::None]
            };
            for condition in conditions {
                if self.condition_finished(&item.id, condition) {
                    continue;
                }
                let (label, transport) = match condition {
                    KeytermCondition::None => (format!("{} [upload]", item.id), Transport::Upload),
                    KeytermCondition::Own => (
                        format!("{} [upload:own]", item.id),
                        Transport::UploadKeytermOwn,
                    ),
                    KeytermCondition::Long => (
                        format!("{} [upload:long]", item.id),
                        Transport::UploadKeytermLong,
                    ),
                };
                let mut policy = policy_for(item, runner.language_mode);
                if let Some(entries) = keyterm_entries(item, condition, corpus, &runner.keyterms)
                    && let Ok(value) = serde_json::to_value(entries)
                    && let Some(object) = policy.as_object_mut()
                {
                    object.insert("keyterms".into(), value);
                }
                let result = self
                    .upload_attempt(
                        &label,
                        &data_dir.join(&item.audio.path),
                        &media_type_for(&item.audio.path, None),
                        policy,
                    )
                    .await;
                let (report, success) =
                    self.build_report(&label, item, transport, result, skip_asr, condition);
                self.save_item_result(item, &report, success.as_ref(), runner.stage, condition);
                self.report.recordings.push(report);
                on_progress(&self.record)?;
            }
        }

        self.run_live_scenarios(corpus, data_dir, runner).await?;
        self.run_webm_scenario(corpus, data_dir, runner).await?;
        self.run_speaker_scenario(corpus, data_dir, runner).await?;
        Ok(())
    }

    fn condition_finished(&self, item_id: &str, condition: KeytermCondition) -> bool {
        let failed_condition = self
            .record
            .e2e_failed_conditions
            .get(item_id)
            .is_some_and(|conditions| conditions.contains(&condition));
        let legacy_unattributed_failure = self.record.e2e_failed_items.contains(item_id)
            && !self.record.e2e_failed_conditions.contains_key(item_id);
        if failed_condition || legacy_unattributed_failure {
            return false;
        }
        match self.record.stage {
            ModelStage::Asr => self
                .record
                .keyterm_result(&self.system, item_id, condition)
                .is_some_and(SystemResult::is_usable),
            ModelStage::Diarization => {
                condition == KeytermCondition::None
                    && self
                        .record
                        .diarization
                        .get(&self.system)
                        .and_then(|items| items.get(item_id))
                        .is_some_and(DiarizationResult::is_usable)
            }
        }
    }

    fn save_item_result(
        &mut self,
        item: &Item,
        report: &RecordingReport,
        success: Option<&AttemptSuccess>,
        stage: ModelStage,
        condition: KeytermCondition,
    ) {
        let failure = report
            .failures
            .iter()
            .find(|failure| is_structural_stage(failure.stage));
        let error = failure.map(|failure| format!("{}: {}", failure.stage, failure.message));
        if report.failures.is_empty() {
            if let Some(conditions) = self.record.e2e_failed_conditions.get_mut(&item.id) {
                conditions.remove(&condition);
                if conditions.is_empty() {
                    self.record.e2e_failed_conditions.remove(&item.id);
                }
            }
            if !self.record.e2e_failed_conditions.contains_key(&item.id) {
                self.record.e2e_failed_items.remove(&item.id);
            }
        } else {
            self.record.e2e_failed_items.insert(item.id.clone());
            self.record
                .e2e_failed_conditions
                .entry(item.id.clone())
                .or_default()
                .insert(condition);
        }
        match stage {
            ModelStage::Asr => {
                let (transcript, chunks, wall_ms, audio_ms) = match success {
                    Some(success) => (
                        Some(success.text.clone()),
                        vec![captured_chunk(&success.transcript)],
                        Some(success.wall_ms),
                        Some(success.audio_ms),
                    ),
                    None => (None, Vec::new(), None, None),
                };
                let result = SystemResult {
                    transcript,
                    error,
                    chunks,
                    latency_ms: wall_ms,
                    audio_ms,
                };
                match condition {
                    KeytermCondition::None => {
                        self.record
                            .systems
                            .entry(self.system.clone())
                            .or_default()
                            .insert(item.id.clone(), result);
                    }
                    KeytermCondition::Own | KeytermCondition::Long => {
                        self.record
                            .keyterm_results
                            .entry(self.system.clone())
                            .or_default()
                            .entry(item.id.clone())
                            .or_default()
                            .insert(condition, result);
                    }
                }
            }
            ModelStage::Diarization => {
                let turns = success
                    .map(|success| {
                        success
                            .transcript
                            .utterances
                            .iter()
                            .filter_map(|utterance| {
                                let speaker = utterance.speaker.as_ref()?;
                                Some(RecordedTurn {
                                    start_ms: utterance.start_ms,
                                    end_ms: utterance.end_ms,
                                    speaker: speaker
                                        .external_id
                                        .clone()
                                        .unwrap_or_else(|| speaker.id.clone()),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let result = DiarizationResult {
                    turns,
                    error,
                    latency_ms: success.map(|success| success.wall_ms),
                    audio_ms: success.map(|success| success.audio_ms),
                };
                self.record
                    .diarization
                    .entry(self.system.clone())
                    .or_default()
                    .insert(item.id.clone(), result);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_report(
        &self,
        label: &str,
        item: &Item,
        transport: Transport,
        result: Result<AttemptSuccess, AttemptFailure>,
        skip_asr: bool,
        condition: KeytermCondition,
    ) -> (RecordingReport, Option<AttemptSuccess>) {
        match result {
            Err(failure) => (
                RecordingReport {
                    recording: label.to_owned(),
                    item_id: item.id.clone(),
                    transport: transport.as_str().to_owned(),
                    outcome: RecordingOutcome::Failed,
                    wer: None,
                    checks: Vec::new(),
                    failures: vec![failure.into_failure()],
                },
                None,
            ),
            Ok(success) => {
                let margins = if condition == KeytermCondition::None {
                    self.config.margins.clone()
                } else {
                    E2eMargins {
                        max_wer: f64::MAX,
                        ..self.config.margins.clone()
                    }
                };
                let evaluation = evaluate_transcript(
                    item,
                    &success.transcript,
                    &success.text,
                    success.audio_ms,
                    &margins,
                    skip_asr,
                );
                let outcome = if evaluation.failures.is_empty() {
                    RecordingOutcome::Passed
                } else {
                    RecordingOutcome::Failed
                };
                (
                    RecordingReport {
                        recording: label.to_owned(),
                        item_id: item.id.clone(),
                        transport: transport.as_str().to_owned(),
                        outcome,
                        wer: evaluation.wer,
                        checks: evaluation.checks,
                        failures: evaluation.failures,
                    },
                    Some(success),
                )
            }
        }
    }

    async fn upload_attempt(
        &mut self,
        label: &str,
        path: &Path,
        media_type: &str,
        policy: Value,
    ) -> Result<AttemptSuccess, AttemptFailure> {
        let started = Instant::now();
        let metadata = tokio::fs::metadata(path)
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::PrepareAudio, format!("{error}")))?;
        let size = i64::try_from(metadata.len()).map_err(|_| {
            AttemptFailure::new(E2eStage::PrepareAudio, "audio file is too large".to_owned())
        })?;
        let checksum = sha256_file(path).await.map_err(|error| {
            AttemptFailure::new(E2eStage::PrepareAudio, format!("checksum failed: {error}"))
        })?;
        let duration_ms = audio_duration_ms_path(path, media_type)
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::PrepareAudio, error))?;
        let created = self
            .client
            .post_json(
                "/v1/recordings",
                &json!({
                    "source": "upload",
                    "title": format!("sap-e2e-{}-{label}", self.run_id),
                    "media_type": media_type,
                    "expected_size_bytes": size,
                    "checksum_sha256": checksum,
                    "policy": policy_with_run_marker(policy, &self.run_id),
                }),
            )
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::CreateRecording, error))?;
        let id = created["id"]
            .as_str()
            .ok_or_else(|| AttemptFailure::new(E2eStage::CreateRecording, "response has no id"))?
            .to_owned();
        self.created_recordings.push(id.clone());
        self.upload_chunks(&id, path)
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::UploadAudio, error))?;
        self.client
            .post_json(
                &format!("/v1/recordings/{id}/finalize"),
                &json!({"checksum_sha256": checksum}),
            )
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::Finalize, error))?;
        let transcript = self.wait_and_read(&id).await?;
        let text = extract_text(&transcript);
        let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(AttemptSuccess {
            transcript,
            text,
            wall_ms,
            audio_ms: duration_ms,
        })
    }

    async fn upload_chunks(&self, id: &str, path: &Path) -> Result<(), String> {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|error| format!("open audio: {error}"))?;
        let mut buffer = vec![0_u8; self.config.chunk_bytes];
        let mut sequence = 0_u64;
        loop {
            let mut filled = 0;
            while filled < buffer.len() {
                let read = file
                    .read(&mut buffer[filled..])
                    .await
                    .map_err(|error| format!("read audio: {error}"))?;
                if read == 0 {
                    break;
                }
                filled += read;
            }
            if filled == 0 {
                break;
            }
            let frame = encode_chunk(0, 0, sequence, &buffer[..filled]);
            let ack = self
                .client
                .post_bytes(
                    &format!("/v1/recordings/{id}/chunks"),
                    frame,
                    "application/octet-stream",
                )
                .await?;
            let watermark = ack["watermark"].as_u64();
            if watermark.is_some_and(|watermark| watermark < sequence + 1) {
                return Err(format!(
                    "chunk {sequence} acknowledged only to watermark {}",
                    watermark.unwrap_or(0)
                ));
            }
            sequence += 1;
        }
        if sequence == 0 {
            return Err("audio file is empty".into());
        }
        Ok(())
    }

    async fn run_live_scenarios(
        &mut self,
        corpus: &Corpus,
        data_dir: &Path,
        runner: &RunnerConfig,
    ) -> Result<(), String> {
        if !self.config.live_sessions {
            self.report
                .skipped
                .push("live sessions disabled by configuration".into());
            return Ok(());
        }
        let quick: BTreeSet<&str> = corpus
            .subsets
            .get("quick")
            .map(|ids| ids.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let mut live_items: Vec<&Item> = if quick.is_empty() {
            Vec::new()
        } else {
            corpus
                .items
                .iter()
                .filter(|item| quick.contains(item.id.as_str()))
                .collect()
        };
        if live_items.is_empty() {
            live_items.extend(corpus.items.iter().take(1));
        }
        let skip_asr = runner.stage == ModelStage::Diarization;
        for item in live_items {
            let label = format!("{} [live]", item.id);
            let path = data_dir.join(&item.audio.path);
            let media_type = media_type_for(&item.audio.path, None);
            let result = self
                .live_attempt(&label, &path, &media_type, item, runner.language_mode)
                .await;
            let (report, _) = self.build_report(
                &label,
                item,
                Transport::Live,
                result,
                skip_asr,
                KeytermCondition::None,
            );
            self.report.recordings.push(report);
        }
        Ok(())
    }

    async fn live_attempt(
        &mut self,
        label: &str,
        path: &Path,
        media_type: &str,
        item: &Item,
        language_mode: LanguageMode,
    ) -> Result<AttemptSuccess, AttemptFailure> {
        let started = Instant::now();
        let duration_ms = audio_duration_ms_path(path, media_type)
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::PrepareAudio, error))?;
        let policy = policy_with_run_marker(policy_for(item, language_mode), &self.run_id);
        let created = self
            .client
            .post_json(
                "/v1/sessions",
                &json!({
                    "draft_mode": "client",
                    "media_type": media_type,
                    "policy": policy,
                }),
            )
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::CreateRecording, error))?;
        let session_id = created["id"]
            .as_str()
            .ok_or_else(|| AttemptFailure::new(E2eStage::CreateRecording, "session has no id"))?
            .to_owned();
        let recording_id = created["recording_id"]
            .as_str()
            .ok_or_else(|| {
                AttemptFailure::new(E2eStage::CreateRecording, "session has no recording_id")
            })?
            .to_owned();
        self.created_recordings.push(recording_id.clone());
        let ws_url = self.websocket_url(&format!("/v1/sessions/{session_id}/stream"));
        self.stream_live(&ws_url, label, path).await?;
        let transcript = self.wait_and_read(&recording_id).await?;
        let text = extract_text(&transcript);
        let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(AttemptSuccess {
            transcript,
            text,
            wall_ms,
            audio_ms: duration_ms,
        })
    }

    fn websocket_url(&self, path: &str) -> String {
        let base = self.config.server_url.trim_end_matches('/');
        let joined = format!("{base}{path}");
        if let Ok(mut url) = url::Url::parse(&joined) {
            let scheme = match url.scheme() {
                "https" => "wss",
                _ => "ws",
            };
            let _ = url.set_scheme(scheme);
            url.to_string()
        } else {
            joined
        }
    }

    async fn stream_live(
        &mut self,
        url: &str,
        label: &str,
        path: &Path,
    ) -> Result<(), AttemptFailure> {
        let mut request = url
            .into_client_request()
            .map_err(|error| AttemptFailure::new(E2eStage::LiveSession, error.to_string()))?;
        if let Some(key) = &self.config.api_key {
            let value = format!("Bearer {key}");
            let value = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&value)
                .map_err(|error| AttemptFailure::new(E2eStage::LiveSession, error.to_string()))?;
            request.headers_mut().insert("authorization", value);
        }
        let (mut socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::LiveSession, error.to_string()))?;
        wait_until_snapshot(&mut socket).await?;
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::PrepareAudio, error.to_string()))?;
        let mut buffer = vec![0_u8; self.config.chunk_bytes];
        let mut sequence = 0_u64;
        loop {
            let mut filled = 0;
            while filled < buffer.len() {
                let read = file.read(&mut buffer[filled..]).await.map_err(|error| {
                    AttemptFailure::new(E2eStage::LiveSession, error.to_string())
                })?;
                if read == 0 {
                    break;
                }
                filled += read;
            }
            if filled == 0 {
                break;
            }
            let frame = encode_chunk(0, 0, sequence, &buffer[..filled]);
            socket
                .send(Message::Binary(frame.into()))
                .await
                .map_err(|error| AttemptFailure::new(E2eStage::LiveSession, error.to_string()))?;
            wait_for_ack(&mut socket, sequence).await?;
            sequence += 1;
        }
        if sequence == 0 {
            return Err(AttemptFailure::new(
                E2eStage::PrepareAudio,
                "audio file is empty",
            ));
        }
        socket
            .send(Message::Text(json!({"type": "close"}).to_string().into()))
            .await
            .map_err(|error| AttemptFailure::new(E2eStage::LiveSession, error.to_string()))?;
        wait_for_closed(&mut socket).await?;
        let _ = label;
        let _ = socket.close(None).await;
        Ok(())
    }

    async fn wait_and_read(&self, recording_id: &str) -> Result<Transcript, AttemptFailure> {
        let deadline = tokio::time::Instant::now() + self.config.timeout;
        loop {
            let value = self
                .client
                .get_json(&format!("/v1/recordings/{recording_id}"))
                .await
                .map_err(|error| AttemptFailure::new(E2eStage::Readback, error))?;
            let status = value["status"].as_str().unwrap_or_default();
            match status {
                "ready" => {
                    self.client
                        .check_audio(&format!("/v1/recordings/{recording_id}/audio"))
                        .await
                        .map_err(|error| AttemptFailure::new(E2eStage::Readback, error))?;
                    let transcript = self
                        .client
                        .get_json(&format!("/v1/recordings/{recording_id}/transcript"))
                        .await
                        .map_err(|error| AttemptFailure::new(E2eStage::Readback, error))?;
                    return transcript_from_response(&transcript)
                        .map_err(|error| AttemptFailure::new(E2eStage::Transcription, error));
                }
                "failed" | "partial" => {
                    let (stage, message) = failure_from_snapshot(&value);
                    return Err(AttemptFailure::new(stage, message));
                }
                "processing" | "uploading" | "recording" | "awaiting_upload" => {}
                other => {
                    return Err(AttemptFailure::new(
                        E2eStage::Readback,
                        format!("recording has unexpected status {other:?}"),
                    ));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let stage = timeout_stage_from_snapshot(&value);
                return Err(AttemptFailure::new(
                    stage,
                    format!(
                        "timed out after {}s waiting for recording {recording_id} (status {status:?})",
                        self.config.timeout.as_secs()
                    ),
                ));
            }
            tokio::time::sleep(self.config.poll_interval).await;
        }
    }

    async fn run_webm_scenario(
        &mut self,
        corpus: &Corpus,
        data_dir: &Path,
        runner: &RunnerConfig,
    ) -> Result<(), String> {
        if !self.config.webm_opus {
            self.report
                .skipped
                .push("WebM/Opus scenario disabled by configuration".into());
            return Ok(());
        }
        let quick: BTreeSet<&str> = corpus
            .subsets
            .get("quick")
            .map(|ids| ids.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let mut ordered: Vec<&Item> = corpus.items.iter().collect();
        ordered.sort_by_key(|item| {
            (
                !quick.contains(item.id.as_str()),
                item.tags.length.as_deref() == Some("long"),
            )
        });
        let variant = ordered.iter().find_map(|item| {
            item.audio.variants.iter().find_map(|(name, variant)| {
                (name == "webm_opus"
                    || variant.format.as_deref() == Some("webm_opus")
                    || name.contains("webm")
                    || variant.path.ends_with(".webm"))
                .then_some((*item, variant))
            })
        });
        let Some(first) = ordered.first().copied() else {
            return Ok(());
        };
        let (item, path, media_type) = if let Some((item, variant)) = variant {
            let media_type = media_type_for(
                &variant.path,
                variant.format.as_deref().or(Some("webm_opus")),
            );
            (item, data_dir.join(&variant.path), media_type)
        } else {
            let source = data_dir.join(&first.audio.path);
            let destination = self.temp_dir.join(format!("{}.webm", first.id));
            match convert_to_webm(&source, &destination).await {
                Ok(()) => (first, destination, "audio/webm".to_owned()),
                Err(error) => {
                    let label = format!("{} [webm_opus]", first.id);
                    self.report.recordings.push(RecordingReport {
                        recording: label,
                        item_id: first.id.clone(),
                        transport: Transport::UploadVariant.as_str().to_owned(),
                        outcome: RecordingOutcome::Failed,
                        wer: None,
                        checks: Vec::new(),
                        failures: vec![E2eFailure::new(E2eStage::PrepareAudio, error)],
                    });
                    return Ok(());
                }
            }
        };
        let skip_asr = runner.stage == ModelStage::Diarization;
        let label = format!("{} [webm_opus]", item.id);
        let result = self
            .upload_attempt(
                &label,
                &path,
                &media_type,
                policy_for(item, runner.language_mode),
            )
            .await;
        let (report, _) = self.build_report(
            &label,
            item,
            Transport::UploadVariant,
            result,
            skip_asr,
            KeytermCondition::None,
        );
        self.report.recordings.push(report);
        Ok(())
    }

    async fn run_speaker_scenario(
        &mut self,
        corpus: &Corpus,
        data_dir: &Path,
        runner: &RunnerConfig,
    ) -> Result<(), String> {
        if !self.config.speaker_matching {
            self.report
                .skipped
                .push("speaker matching disabled by configuration".into());
            return Ok(());
        }
        let quick: BTreeSet<&str> = corpus
            .subsets
            .get("quick")
            .map(|ids| ids.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let mut ordered: Vec<&Item> = corpus.items.iter().collect();
        ordered.sort_by_key(|item| {
            (
                !quick.contains(item.id.as_str()),
                item.tags.length.as_deref() == Some("long"),
            )
        });
        let Some(item) = ordered.into_iter().find(|item| is_speaker_match_item(item)) else {
            self.report.skipped.push(
                "speaker matching: no selected item has timed turns with at least two speakers"
                    .into(),
            );
            return Ok(());
        };
        let label = format!("{} [speaker match]", item.id);
        let path = data_dir.join(&item.audio.path);
        let media_type = media_type_for(&item.audio.path, None);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) => {
                self.report.recordings.push(RecordingReport {
                    recording: label,
                    item_id: item.id.clone(),
                    transport: Transport::SpeakerMatch.as_str().to_owned(),
                    outcome: RecordingOutcome::Failed,
                    wer: None,
                    checks: Vec::new(),
                    failures: vec![E2eFailure::new(
                        E2eStage::PrepareAudio,
                        format!("cannot read audio: {error}"),
                    )],
                });
                return Ok(());
            }
        };
        let pcm = match decode_pcm16k(&bytes, &media_type).await {
            Ok(pcm) => pcm,
            Err(error) => {
                self.report.recordings.push(RecordingReport {
                    recording: label,
                    item_id: item.id.clone(),
                    transport: Transport::SpeakerMatch.as_str().to_owned(),
                    outcome: RecordingOutcome::Failed,
                    wer: None,
                    checks: Vec::new(),
                    failures: vec![E2eFailure::new(
                        E2eStage::PrepareAudio,
                        format!("cannot decode audio for speaker samples: {error}"),
                    )],
                });
                return Ok(());
            }
        };
        let turns = reference_speaker_turns(item);
        let mut mapping = BTreeMap::new();
        for (index, (speaker, ranges)) in turns.iter().enumerate() {
            let Some((start_ms, end_ms)) = ranges
                .iter()
                .map(|&(start, end)| (start.min(end), end.max(start)))
                .max_by_key(|&(start, end)| end.saturating_sub(start))
            else {
                continue;
            };
            let end_ms = end_ms.min(start_ms.saturating_add(10_000));
            let start = usize::try_from(start_ms * 16).unwrap_or(usize::MAX);
            let end = usize::try_from(end_ms * 16)
                .unwrap_or(usize::MAX)
                .min(pcm.len());
            if start >= end {
                continue;
            }
            let sample = match pcm16k_to_wav(&pcm[start..end]) {
                Ok(sample) => sample,
                Err(error) => {
                    self.report.recordings.push(RecordingReport {
                        recording: label,
                        item_id: item.id.clone(),
                        transport: Transport::SpeakerMatch.as_str().to_owned(),
                        outcome: RecordingOutcome::Failed,
                        wer: None,
                        checks: Vec::new(),
                        failures: vec![E2eFailure::new(
                            E2eStage::SpeakerMatching,
                            format!("cannot encode speaker sample: {error}"),
                        )],
                    });
                    return Ok(());
                }
            };
            let external_id = format!("sap-e2e-{}-{}-{index}", self.run_id, sanitize_id(&item.id));
            let speaker_label = (*speaker).to_owned();
            let speaker_response = match self
                .client
                .post_json(
                    "/v1/speakers",
                    &json!({
                        "external_id": external_id,
                        "display_name": format!("{speaker_label} ({})", item.id),
                    }),
                )
                .await
            {
                Ok(speaker) => speaker,
                Err(error) => {
                    self.report.recordings.push(RecordingReport {
                        recording: label,
                        item_id: item.id.clone(),
                        transport: Transport::SpeakerMatch.as_str().to_owned(),
                        outcome: RecordingOutcome::Failed,
                        wer: None,
                        checks: Vec::new(),
                        failures: vec![E2eFailure::new(
                            E2eStage::SpeakerMatching,
                            format!("create speaker failed: {error}"),
                        )],
                    });
                    return Ok(());
                }
            };
            let speaker_id = speaker_response["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if speaker_id.is_empty() {
                self.report.recordings.push(RecordingReport {
                    recording: label,
                    item_id: item.id.clone(),
                    transport: Transport::SpeakerMatch.as_str().to_owned(),
                    outcome: RecordingOutcome::Failed,
                    wer: None,
                    checks: Vec::new(),
                    failures: vec![E2eFailure::new(
                        E2eStage::SpeakerMatching,
                        "create speaker response has no id",
                    )],
                });
                return Ok(());
            }
            self.created_speakers.push(speaker_id.clone());
            if let Err(error) = self
                .client
                .post_bytes(
                    &format!("/v1/speakers/{speaker_id}/samples"),
                    sample,
                    "audio/wav",
                )
                .await
            {
                self.report.recordings.push(RecordingReport {
                    recording: label,
                    item_id: item.id.clone(),
                    transport: Transport::SpeakerMatch.as_str().to_owned(),
                    outcome: RecordingOutcome::Failed,
                    wer: None,
                    checks: Vec::new(),
                    failures: vec![E2eFailure::new(
                        E2eStage::SpeakerMatching,
                        format!("enroll speaker sample failed: {error}"),
                    )],
                });
                return Ok(());
            }
            mapping.insert(speaker_label, external_id);
        }
        if mapping.is_empty() {
            self.report.recordings.push(RecordingReport {
                recording: label,
                item_id: item.id.clone(),
                transport: Transport::SpeakerMatch.as_str().to_owned(),
                outcome: RecordingOutcome::Failed,
                wer: None,
                checks: Vec::new(),
                failures: vec![E2eFailure::new(
                    E2eStage::SpeakerMatching,
                    "no usable reference speaker turns for enrollment",
                )],
            });
            return Ok(());
        }
        let mut policy = policy_for(item, runner.language_mode);
        if let Some(object) = policy.as_object_mut() {
            object.insert(
                "speaker_ids".into(),
                Value::Array(mapping.values().cloned().map(Value::String).collect()),
            );
            if let Some(threshold) = self.config.speaker_match_threshold {
                object.insert("speaker_match_threshold".into(), json!(threshold));
            }
        }
        let result = self
            .upload_attempt(&label, &path, &media_type, policy)
            .await;
        let skip_asr = runner.stage == ModelStage::Diarization;
        let (mut report, success) = self.build_report(
            &label,
            item,
            Transport::SpeakerMatch,
            result,
            skip_asr,
            KeytermCondition::None,
        );
        if let Some(success) = &success
            && let Err(detail) =
                check_enrolled_speakers(item, &success.transcript, &mapping, &self.config.margins)
        {
            report
                .checks
                .push(CheckOutcome::failed("enrolled_speakers", detail.clone()));
            report.failures.push(E2eFailure::new(
                E2eStage::SpeakerMatching,
                format!("enrolled_speakers: {detail}"),
            ));
            report.outcome = RecordingOutcome::Failed;
        } else if success.is_some() {
            report.checks.push(CheckOutcome::passed(
                "enrolled_speakers",
                Some(format!("matched {} enrolled speaker(s)", mapping.len())),
            ));
        }
        self.report.recordings.push(report);
        Ok(())
    }

    async fn cleanup(&mut self) -> Vec<E2eFailure> {
        let mut failures = Vec::new();
        for id in self.created_recordings.drain(..).rev() {
            if let Err(error) = self
                .client
                .delete(&format!("/v1/recordings/{id}"), true)
                .await
            {
                failures.push(E2eFailure::new(
                    E2eStage::Cleanup,
                    format!("delete recording {id}: {error}"),
                ));
            }
        }
        for id in self.created_speakers.drain(..).rev() {
            if let Err(error) = self
                .client
                .delete(&format!("/v1/speakers/{id}"), true)
                .await
            {
                failures.push(E2eFailure::new(
                    E2eStage::Cleanup,
                    format!("delete speaker {id}: {error}"),
                ));
            }
        }
        if let Err(error) = tokio::fs::remove_dir_all(&self.temp_dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failures.push(E2eFailure::new(
                E2eStage::Cleanup,
                format!("remove {}: {error}", self.temp_dir.display()),
            ));
        }
        failures
    }
}

fn system_name(runner: &RunnerConfig) -> String {
    if runner.mode == EvaluationMode::Single {
        runner.models[0].name.clone()
    } else {
        "consensus".into()
    }
}

fn validate_resume(
    existing: &RunRecord,
    corpus_version: &str,
    item_ids: &[String],
    runner: &RunnerConfig,
    specs: &[ModelSpec],
) -> Result<(), String> {
    let mismatch = |detail: &str| Err(format!("saved run cannot be resumed: {detail}"));
    if existing.corpus_version != corpus_version {
        return mismatch("corpus version differs");
    }
    if existing.item_ids != item_ids {
        return mismatch("selected corpus items or filters differ");
    }
    if existing.stage != runner.stage {
        return mismatch("stage differs");
    }
    if existing.mode != runner.mode {
        return mismatch("mode differs");
    }
    if existing.language_mode != runner.language_mode {
        return mismatch("language mode differs");
    }
    if existing.window_ms != runner.window_ms {
        return mismatch("window_ms differs");
    }
    if existing.settings != runner.settings {
        return mismatch("settings differ");
    }
    if existing.models != specs {
        return mismatch("models differ");
    }
    if existing.keyterm_policy != runner.keyterms {
        return mismatch("key-term settings differ");
    }
    Ok(())
}

fn policy_for(item: &Item, language_mode: LanguageMode) -> Value {
    let language = match language_mode {
        LanguageMode::Auto => None,
        LanguageMode::Given => unique_language(item),
    };
    let mut policy = serde_json::Map::new();
    if let Some(language) = language {
        policy.insert("language".into(), Value::String(language));
    }
    if let Some(speaker_count) = item.speaker_count {
        policy.insert("min_speakers".into(), json!(speaker_count));
        policy.insert("max_speakers".into(), json!(speaker_count));
    }
    Value::Object(policy)
}

fn policy_with_run_marker(mut policy: Value, run_id: &str) -> Value {
    if let Some(object) = policy.as_object_mut() {
        object.insert("e2e_run_id".into(), Value::String(run_id.to_owned()));
    }
    policy
}

fn unique_language(item: &Item) -> Option<String> {
    let mut languages: BTreeSet<&str> = BTreeSet::new();
    for segment in &item.reference.segments {
        languages.insert(segment.language.as_str());
    }
    if languages.len() == 1 {
        languages.into_iter().next().map(str::to_owned)
    } else {
        None
    }
}

fn is_structural_stage(stage: E2eStage) -> bool {
    matches!(
        stage,
        E2eStage::PrepareAudio
            | E2eStage::CreateRecording
            | E2eStage::UploadAudio
            | E2eStage::LiveSession
            | E2eStage::Finalize
            | E2eStage::Assembly
            | E2eStage::Transcription
            | E2eStage::Readback
            | E2eStage::Timing
    )
}

fn captured_chunk(transcript: &Transcript) -> crate::capture::CapturedTranscript {
    let text = extract_text(transcript);
    let words = transcript
        .utterances
        .iter()
        .flat_map(|utterance| utterance.words.iter().cloned())
        .collect();
    crate::capture::CapturedTranscript {
        index: 0,
        language: transcript.language.clone(),
        text,
        words,
        qa_utterances: Vec::new(),
    }
}

#[derive(Debug)]
struct ApiClient {
    http: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
}

impl ApiClient {
    fn new(config: &E2eConfig) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("cannot create HTTP client: {error}"))?;
        Ok(Self {
            http,
            base_url: config.server_url.trim_end_matches('/').to_owned(),
            api_key: config.api_key.clone(),
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self
            .http
            .request(method, format!("{}{path}", self.base_url));
        match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    async fn get_json(&self, path: &str) -> Result<Value, String> {
        let response = self
            .request(reqwest::Method::GET, path)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        decode_json(response).await
    }

    async fn post_json(&self, path: &str, body: &Value) -> Result<Value, String> {
        let response = self
            .request(reqwest::Method::POST, path)
            .json(body)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        decode_json(response).await
    }

    async fn post_bytes(
        &self,
        path: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<Value, String> {
        let response = self
            .request(reqwest::Method::POST, path)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(bytes)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        decode_json(response).await
    }

    async fn delete(&self, path: &str, allow_not_found: bool) -> Result<(), String> {
        let response = self
            .request(reqwest::Method::DELETE, path)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if status.is_success() || (allow_not_found && status == reqwest::StatusCode::NOT_FOUND) {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        Err(format!("HTTP {status}: {}", truncate_body(&body)))
    }

    async fn check_audio(&self, path: &str) -> Result<(), String> {
        let response = self
            .request(reqwest::Method::GET, path)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT {
            Ok(())
        } else if status == reqwest::StatusCode::NOT_FOUND {
            Err("missing audio: recording audio endpoint returned 404".into())
        } else {
            Err(format!("audio readback failed with HTTP {status}"))
        }
    }
}

async fn decode_json(response: Response) -> Result<Value, String> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("HTTP {status}: {}", truncate_body(&body)));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("cannot read response: {error}"))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid JSON response: {error}"))
}

fn truncate_body(body: &str) -> String {
    const LIMIT: usize = 300;
    if body.len() <= LIMIT {
        return body.to_owned();
    }
    let mut end = LIMIT;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &body[..end])
}

fn encode_chunk(stream_id: u16, channel_index: u16, sequence: u64, payload: &[u8]) -> Vec<u8> {
    let checksum = Sha256::digest(payload);
    let mut frame = Vec::with_capacity(48 + payload.len());
    frame.extend_from_slice(&stream_id.to_be_bytes());
    frame.extend_from_slice(&channel_index.to_be_bytes());
    frame.extend_from_slice(&sequence.to_be_bytes());
    frame.extend_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    frame.extend_from_slice(&checksum);
    frame.extend_from_slice(payload);
    frame
}

fn media_type_for(path: &str, declared: Option<&str>) -> String {
    if let Some(format) = declared {
        match format {
            "webm_opus" | "webm" | "opus" => return "audio/webm".into(),
            "wav" | "pcm16" => return "audio/wav".into(),
            "mp3" => return "audio/mpeg".into(),
            "ogg" | "opus_ogg" => return "audio/ogg".into(),
            _ => {}
        }
    }
    match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "wav" => "audio/wav".into(),
        "webm" => "audio/webm".into(),
        "mp3" => "audio/mpeg".into(),
        "ogg" => "audio/ogg".into(),
        "flac" => "audio/flac".into(),
        "m4a" | "mp4" => "audio/mp4".into(),
        _ => "application/octet-stream".into(),
    }
}

async fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| format!("open: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|error| format!("read: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut encoded = String::with_capacity(64);
    for byte in hasher.finalize() {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    Ok(encoded)
}

async fn audio_duration_ms_path(path: &Path, media_type: &str) -> Result<u64, String> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("cannot stat {}: {error}", path.display()))?;
    let length = metadata.len();
    let header_len = usize::try_from(length.min(64 * 1024)).unwrap_or(0);
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let mut header = vec![0_u8; header_len];
    if header_len > 0 {
        file.read_exact(&mut header)
            .await
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    }
    if let Some(duration) = wav_duration_ms(&header, length) {
        return Ok(duration);
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    audio_duration_ms(&bytes, media_type)
        .await
        .map_err(|error| format!("cannot measure audio duration: {error}"))
}

fn wav_duration_ms(header: &[u8], file_len: u64) -> Option<u64> {
    if header.len() < 12 || &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12_usize;
    let mut sample_rate = 0_u64;
    let mut block_align = 0_u64;
    while offset + 8 <= header.len() {
        let id = &header[offset..offset + 4];
        let size = u64::from(u32::from_le_bytes([
            header[offset + 4],
            header[offset + 5],
            header[offset + 6],
            header[offset + 7],
        ]));
        let body = offset + 8;
        if id == b"fmt " && body + 16 <= header.len() {
            sample_rate = u64::from(u32::from_le_bytes([
                header[body + 4],
                header[body + 5],
                header[body + 6],
                header[body + 7],
            ]));
            block_align = u64::from(u16::from_le_bytes([header[body + 12], header[body + 13]]));
        } else if id == b"data" {
            if sample_rate == 0 || block_align == 0 {
                return None;
            }
            let available = file_len.saturating_sub(u64::try_from(body).ok()?);
            let data_bytes = if size == 0 || size == u64::from(u32::MAX) || size > available {
                available
            } else {
                size
            };
            let bytes_per_ms = sample_rate.checked_mul(block_align)?;
            let duration = data_bytes.saturating_mul(1000).div_ceil(bytes_per_ms);
            return Some(duration);
        }
        let advance = usize::try_from(size).ok()?.checked_add(1)? & !1;
        let next = body.checked_add(advance)?;
        if next <= offset || next > header.len() {
            return None;
        }
        offset = next;
    }
    None
}

async fn convert_to_webm(source: &Path, destination: &Path) -> Result<(), String> {
    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("cannot create temp directory: {error}"))?;
    }
    let status = tokio::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(source)
        .args(["-vn", "-c:a", "libopus", "-b:a", "64k", "-f", "webm"])
        .arg(destination)
        .status()
        .await
        .map_err(|error| format!("cannot start ffmpeg to create WebM/Opus variant: {error}"))?;
    if !status.success() {
        return Err(format!(
            "ffmpeg failed creating WebM/Opus variant for {}",
            source.display()
        ));
    }
    Ok(())
}

async fn wait_until_snapshot(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Result<(), AttemptFailure> {
    loop {
        let message = next_ws_json(socket).await?;
        match message["type"].as_str() {
            Some("snapshot") => return Ok(()),
            Some("error") => {
                return Err(AttemptFailure::new(
                    E2eStage::LiveSession,
                    ws_error_message(&message),
                ));
            }
            _ => {}
        }
    }
}

async fn wait_for_ack(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    sequence: u64,
) -> Result<(), AttemptFailure> {
    loop {
        let message = next_ws_json(socket).await?;
        match message["type"].as_str() {
            Some("chunk_ack") => {
                if message["sequence_index"].as_u64() == Some(sequence) {
                    return Ok(());
                }
            }
            Some("error") => {
                return Err(AttemptFailure::new(
                    E2eStage::LiveSession,
                    ws_error_message(&message),
                ));
            }
            _ => {}
        }
    }
}

async fn wait_for_closed(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Result<(), AttemptFailure> {
    loop {
        let message = next_ws_json(socket).await?;
        match message["type"].as_str() {
            Some("closed") => return Ok(()),
            Some("error") => {
                let stage = if message["code"].as_str() == Some("finalize_failed") {
                    E2eStage::Finalize
                } else {
                    E2eStage::LiveSession
                };
                return Err(AttemptFailure::new(stage, ws_error_message(&message)));
            }
            _ => {}
        }
    }
}

async fn next_ws_json(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Result<Value, AttemptFailure> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(60), socket.next())
            .await
            .map_err(|_| {
                AttemptFailure::new(
                    E2eStage::LiveSession,
                    "timed out waiting for server message",
                )
            })?
            .ok_or_else(|| {
                AttemptFailure::new(E2eStage::LiveSession, "server closed the WebSocket")
            })?
            .map_err(|error| AttemptFailure::new(E2eStage::LiveSession, error.to_string()))?;
        match message {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).map_err(|error| {
                    AttemptFailure::new(E2eStage::LiveSession, error.to_string())
                })?;
                return Ok(value);
            }
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => {
                return Err(AttemptFailure::new(
                    E2eStage::LiveSession,
                    "server closed the WebSocket",
                ));
            }
            _ => {}
        }
    }
}

fn ws_error_message(message: &Value) -> String {
    format!(
        "{}: {}",
        message["code"].as_str().unwrap_or("error"),
        message["message"].as_str().unwrap_or("websocket error")
    )
}

fn failure_from_snapshot(snapshot: &Value) -> (E2eStage, String) {
    if let Some(parts) = snapshot["parts"].as_array() {
        for part in parts {
            if part["status"].as_str() == Some("failed")
                || part["job_status"].as_str() == Some("failed")
            {
                let stage = if part["audio_id"].is_null() {
                    E2eStage::Assembly
                } else {
                    E2eStage::Transcription
                };
                return (
                    stage,
                    format!(
                        "part stream {} channel {} failed (job status {})",
                        part["stream_id"].as_u64().unwrap_or(0),
                        part["channel_index"].as_u64().unwrap_or(0),
                        part["job_status"].as_str().unwrap_or("unknown")
                    ),
                );
            }
        }
    }
    let status = snapshot["status"].as_str().unwrap_or("unknown");
    let stage = timeout_stage_from_snapshot(snapshot);
    (stage, format!("recording finished with status {status}"))
}

fn timeout_stage_from_snapshot(snapshot: &Value) -> E2eStage {
    if let Some(parts) = snapshot["parts"].as_array() {
        if parts.iter().any(|part| !part["audio_id"].is_null()) {
            return E2eStage::Transcription;
        }
        if parts.iter().any(|part| {
            part["status"].as_str() == Some("processing")
                || part["job_status"].as_str() == Some("running")
        }) {
            return E2eStage::Assembly;
        }
    }
    E2eStage::Transcription
}

fn transcript_from_response(value: &Value) -> Result<Transcript, String> {
    let parts = value["parts"]
        .as_array()
        .ok_or_else(|| "transcript response has no parts".to_owned())?;
    let mut transcripts = Vec::new();
    for part in parts {
        if part["status"]
            .as_str()
            .is_some_and(|status| status != "ready")
        {
            continue;
        }
        let Some(content) = part.get("transcript").filter(|value| !value.is_null()) else {
            continue;
        };
        let transcript: Transcript = serde_json::from_value(content.clone())
            .map_err(|error| format!("invalid transcript JSON: {error}"))?;
        transcripts.push(transcript);
    }
    if transcripts.is_empty() {
        return Err("recording is ready but has no final transcript".into());
    }
    if transcripts.len() == 1 {
        return Ok(transcripts.remove(0));
    }
    let mut combined = transcripts.remove(0);
    for mut other in transcripts {
        combined.utterances.append(&mut other.utterances);
    }
    combined
        .utterances
        .sort_by_key(|utterance| utterance.start_ms);
    combined.status = TranscriptStatus::Final;
    Ok(combined)
}

fn extract_text(transcript: &Transcript) -> String {
    transcript
        .utterances
        .iter()
        .map(|utterance| utterance.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

struct Evaluation {
    wer: Option<f64>,
    checks: Vec<CheckOutcome>,
    failures: Vec<E2eFailure>,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_transcript(
    item: &Item,
    transcript: &Transcript,
    text: &str,
    audio_ms: u64,
    margins: &E2eMargins,
    skip_asr: bool,
) -> Evaluation {
    let mut checks = Vec::new();
    let mut failures = Vec::new();
    if let Some(failure) = validate_structure(transcript, text, audio_ms) {
        failures.push(failure);
        return Evaluation {
            wer: None,
            checks,
            failures,
        };
    }
    if item.reference.kind != ReferenceKind::HumanVerified {
        for name in [
            "words",
            "language",
            "speaker_count",
            "speaker_turns",
            "timing",
        ] {
            checks.push(CheckOutcome::skipped(
                name,
                "reference is not human verified",
            ));
        }
        return Evaluation {
            wer: None,
            checks,
            failures,
        };
    }
    let mut wer = None;
    if skip_asr {
        checks.push(CheckOutcome::skipped(
            "words",
            "diarization-only end-to-end run",
        ));
        checks.push(CheckOutcome::skipped(
            "language",
            "diarization-only end-to-end run",
        ));
    } else {
        match score_item(&item.reference, text) {
            Ok(score) => {
                let mut total = crate::score::Counts::default();
                for counts in score.by_language.values() {
                    total.add(*counts);
                }
                if let Some(value) = total.wer() {
                    wer = Some(value);
                    let detail = format!(
                        "WER {:.2}% ({} / {} reference token(s))",
                        value * 100.0,
                        total.errors,
                        total.ref_words
                    );
                    if value <= margins.max_wer + 1e-9 {
                        checks.push(CheckOutcome::passed("words", Some(detail)));
                    } else {
                        let message = format!("{detail} exceeds {:.2}%", margins.max_wer * 100.0);
                        checks.push(CheckOutcome::failed("words", message.clone()));
                        failures.push(E2eFailure::new(
                            E2eStage::Words,
                            format!("words: {message}"),
                        ));
                    }
                } else {
                    checks.push(CheckOutcome::skipped("words", "empty reference"));
                }
            }
            Err(error) => {
                checks.push(CheckOutcome::failed("words", error.to_string()));
                failures.push(E2eFailure::new(E2eStage::Words, format!("words: {error}")));
            }
        }
        let languages: BTreeSet<&str> = item
            .reference
            .segments
            .iter()
            .map(|segment| segment.language.as_str())
            .collect();
        if languages.len() == 1 {
            let expected = languages.into_iter().next().unwrap_or_default();
            match transcript.language.as_deref().map(str::trim) {
                Some(detected) if same_language(detected, expected) => {
                    checks.push(CheckOutcome::passed(
                        "language",
                        Some(format!("expected {expected}, detected {detected}")),
                    ));
                }
                Some(detected) if !detected.is_empty() => {
                    let message = format!("expected {expected}, detected {detected}");
                    checks.push(CheckOutcome::failed("language", message.clone()));
                    failures.push(E2eFailure::new(
                        E2eStage::Language,
                        format!("language: {message}"),
                    ));
                }
                _ => {
                    let message = format!("expected {expected}, but no language was reported");
                    checks.push(CheckOutcome::failed("language", message.clone()));
                    failures.push(E2eFailure::new(
                        E2eStage::Language,
                        format!("language: {message}"),
                    ));
                }
            }
        } else if languages.len() > 1 {
            match transcript.language.as_deref().map(str::trim) {
                Some(detected)
                    if !detected.is_empty()
                        && languages
                            .iter()
                            .any(|language| same_language(detected, language)) =>
                {
                    checks.push(CheckOutcome::passed(
                        "language",
                        Some(format!("detected {detected} is in the reference languages")),
                    ));
                }
                Some(detected) if !detected.is_empty() => {
                    let message = format!("detected {detected} is not one of {:?}", languages);
                    checks.push(CheckOutcome::failed("language", message.clone()));
                    failures.push(E2eFailure::new(
                        E2eStage::Language,
                        format!("language: {message}"),
                    ));
                }
                _ => checks.push(CheckOutcome::skipped(
                    "language",
                    "mixed-language item with no single detected language",
                )),
            }
        } else {
            checks.push(CheckOutcome::skipped("language", "no reference language"));
        }
    }
    if let Some(expected) = item.speaker_count {
        let observed = observed_speaker_count(transcript);
        let difference = observed.abs_diff(expected);
        let detail = format!(
            "expected {expected}, observed {observed} (margin {difference} <= {})",
            margins.speaker_count_margin
        );
        if difference > margins.speaker_count_margin {
            let message = format!(
                "expected {expected} speaker(s) +/- {}, observed {observed}",
                margins.speaker_count_margin
            );
            checks.push(CheckOutcome::failed("speaker_count", message.clone()));
            failures.push(E2eFailure::new(
                E2eStage::SpeakerCount,
                format!("speaker_count: {message}"),
            ));
        } else {
            checks.push(CheckOutcome::passed("speaker_count", Some(detail)));
        }
    } else {
        checks.push(CheckOutcome::skipped(
            "speaker_count",
            "metadata not provided",
        ));
    }
    if turn_metadata_complete(&item.reference.segments) {
        match check_speaker_turns(item, transcript, margins) {
            Ok(detail) => checks.push(CheckOutcome::passed("speaker_turns", Some(detail))),
            Err(detail) => {
                checks.push(CheckOutcome::failed("speaker_turns", detail.clone()));
                failures.push(E2eFailure::new(
                    E2eStage::SpeakerTurns,
                    format!("speaker_turns: {detail}"),
                ));
            }
        }
    } else {
        checks.push(CheckOutcome::skipped(
            "speaker_turns",
            "speaker labels or turn times not provided",
        ));
    }
    if timing_complete(&item.reference.segments) {
        match check_reference_timing(item, transcript, margins) {
            Ok(detail) => checks.push(CheckOutcome::passed("timing", Some(detail))),
            Err(detail) => {
                checks.push(CheckOutcome::failed("timing", detail.clone()));
                failures.push(E2eFailure::new(
                    E2eStage::ReferenceTiming,
                    format!("timing: {detail}"),
                ));
            }
        }
    } else {
        checks.push(CheckOutcome::skipped(
            "timing",
            "reference turn times not provided",
        ));
    }
    Evaluation {
        wer,
        checks,
        failures,
    }
}

fn validate_structure(transcript: &Transcript, text: &str, audio_ms: u64) -> Option<E2eFailure> {
    if text.trim().is_empty() {
        return Some(E2eFailure::new(E2eStage::Transcription, "empty transcript"));
    }
    let mut previous_start: Option<u64> = None;
    let mut previous_end: Option<u64> = None;
    for (index, utterance) in transcript.utterances.iter().enumerate() {
        if utterance.start_ms > utterance.end_ms {
            return Some(E2eFailure::new(
                E2eStage::Timing,
                format!(
                    "utterance {index} starts at {} ms after it ends at {} ms",
                    utterance.start_ms, utterance.end_ms
                ),
            ));
        }
        if utterance.end_ms > audio_ms {
            return Some(E2eFailure::new(
                E2eStage::Timing,
                format!(
                    "utterance {index} ends at {} ms past audio end {audio_ms} ms",
                    utterance.end_ms
                ),
            ));
        }
        if previous_start.is_some_and(|start| utterance.start_ms < start)
            || previous_end.is_some_and(|end| utterance.end_ms < end)
        {
            return Some(E2eFailure::new(
                E2eStage::Timing,
                format!("utterance {index} times are out of order"),
            ));
        }
        previous_start = Some(utterance.start_ms);
        previous_end = Some(utterance.end_ms);
        let mut word_start: Option<u64> = None;
        let mut word_end: Option<u64> = None;
        for (word_index, word) in utterance.words.iter().enumerate() {
            if word.start_ms > word.end_ms {
                return Some(E2eFailure::new(
                    E2eStage::Timing,
                    format!(
                        "utterance {index} word {word_index} starts at {} ms after it ends at {} ms",
                        word.start_ms, word.end_ms
                    ),
                ));
            }
            if word.end_ms > audio_ms {
                return Some(E2eFailure::new(
                    E2eStage::Timing,
                    format!(
                        "utterance {index} word {word_index} ends at {} ms past audio end {audio_ms} ms",
                        word.end_ms
                    ),
                ));
            }
            if word_start.is_some_and(|start| word.start_ms < start)
                || word_end.is_some_and(|end| word.end_ms < end)
            {
                return Some(E2eFailure::new(
                    E2eStage::Timing,
                    format!("utterance {index} word {word_index} times are out of order"),
                ));
            }
            word_start = Some(word.start_ms);
            word_end = Some(word.end_ms);
        }
    }
    None
}

fn observed_speaker_count(transcript: &Transcript) -> u32 {
    let speakers: BTreeSet<&str> = transcript
        .utterances
        .iter()
        .filter_map(|utterance| utterance.speaker.as_ref())
        .map(|speaker| {
            if !speaker.id.is_empty() {
                speaker.id.as_str()
            } else {
                speaker.external_id.as_deref().unwrap_or_default()
            }
        })
        .filter(|speaker| !speaker.is_empty())
        .collect();
    u32::try_from(speakers.len()).unwrap_or(u32::MAX)
}

fn output_speaker_key(utterance: &Utterance) -> Option<&str> {
    let speaker = utterance.speaker.as_ref()?;
    if !speaker.id.is_empty() {
        Some(speaker.id.as_str())
    } else {
        speaker
            .external_id
            .as_deref()
            .filter(|value| !value.is_empty())
    }
}

fn timing_complete(segments: &[Segment]) -> bool {
    !segments.is_empty()
        && segments
            .iter()
            .all(|segment| segment.start_ms.is_some() && segment.end_ms.is_some())
}

fn turn_metadata_complete(segments: &[Segment]) -> bool {
    timing_complete(segments) && segments.iter().all(|segment| segment.speaker.is_some())
}

fn overlap_ms(left_start: u64, left_end: u64, right_start: u64, right_end: u64) -> u64 {
    let start = left_start.max(right_start);
    let end = left_end.min(right_end);
    end.saturating_sub(start)
}

fn best_speaker_mapping(
    reference_speakers: &BTreeSet<String>,
    output_speakers: &BTreeSet<String>,
    overlap: &BTreeMap<(String, String), u64>,
) -> Result<BTreeMap<String, String>, String> {
    let references: Vec<&String> = reference_speakers.iter().collect();
    let outputs: Vec<&String> = output_speakers.iter().collect();
    let mut best: BTreeMap<String, String> = BTreeMap::new();
    struct Search<'a> {
        references: &'a [&'a String],
        outputs: &'a [&'a String],
        overlap: &'a BTreeMap<(String, String), u64>,
        used: BTreeSet<String>,
        current: BTreeMap<String, String>,
        best_score: u64,
        best: BTreeMap<String, String>,
    }
    impl Search<'_> {
        fn search(&mut self, index: usize, score: u64) {
            if index == self.references.len() {
                if score > self.best_score {
                    self.best_score = score;
                    self.best = self.current.clone();
                }
                return;
            }
            let reference = self.references[index];
            for output in self.outputs {
                if self.used.contains(output.as_str()) {
                    continue;
                }
                let amount = self
                    .overlap
                    .get(&((*reference).clone(), (*output).clone()))
                    .copied()
                    .unwrap_or(0);
                if amount == 0 {
                    continue;
                }
                self.used.insert((*output).clone());
                self.current.insert((*reference).clone(), (*output).clone());
                self.search(index + 1, score + amount);
                self.current.remove(reference.as_str());
                self.used.remove(output.as_str());
            }
        }
    }
    if outputs.len() <= 8 {
        let mut search = Search {
            references: &references,
            outputs: &outputs,
            overlap,
            used: BTreeSet::new(),
            current: BTreeMap::new(),
            best_score: 0,
            best: BTreeMap::new(),
        };
        search.search(0, 0);
        best = search.best;
    } else {
        let mut candidates: Vec<(u64, String, String)> = overlap
            .iter()
            .filter(|(_, amount)| **amount > 0)
            .map(|((reference, output), amount)| (*amount, reference.clone(), output.clone()))
            .collect();
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
        let mut used = BTreeSet::new();
        for (_, reference, output) in candidates {
            if best.contains_key(&reference) || used.contains(&output) {
                continue;
            }
            used.insert(output.clone());
            best.insert(reference, output);
        }
    }
    for speaker in &references {
        if !best.contains_key(*speaker) {
            return Err(format!(
                "no output speaker overlaps reference speaker {speaker}"
            ));
        }
    }
    Ok(best)
}

fn check_speaker_turns(
    item: &Item,
    transcript: &Transcript,
    margins: &E2eMargins,
) -> Result<String, String> {
    let output: Vec<(String, u64, u64)> = transcript
        .utterances
        .iter()
        .filter_map(|utterance| {
            let speaker = output_speaker_key(utterance)?.to_owned();
            Some((speaker, utterance.start_ms, utterance.end_ms))
        })
        .collect();
    if output.is_empty() {
        return Err("transcript contains no speaker turns".into());
    }
    let mut reference_speakers = BTreeSet::new();
    for segment in &item.reference.segments {
        if let Some(speaker) = &segment.speaker {
            reference_speakers.insert(speaker.clone());
        }
    }
    let output_speakers: BTreeSet<String> = output
        .iter()
        .map(|(speaker, _, _)| speaker.clone())
        .collect();
    let mut overlap: BTreeMap<(String, String), u64> = BTreeMap::new();
    for segment in &item.reference.segments {
        let (Some(speaker), Some(start), Some(end)) =
            (&segment.speaker, segment.start_ms, segment.end_ms)
        else {
            continue;
        };
        for (output_speaker, output_start, output_end) in &output {
            let amount = overlap_ms(start, end, *output_start, *output_end);
            if amount > 0 {
                *overlap
                    .entry((speaker.clone(), output_speaker.clone()))
                    .or_default() += amount;
            }
        }
    }
    let mapping = best_speaker_mapping(&reference_speakers, &output_speakers, &overlap)?;
    let mut totals: BTreeMap<&str, u64> = BTreeMap::new();
    let mut covered: BTreeMap<&str, u64> = BTreeMap::new();
    for segment in &item.reference.segments {
        let (Some(speaker), Some(start), Some(end)) =
            (&segment.speaker, segment.start_ms, segment.end_ms)
        else {
            continue;
        };
        let duration = end.saturating_sub(start);
        *totals.entry(speaker.as_str()).or_default() += duration;
        let mapped = mapping.get(speaker).cloned().unwrap_or_default();
        let overlap: u64 = output
            .iter()
            .filter(|(output_speaker, _, _)| output_speaker == &mapped)
            .map(|(_, output_start, output_end)| overlap_ms(start, end, *output_start, *output_end))
            .sum();
        *covered.entry(speaker.as_str()).or_default() += overlap;
    }
    for (speaker, total) in &totals {
        let duration = (*total).max(1);
        let overlap = covered.get(speaker).copied().unwrap_or(0);
        let ratio = overlap as f64 / duration as f64;
        if ratio + 1e-9 < margins.turn_overlap {
            let mapped = mapping.get(*speaker).cloned().unwrap_or_default();
            return Err(format!(
                "reference speaker {speaker} covered {:.0}% by mapped speaker {mapped}",
                ratio * 100.0
            ));
        }
    }
    Ok(format!(
        "{} reference speaker(s) matched across {} reference turn(s)",
        mapping.len(),
        item.reference.segments.len()
    ))
}

fn check_reference_timing(
    item: &Item,
    transcript: &Transcript,
    margins: &E2eMargins,
) -> Result<String, String> {
    let reference: Vec<(usize, u64, u64)> = item
        .reference
        .segments
        .iter()
        .enumerate()
        .filter_map(|(index, segment)| Some((index, segment.start_ms?, segment.end_ms?)))
        .collect();
    if reference.is_empty() {
        return Ok("0 reference timing segment(s)".into());
    }
    let tolerance = margins.timing_margin_ms.min(100);
    let mut matched = 0_usize;
    for &(_index, start, end) in &reference {
        let overlapping: Vec<&Utterance> = transcript
            .utterances
            .iter()
            .filter(|utterance| {
                if start == end {
                    utterance.start_ms <= start + tolerance && start <= utterance.end_ms + tolerance
                } else {
                    overlap_ms(
                        start.saturating_sub(tolerance),
                        end.saturating_add(tolerance),
                        utterance.start_ms,
                        utterance.end_ms,
                    ) > 0
                }
            })
            .collect();
        // Missing output for a reference segment is a word error, not a timing error.
        if overlapping.is_empty() {
            continue;
        }
        matched += 1;
    }
    for (index, utterance) in transcript.utterances.iter().enumerate() {
        let overlaps_reference = reference.iter().any(|&(_, start, end)| {
            if start == end {
                utterance.start_ms <= start + tolerance && start <= utterance.end_ms + tolerance
            } else {
                overlap_ms(
                    start.saturating_sub(tolerance),
                    end.saturating_add(tolerance),
                    utterance.start_ms,
                    utterance.end_ms,
                ) > 0
            }
        });
        if !overlaps_reference {
            return Err(format!(
                "output utterance {index} at {}-{} ms does not overlap any reference timing",
                utterance.start_ms, utterance.end_ms
            ));
        }
    }
    if matched == 0 {
        return Err("no output utterance overlaps any reference timing".into());
    }
    Ok(format!(
        "{matched} reference timing segment(s) covered within {} ms",
        margins.timing_margin_ms
    ))
}
fn is_speaker_match_item(item: &Item) -> bool {
    let turns = reference_speaker_turns(item);
    if turns.len() < 2 {
        return false;
    }
    timing_complete(&item.reference.segments)
        && item
            .reference
            .segments
            .iter()
            .all(|segment| segment.speaker.is_some())
}

fn reference_speaker_turns(item: &Item) -> BTreeMap<&str, Vec<(u64, u64)>> {
    let mut turns: BTreeMap<&str, Vec<(u64, u64)>> = BTreeMap::new();
    for segment in &item.reference.segments {
        let (Some(speaker), Some(start), Some(end)) =
            (segment.speaker.as_deref(), segment.start_ms, segment.end_ms)
        else {
            continue;
        };
        turns.entry(speaker).or_default().push((start, end));
    }
    turns
}

fn check_enrolled_speakers(
    item: &Item,
    transcript: &Transcript,
    mapping: &BTreeMap<String, String>,
    margins: &E2eMargins,
) -> Result<(), String> {
    let turns = reference_speaker_turns(item);
    for (speaker, ranges) in &turns {
        let Some(expected_external) = mapping.get(*speaker) else {
            continue;
        };
        let mut total = 0_u64;
        let mut matched = 0_u64;
        for (start, end) in ranges {
            total += end.saturating_sub(*start);
            for utterance in &transcript.utterances {
                let Some(actual) = utterance
                    .speaker
                    .as_ref()
                    .and_then(|speaker| speaker.external_id.as_deref())
                else {
                    continue;
                };
                if actual == expected_external {
                    matched += overlap_ms(*start, *end, utterance.start_ms, utterance.end_ms);
                }
            }
        }
        let duration = total.max(1);
        let ratio = matched as f64 / duration as f64;
        if ratio + 1e-9 < margins.turn_overlap {
            return Err(format!(
                "reference speaker {speaker} matched enrolled {expected_external} for {:.0}% (need {:.0}%)",
                ratio * 100.0,
                margins.turn_overlap * 100.0
            ));
        }
    }
    Ok(())
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::CheckStatus;
    use crate::manifest::Origin;

    fn item(id: &str, segments: Vec<Segment>, speaker_count: Option<u32>) -> Item {
        Item {
            id: id.into(),
            domain: "meetings".into(),
            session: "s1".into(),
            split: crate::manifest::Split::Test,
            access: crate::manifest::Access::Restricted,
            origin: Origin::Natural,
            source_id: None,
            allowed_uses: None,
            speaker_count,
            tags: crate::manifest::Tags::default(),
            audio: crate::manifest::AudioSource {
                path: "audio/one.wav".into(),
                url: None,
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
            },
            source: None,
            license: crate::manifest::License {
                spdx: "LicenseRef-test".into(),
                url: String::new(),
                attribution: String::new(),
            },
            reference: crate::manifest::Reference {
                kind: ReferenceKind::HumanVerified,
                segments,
                file: None,
            },

            keyterms: None,
        }
    }

    fn segment(language: &str, text: &str) -> Segment {
        Segment {
            language: language.into(),
            text: text.into(),
            speaker: None,
            start_ms: None,
            end_ms: None,
            words: None,
        }
    }

    fn transcript(language: Option<&str>, utterances: Vec<(&str, u64, u64)>) -> Transcript {
        Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: language.map(str::to_owned),
            utterances: utterances
                .into_iter()
                .map(|(text, start_ms, end_ms)| Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms,
                    end_ms,
                    text: text.into(),
                    speaker: None,
                    words: Vec::new(),
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                })
                .collect(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        }
    }

    #[test]
    fn structural_failures_cover_empty_out_of_order_and_past_end() {
        let empty = transcript(None, vec![]);
        let failure = validate_structure(&empty, "", 1_000).unwrap();
        assert_eq!(failure.stage, E2eStage::Transcription);

        let out_of_order = transcript(Some("en"), vec![("hello", 500, 700), ("world", 100, 200)]);
        let failure = validate_structure(&out_of_order, "hello world", 1_000).unwrap();
        assert_eq!(failure.stage, E2eStage::Timing);

        let past_end = transcript(Some("en"), vec![("hello", 0, 1_500)]);
        let failure = validate_structure(&past_end, "hello", 1_000).unwrap();
        assert_eq!(failure.stage, E2eStage::Timing);

        let words_past_end = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 500,
                text: "hello".into(),
                speaker: None,
                words: vec![sap_domain::Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 400,
                    end_ms: 1_200,
                    text: "hello".into(),
                    confidence: None,
                    estimated: false,
                }],
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        };
        let failure = validate_structure(&words_past_end, "hello", 1_000).unwrap();
        assert_eq!(failure.stage, E2eStage::Timing);
    }

    #[test]
    fn reference_timing_margins_are_not_structural() {
        let mut segment = segment("en", "hello");
        segment.start_ms = Some(0);
        segment.end_ms = Some(1_000);
        let item = item("one", vec![segment], None);
        let transcript = transcript(Some("en"), vec![("hello", 3_000, 4_000)]);
        let evaluation = evaluate_transcript(
            &item,
            &transcript,
            "hello",
            4_000,
            &E2eMargins::default(),
            false,
        );
        assert!(
            evaluation
                .failures
                .iter()
                .any(|failure| failure.stage == E2eStage::ReferenceTiming),
            "{:?}",
            evaluation.failures
        );
        assert!(!is_structural_stage(E2eStage::ReferenceTiming));
    }

    #[test]
    fn truncate_body_respects_char_boundaries() {
        let body = format!("{}あ", "a".repeat(299));
        assert_eq!(truncate_body(&body), format!("{}...", "a".repeat(299)));
        assert_eq!(truncate_body("short"), "short");
    }

    #[test]
    fn quality_checks_apply_margins_and_skip_missing_metadata() {
        let item = item("one", vec![segment("en", "hello world")], Some(1));
        let mut good_transcript = transcript(Some("en"), vec![("hello world", 0, 1_000)]);
        good_transcript.utterances[0].speaker = Some(sap_domain::Speaker {
            id: "speaker_00".into(),
            external_id: None,
            name: None,
        });
        let evaluation = evaluate_transcript(
            &item,
            &good_transcript,
            "hello world",
            1_000,
            &E2eMargins::default(),
            false,
        );
        assert!(evaluation.failures.is_empty(), "{:?}", evaluation.failures);
        assert_eq!(evaluation.wer, Some(0.0));
        let skipped = evaluation
            .checks
            .iter()
            .find(|check| check.name == "speaker_turns")
            .unwrap();
        assert_eq!(skipped.status, CheckStatus::Skipped);

        let wrong = transcript(Some("fr"), vec![("hello", 0, 1_000)]);
        let evaluation =
            evaluate_transcript(&item, &wrong, "hello", 1_000, &E2eMargins::default(), false);
        assert!(
            evaluation
                .failures
                .iter()
                .any(|f| f.stage == E2eStage::Words)
        );
        assert!(
            evaluation
                .failures
                .iter()
                .any(|f| f.stage == E2eStage::Language)
        );
        assert!(
            evaluation
                .failures
                .iter()
                .any(|f| f.stage == E2eStage::SpeakerCount)
        );

        let relaxed = E2eMargins {
            speaker_count_margin: 1,
            ..E2eMargins::default()
        };
        let evaluation = evaluate_transcript(&item, &wrong, "hello", 1_000, &relaxed, false);
        assert!(
            !evaluation
                .failures
                .iter()
                .any(|f| f.stage == E2eStage::SpeakerCount)
        );
    }

    #[test]
    fn speaker_turns_and_timing_compare_reference_segments() {
        let mut first = segment("en", "hello");
        first.speaker = Some("A".into());
        first.start_ms = Some(0);
        first.end_ms = Some(1_000);
        let mut second = segment("en", "world");
        second.speaker = Some("B".into());
        second.start_ms = Some(1_000);
        second.end_ms = Some(2_000);
        let item = item("one", vec![first, second], Some(2));
        let mut transcript = transcript(
            Some("en"),
            vec![("hello", 0, 1_000), ("world", 1_000, 2_000)],
        );
        transcript.utterances[0].speaker = Some(sap_domain::Speaker {
            id: "speaker_00".into(),
            external_id: None,
            name: None,
        });
        transcript.utterances[1].speaker = Some(sap_domain::Speaker {
            id: "speaker_01".into(),
            external_id: None,
            name: None,
        });
        let margins = E2eMargins::default();
        assert!(check_speaker_turns(&item, &transcript, &margins).is_ok());
        assert!(check_reference_timing(&item, &transcript, &margins).is_ok());

        transcript.utterances[1].start_ms = 3_000;
        transcript.utterances[1].end_ms = 4_000;
        assert!(check_speaker_turns(&item, &transcript, &margins).is_err());
        assert!(check_reference_timing(&item, &transcript, &margins).is_err());
    }

    #[test]
    fn enrolled_speakers_match_reference_turns() {
        let mut first = segment("en", "hello");
        first.speaker = Some("A".into());
        first.start_ms = Some(0);
        first.end_ms = Some(1_000);
        let mut second = segment("en", "world");
        second.speaker = Some("B".into());
        second.start_ms = Some(1_000);
        second.end_ms = Some(2_000);
        let item = item("one", vec![first, second], Some(2));
        let mut transcript = transcript(
            Some("en"),
            vec![("hello", 0, 1_000), ("world", 1_000, 2_000)],
        );
        transcript.utterances[0].speaker = Some(sap_domain::Speaker {
            id: "speaker_00".into(),
            external_id: Some("enrolled-a".into()),
            name: None,
        });
        transcript.utterances[1].speaker = Some(sap_domain::Speaker {
            id: "speaker_01".into(),
            external_id: Some("enrolled-b".into()),
            name: None,
        });
        let mapping = BTreeMap::from([
            ("A".to_owned(), "enrolled-a".to_owned()),
            ("B".to_owned(), "enrolled-b".to_owned()),
        ]);
        assert!(
            check_enrolled_speakers(&item, &transcript, &mapping, &E2eMargins::default()).is_ok()
        );
        transcript.utterances[0]
            .speaker
            .as_mut()
            .unwrap()
            .external_id = None;
        assert!(
            check_enrolled_speakers(&item, &transcript, &mapping, &E2eMargins::default()).is_err()
        );
    }

    #[test]
    fn policy_passes_expected_speaker_count_bounds() {
        let mut first = segment("en", "hello");
        first.start_ms = Some(0);
        first.end_ms = Some(1_000);
        let item = item("one", vec![first], Some(2));
        let policy = policy_for(&item, LanguageMode::Given);
        assert_eq!(policy["language"], "en");
        assert_eq!(policy["min_speakers"], 2);
        assert_eq!(policy["max_speakers"], 2);
    }

    #[test]
    fn timing_check_allows_deleted_reference_segment_but_rejects_shifted_output() {
        let mut first = segment("en", "hello");
        first.start_ms = Some(0);
        first.end_ms = Some(1_000);
        let mut second = segment("en", "world");
        second.start_ms = Some(1_000);
        second.end_ms = Some(2_000);
        let item = item("one", vec![first, second], None);
        let partial = transcript(Some("en"), vec![("hello", 0, 1_000)]);
        assert!(check_reference_timing(&item, &partial, &E2eMargins::default()).is_ok());
        let shifted = transcript(
            Some("en"),
            vec![("hello", 0, 1_000), ("world", 3_000, 4_000)],
        );
        assert!(check_reference_timing(&item, &shifted, &E2eMargins::default()).is_err());
    }

    #[test]
    fn postgres_target_parses_host_and_default_port() {
        assert_eq!(
            postgres_target("postgres://sap:sap@localhost:5432/sap").unwrap(),
            ("localhost".to_owned(), 5432)
        );
        assert_eq!(
            postgres_target("postgresql://user@db.example/sap").unwrap(),
            ("db.example".to_owned(), 5432)
        );
        assert!(postgres_target("mysql://localhost/sap").is_err());
        assert!(postgres_target("").is_err());
    }

    #[test]
    fn compares_chunk_frames_with_the_server_format() {
        let frame = encode_chunk(2, 3, 7, b"hello");
        assert_eq!(u16::from_be_bytes([frame[0], frame[1]]), 2);
        assert_eq!(u16::from_be_bytes([frame[2], frame[3]]), 3);
        assert_eq!(u64::from_be_bytes(frame[4..12].try_into().unwrap()), 7);
        assert_eq!(u32::from_be_bytes(frame[12..16].try_into().unwrap()), 5);
        assert_eq!(&frame[48..], b"hello");
    }

    #[test]
    fn reads_wav_duration_from_header() {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut bytes = Vec::new();
        {
            let mut writer = hound::WavWriter::new(std::io::Cursor::new(&mut bytes), spec).unwrap();
            for _ in 0..32_000 {
                writer.write_sample(0_i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        assert_eq!(wav_duration_ms(&bytes, bytes.len() as u64), Some(2_000));
    }
}
