use std::pin::Pin;
use std::sync::Arc;

use futures_util::Stream;
use std::time::Duration;

use async_trait::async_trait;
use sap_audio_store::AudioStoreRegistry;
use sap_domain::{
    AudioObject, AudioObjectId, DraftAnnotation, ModelPurpose, SessionId, SessionStatus,
    TrackRelationship, WorkKind,
};
use sap_processing::{
    AudioInput, ComplianceData, ComplianceRequirements, DEFAULT_MATCH_THRESHOLD, EchoConfig,
    Embedder, ModelCompliance, StageStore, TranscribeError, TranscribePolicy, Transcriber,
    decode_pcm16k, decode_to_wav, ensure_model_provenance, filter_transcript, mark_echo_utterances,
    match_speaker_embeddings, match_speakers, postprocess_transcript, replace_names_in_transcript,
};
use sap_store::{Claim, Store};
use sap_worker::{HandlerError, HandlerOutcome, WorkHandler, WorkerOptions, run_loop};

use crate::scheduling::{SchedulingState, WorkClass};
use crate::speaker_sources::SpeakerSource;
use crate::telemetry::start_stage;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio_util::io::StreamReader;

fn ensure_transcriber_provenance(
    transcript: &mut sap_domain::Transcript,
    transcriber: &dyn Transcriber,
) {
    if transcript
        .model_provenance
        .iter()
        .any(|entry| entry.purpose == ModelPurpose::Asr)
    {
        return;
    }
    ensure_model_provenance(transcript, &transcriber.models(), ModelPurpose::Asr);
}

struct MeteredHandler<H> {
    inner: H,
    scheduling: Arc<SchedulingState>,
}

#[async_trait]
impl<H: WorkHandler> WorkHandler for MeteredHandler<H> {
    async fn handle(&self, claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        let class = WorkClass::from_queue(&claim.queue);
        self.scheduling.metrics.record_wait(class, claim.wait);
        let _run = self.scheduling.metrics.start_run(class);
        self.inner.handle(claim).await
    }
}

struct TranscriptionHandler {
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    embedder: Option<Arc<dyn Embedder>>,
    speaker_sources: crate::speaker_sources::SpeakerSourceRegistry,
    compliance_profile: Option<ModelCompliance>,
    embedder_compliance: Option<ModelCompliance>,
    default_requirements: ComplianceRequirements,
    pipeline: Option<Arc<crate::model_pipeline::ModelPipelineRuntime>>,
    audit_sinks: Vec<String>,
    filter_invented_text: bool,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
}

#[async_trait]
impl WorkHandler for TranscriptionHandler {
    async fn ready(&self) -> bool {
        if let (Some(settings), Some(fallback)) = (&self.settings, self.fallback_concurrency)
            && settings.worker_concurrency(fallback).await <= self.slot_index
        {
            return false;
        }
        match &self.pipeline {
            Some(runtime) => runtime.is_ready().await,
            None => true,
        }
    }

    async fn handle(&self, claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        let user_ref = self
            .store
            .job_user_ref(claim.job_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let session_id = self
            .store
            .get_job_session_id(claim.resource_owner, claim.job_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let attribution = crate::usage::job_attribution(
            claim,
            user_ref.as_deref(),
            session_id.map(|session| session.0),
            "transcribe",
        );
        sap_telemetry::with_measurement_attribution(attribution, self.handle_attributed(claim))
            .await
    }
}

impl TranscriptionHandler {
    async fn handle_attributed(&self, claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        let prepare_stage = start_stage("prepare");
        let owner = claim.resource_owner;
        let snapshot = self
            .store
            .get_job(owner, claim.job_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("job disappeared"))?;
        let audio = self
            .store
            .get_audio(owner, snapshot.job.audio_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("audio object disappeared"))?;
        let audio_store = self.audio_stores.get(&audio.destination).ok_or_else(|| {
            HandlerError::new(format!("unknown destination {}", audio.destination))
        })?;
        let mut policy: TranscribePolicy = serde_json::from_value(claim.input.clone())
            .map_err(|_| HandlerError::new("invalid processing policy"))?;
        policy.validate().map_err(HandlerError::new)?;
        policy
            .normalize_expected_languages()
            .map_err(HandlerError::new)?;
        let mut policy = policy.resolved().for_channel();
        crate::apply_tenant_batch_isolation(&mut policy, owner);
        if let Some(settings) = &self.settings
            && policy.qa_flag_threshold.is_none()
        {
            policy.qa_flag_threshold = Some(settings.qa_flag_threshold(0.7).await);
        }
        let filter_invented_text = match &self.settings {
            Some(settings) => {
                settings
                    .filter_invented_text(self.filter_invented_text)
                    .await
            }
            None => self.filter_invented_text,
        };
        let default_requirements = match &self.settings {
            Some(settings) => {
                settings
                    .default_requirements(self.default_requirements)
                    .await
            }
            None => self.default_requirements,
        };
        let drafts = if policy.draft_hints {
            match self.store.get_job_session_id(owner, claim.job_id).await {
                Ok(Some(session_id)) => self
                    .store
                    .list_drafts(owner, session_id)
                    .await
                    .unwrap_or_default(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        validate_qa_flag_threshold(&policy)?;
        apply_draft_hints(&mut policy, &drafts);
        if policy.speaker_source.is_some() && self.embedder.is_none() {
            return Err(HandlerError::new(
                "speaker source requires a configured embedding service",
            ));
        }
        let requirements = policy.compliance.unwrap_or(default_requirements);
        if let Some(profile) = &self.compliance_profile {
            for data in [
                ComplianceData::Audio,
                ComplianceData::Hints,
                ComplianceData::Transcripts,
            ] {
                profile
                    .check(&requirements, data)
                    .map_err(|reason| HandlerError::new(format!("compliance policy: {reason}")))?;
            }
        }
        if self.embedder.is_some()
            && let Some(profile) = &self.embedder_compliance
        {
            for data in [ComplianceData::Audio, ComplianceData::Embeddings] {
                profile
                    .check(&requirements, data)
                    .map_err(|reason| HandlerError::new(format!("compliance policy: {reason}")))?;
            }
        }
        let user_ref = self
            .store
            .job_user_ref(claim.job_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let session_id = self
            .store
            .get_job_session_id(owner, claim.job_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let audit_policy =
            crate::audit::policy_with_filter_flag(&claim.input, filter_invented_text);
        let audit_records = crate::audit::plan_model_audit(
            self.pipeline.as_deref(),
            self.compliance_profile.as_ref(),
            self.embedder_compliance.as_ref(),
            &requirements,
            &audit_policy,
            &user_ref,
            session_id,
            Some(claim.job_id),
        )
        .await
        .map_err(|error| HandlerError::new(error.to_string()))?;
        self.store
            .ensure_model_audit(
                owner,
                session_id,
                Some(claim.job_id),
                &audit_records,
                &self.audit_sinks,
            )
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let quota_id = uuid::Uuid::now_v7();
        let estimate = estimate_processed_audio_seconds(audio.size_bytes, &audio.media_type);
        self.store
            .reserve_quota(
                quota_id,
                owner,
                user_ref.as_deref(),
                &[sap_store::QuotaRequest {
                    dimension: "processed_audio_seconds_month".into(),
                    amount: estimate,
                }],
                300,
            )
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let stage_policy = serde_json::to_value(&policy)
            .map_err(|error| HandlerError::new(format!("invalid policy: {error}")))?;
        let stages = JobStageStore {
            store: self.store.clone(),
            claim: claim.clone(),
            audio_id: audio.id,
            audio: audio_identity(&audio),
            policy: stage_policy,
        };
        let mut shadow_payload: Option<(Vec<u8>, String)> = None;
        prepare_stage.ok();
        let outcome: Result<HandlerOutcome, HandlerError> = async {
            let transcribe_stage = start_stage("transcribe");
            let source_url = if self.embedder.is_none() && self.transcriber.supports_source() {
                audio_store
                    .signed_get_url(&audio.object_key)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            let shadow_configured = match &self.pipeline {
                Some(runtime) => runtime.has_shadow_models().await,
                None => false,
            };
            let stream_input =
                self.embedder.is_none() && !shadow_configured && self.transcriber.supports_reader();
            let mut transcript = if let Some(url) = source_url {
                self.transcriber
                    .transcribe_source(&url, &policy)
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?
            } else if stream_input {
                let reader = audio_store
                    .get(&audio.object_key)
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?;
                self.transcriber
                    .transcribe_reader(reader, &audio.media_type, &policy, Some(&stages))
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?
            } else {
                let mut reader = audio_store
                    .get(&audio.object_key)
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?;
                let mut bytes = Vec::new();
                reader
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?;
                let decoded = if self.embedder.is_some() {
                    Some(
                        decode_to_wav(&bytes, &audio.media_type)
                            .await
                            .map_err(|error| HandlerError::new(error.to_string()))?,
                    )
                } else {
                    None
                };
                let (input_bytes, input_media_type) = match &decoded {
                    Some(wav) => (wav.as_ref(), "audio/wav"),
                    None => (bytes.as_slice(), audio.media_type.as_str()),
                };
                let output = self
                    .transcriber
                    .transcribe_output(
                        AudioInput {
                            bytes: input_bytes,
                            media_type: input_media_type,
                        },
                        &policy,
                        Some(&stages),
                    )
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?;
                let mut transcript = output.transcript;
                let response_bytes = serde_json::to_vec(&transcript)
                    .map(|value| value.len() as u64)
                    .unwrap_or(0);
                let model_url = model_identity_url(&self.transcriber.model_identity());
                let class = model_url
                    .as_deref()
                    .map_or(sap_domain::NetworkClass::Internet, |url| {
                        self.audio_stores.classifier().classify_url(url)
                    });
                let base_key = format!(
                    "network:model_call:transcribe:{}:{}:{}",
                    claim.job_id.0, claim.work_id.0, claim.attempts
                );
                crate::metering::record_network_quality(
                    &self.store,
                    owner,
                    "model_call",
                    sap_domain::NetworkDirection::Out,
                    class,
                    input_bytes.len() as u64,
                    model_url.as_deref(),
                    user_ref.as_deref(),
                    Some(claim.job_id.0),
                    session_id.map(|id| id.0),
                    None,
                    None,
                    Some(&claim.owner),
                    format!("{base_key}:out"),
                    sap_domain::UsageQuality::Estimated,
                )
                .await;
                crate::metering::record_network_quality(
                    &self.store,
                    owner,
                    "model_call",
                    sap_domain::NetworkDirection::In,
                    class,
                    response_bytes,
                    model_url.as_deref(),
                    user_ref.as_deref(),
                    Some(claim.job_id.0),
                    session_id.map(|id| id.0),
                    None,
                    None,
                    Some(&claim.owner),
                    format!("{base_key}:in"),
                    sap_domain::UsageQuality::Estimated,
                )
                .await;
                if let Some(embedder) = &self.embedder {
                    let threshold = policy
                        .speaker_match_threshold
                        .unwrap_or(DEFAULT_MATCH_THRESHOLD);
                    if !(0.0..=1.0).contains(&threshold) {
                        return Err(HandlerError::new(
                            "speaker_match_threshold must be between 0 and 1",
                        ));
                    }
                    let resolution = if let Some(selected) = &policy.speaker_source {
                        if !self
                            .store
                            .speaker_source_allowed(owner.app_id, &selected.name)
                            .await
                            .map_err(|error| HandlerError::new(error.to_string()))?
                        {
                            return Err(HandlerError::new(format!(
                                "speaker source '{}' is not allowed for this app",
                                selected.name
                            )));
                        }
                        let source = self.speaker_sources.get(&selected.name).ok_or_else(|| {
                            HandlerError::new(format!("unknown speaker source '{}'", selected.name))
                        })?;
                        for data in [ComplianceData::Audio, ComplianceData::Embeddings] {
                            source
                                .compliance()
                                .check(&requirements, data)
                                .map_err(|reason| {
                                    HandlerError::new(format!("compliance policy: {reason}"))
                                })?;
                        }
                        source
                            .resolve(owner, &selected.user_ids, embedder.as_ref(), requirements)
                            .await
                            .map_err(|error| HandlerError::new(error.to_string()))?
                    } else {
                        let stored =
                            crate::speaker_sources::StoredSpeakerSource::new(self.store.clone());
                        stored
                            .resolve(owner, &policy.speaker_ids, embedder.as_ref(), requirements)
                            .await
                            .map_err(|error| HandlerError::new(error.to_string()))?
                    };
                    transcript
                        .skipped_speaker_ids
                        .extend(resolution.skipped_speaker_ids);
                    let candidates = resolution.candidates;
                    let embedding_model_id = embedder.model_id();
                    let use_precomputed = !output.speaker_embeddings.is_empty()
                        && output.embedding_model_id.as_deref()
                            == Some(embedding_model_id.as_str());
                    let matched = if use_precomputed {
                        let embeddings = output
                            .speaker_embeddings
                            .into_iter()
                            .map(|entry| (entry.speaker, entry.embedding))
                            .collect();
                        match_speaker_embeddings(
                            &mut transcript,
                            &embeddings,
                            &candidates,
                            threshold,
                            &embedder.model(),
                            policy.speaker_labels.as_ref(),
                        )
                        .map_err(|error| HandlerError::new(error.to_string()))?
                    } else {
                        match_speakers(
                            AudioInput {
                                bytes: input_bytes,
                                media_type: input_media_type,
                            },
                            &mut transcript,
                            &candidates,
                            embedder.as_ref(),
                            threshold,
                            policy.speaker_labels.as_ref(),
                        )
                        .await
                        .map_err(|error| HandlerError::new(error.to_string()))?
                    };
                    if policy.replace_labels_in_transcript {
                        replace_names_in_transcript(&mut transcript, &matched);
                    }
                    let usage = sap_store::NewUsageRecord::new(
                        owner,
                        "speaker_match",
                        sap_domain::usage_dimensions::AUDIO_SECONDS,
                        crate::usage::estimate_audio_seconds(
                            input_bytes.len() as u64,
                            input_media_type,
                        ),
                        sap_domain::UsageQuality::Estimated,
                    )
                    .key(format!(
                        "speaker_match:{}:{}:audio_seconds",
                        claim.job_id.0, claim.work_id.0
                    ))
                    .user_ref(user_ref.as_deref())
                    .job(claim.job_id.0)
                    .stage("speaker_match", claim.attempts)
                    .machine(&claim.owner)
                    .model(Some(embedder.model_id()), None);
                    let usage = if let Some(session_id) = session_id {
                        usage.session(session_id.0)
                    } else {
                        usage
                    };
                    self.store
                        .append_usage_record(&usage)
                        .await
                        .map_err(|error| HandlerError::new(error.to_string()))?;
                }
                shadow_payload = Some((bytes, audio.media_type.clone()));
                transcript
            };
            transcribe_stage.ok();
            let postprocess_stage = start_stage("postprocess");
            ensure_transcriber_provenance(&mut transcript, self.transcriber.as_ref());
            if filter_invented_text {
                filter_transcript(&mut transcript, policy.keyterms.as_deref(), false);
            }
            postprocess_transcript(&mut transcript, &policy);
            if !transcript.invented_text_removed.is_empty() {
                let records = crate::audit::with_invented_text_removals(
                    &audit_records,
                    transcript.invented_text_removed,
                    filter_invented_text,
                );
                self.store
                    .ensure_model_audit(
                        owner,
                        session_id,
                        Some(claim.job_id),
                        &records,
                        &self.audit_sinks,
                    )
                    .await
                    .map_err(|error| HandlerError::new(error.to_string()))?;
            }
            if !transcript.warnings.is_empty() {
                tracing::warn!(
                    warnings = %transcript.warnings.join("; "),
                    "ASR biasing options were not supported by every model"
                );
            }
            let duration_ms = transcript
                .utterances
                .iter()
                .map(|utterance| utterance.end_ms)
                .max()
                .unwrap_or(0);
            let actual_seconds = i64::try_from(duration_ms.div_ceil(1000)).unwrap_or(i64::MAX);
            postprocess_stage.ok();
            let persist_stage = start_stage("persist");
            let (model, model_version) = crate::usage::transcript_model(&transcript);
            let (amount, quality) = if actual_seconds > 0 {
                (actual_seconds as f64, sap_domain::UsageQuality::Measured)
            } else {
                (estimate as f64, sap_domain::UsageQuality::Estimated)
            };
            let mut usage = sap_store::NewUsageRecord::new(
                owner,
                "transcribe",
                sap_domain::usage_dimensions::AUDIO_SECONDS,
                amount,
                quality,
            )
            .key(format!(
                "transcribe:{}:{}:audio_seconds",
                claim.job_id.0, claim.work_id.0
            ))
            .user_ref(user_ref.as_deref())
            .job(claim.job_id.0)
            .stage("transcribe", claim.attempts)
            .machine(&claim.owner)
            .model(model, model_version);
            if let Some(session_id) = session_id {
                usage = usage.session(session_id.0);
            }
            self.store
                .complete_transcription_with_usage(
                    claim,
                    &transcript,
                    Some((quota_id, actual_seconds)),
                    Some(&usage),
                )
                .await
                .map_err(|error| HandlerError::new(error.to_string()))?;
            persist_stage.ok();
            Ok(HandlerOutcome::Committed)
        }
        .await;
        if outcome.is_err() {
            let _ = self.store.release_quota(quota_id).await;
        } else if let (Some(runtime), Some((bytes, media_type))) = (&self.pipeline, shadow_payload)
            && let Ok(built) = runtime.pipeline_for(&requirements).await
        {
            let session_key = session_id
                .map(|session| session.to_string())
                .unwrap_or_else(|| claim.job_id.to_string());
            let selected = crate::model_pipeline::spawn_shadow_evaluation(
                self.store.clone(),
                built,
                session_key,
                session_id,
                Some(claim.job_id),
                bytes,
                media_type,
                policy.clone(),
                Some(crate::model_pipeline::ShadowEvaluationUsage {
                    store: self.store.clone(),
                    owner,
                    session_id,
                    user_ref: user_ref.clone(),
                    key_prefix: format!("{}:{}", claim.job_id.0, claim.work_id.0),
                }),
            );
            if selected > 0 {
                tracing::debug!(selected, "spawned shadow model evaluations");
            }
        }
        outcome
    }
}

fn validate_qa_flag_threshold(policy: &TranscribePolicy) -> Result<(), HandlerError> {
    if let Some(threshold) = policy.qa_flag_threshold
        && (!threshold.is_finite() || !(0.0..=1.0).contains(&threshold))
    {
        return Err(HandlerError::new(
            "qa_flag_threshold must be between 0 and 1",
        ));
    }
    Ok(())
}

struct JobStageStore {
    store: Store,
    claim: Claim,
    audio_id: AudioObjectId,
    audio: serde_json::Value,
    policy: serde_json::Value,
}

#[async_trait]
impl StageStore for JobStageStore {
    async fn load_stage(
        &self,
        stage: &str,
        stage_index: i64,
        models: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, TranscribeError> {
        self.store
            .load_stage_result(
                &self.claim,
                stage,
                stage_index,
                self.audio_id,
                &self.audio,
                &self.policy,
                models,
            )
            .await
            .map_err(|error| TranscribeError(error.to_string()))
    }

    async fn save_stage(
        &self,
        stage: &str,
        stage_index: i64,
        models: &serde_json::Value,
        result: &serde_json::Value,
    ) -> Result<(), TranscribeError> {
        self.store
            .save_stage_result(
                &self.claim,
                stage,
                stage_index,
                self.audio_id,
                &self.audio,
                &self.policy,
                models,
                result,
            )
            .await
            .map_err(|error| TranscribeError(error.to_string()))
    }
}

fn audio_identity(audio: &AudioObject) -> serde_json::Value {
    serde_json::json!({
        "id": audio.id.0,
        "destination": audio.destination,
        "object_key": audio.object_key,
        "media_type": audio.media_type,
        "size_bytes": audio.size_bytes,
    })
}

fn estimate_processed_audio_seconds(size_bytes: i64, media_type: &str) -> i64 {
    let bytes_per_second = if media_type.contains("wav") || media_type.contains("pcm") {
        32_000
    } else {
        4_000
    };
    (size_bytes.max(0) + bytes_per_second - 1) / bytes_per_second.max(1)
}

fn apply_draft_hints(policy: &mut TranscribePolicy, drafts: &[DraftAnnotation]) {
    policy.hints.clear();
    if !policy.draft_hints {
        return;
    }
    let stream_id = policy.stream_id.unwrap_or(0);
    let channel_index = policy.channel_index.unwrap_or(0);
    let mut total = 0_usize;
    for draft in drafts {
        if draft.stream_id != stream_id || draft.channel_index != channel_index {
            continue;
        }
        let text = draft.text.trim();
        if text.is_empty() {
            continue;
        }
        let bounded: String = text.chars().take(512).collect();
        if total + bounded.chars().count() > 2048 {
            break;
        }
        total += bounded.chars().count();
        policy.hints.push(bounded);
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    embedder: Option<Arc<dyn Embedder>>,
    speaker_sources: crate::speaker_sources::SpeakerSourceRegistry,
    queues: Vec<String>,
    worker_id: String,
    compliance_profile: Option<ModelCompliance>,
    embedder_compliance: Option<ModelCompliance>,
    default_requirements: ComplianceRequirements,
    pipeline: Option<Arc<crate::model_pipeline::ModelPipelineRuntime>>,
    audit_sinks: Vec<String>,
    shutdown: crate::shutdown::Shutdown,
) {
    let scheduling = Arc::new(SchedulingState::default());
    run_with_scheduling(
        store,
        audio_stores,
        transcriber,
        embedder,
        speaker_sources,
        queues,
        worker_id,
        compliance_profile,
        embedder_compliance,
        default_requirements,
        pipeline,
        audit_sinks,
        scheduling,
        shutdown,
        true,
    )
    .await;
}

/// Runs worker slots with configured scheduling state and invented-text filter switch.
#[allow(clippy::too_many_arguments)]
pub async fn run_with_scheduling(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    embedder: Option<Arc<dyn Embedder>>,
    speaker_sources: crate::speaker_sources::SpeakerSourceRegistry,
    queues: Vec<String>,
    worker_id: String,
    compliance_profile: Option<ModelCompliance>,
    embedder_compliance: Option<ModelCompliance>,
    default_requirements: ComplianceRequirements,
    pipeline: Option<Arc<crate::model_pipeline::ModelPipelineRuntime>>,
    audit_sinks: Vec<String>,
    scheduling: Arc<SchedulingState>,
    shutdown: crate::shutdown::Shutdown,
    filter_invented_text: bool,
) {
    run_with_filter_controlled(
        store,
        audio_stores,
        transcriber,
        embedder,
        speaker_sources,
        queues,
        worker_id,
        compliance_profile,
        embedder_compliance,
        default_requirements,
        pipeline,
        audit_sinks,
        scheduling,
        shutdown,
        filter_invented_text,
        None,
        0,
        None,
    )
    .await;
}

/// Runs one worker slot with live runtime settings and concurrency gating.
#[allow(clippy::too_many_arguments)]
pub async fn run_with_filter_controlled(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    embedder: Option<Arc<dyn Embedder>>,
    speaker_sources: crate::speaker_sources::SpeakerSourceRegistry,
    queues: Vec<String>,
    worker_id: String,
    compliance_profile: Option<ModelCompliance>,
    embedder_compliance: Option<ModelCompliance>,
    default_requirements: ComplianceRequirements,
    pipeline: Option<Arc<crate::model_pipeline::ModelPipelineRuntime>>,
    audit_sinks: Vec<String>,
    scheduling: Arc<SchedulingState>,
    shutdown: crate::shutdown::Shutdown,
    filter_invented_text: bool,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
) {
    let handler = TranscriptionHandler {
        filter_invented_text,
        settings,
        slot_index,
        fallback_concurrency,
        store,
        audio_stores,
        transcriber,
        embedder,
        speaker_sources,
        compliance_profile,
        embedder_compliance,
        default_requirements,
        pipeline,
        audit_sinks,
    };
    let handler = MeteredHandler {
        inner: handler,
        scheduling,
    };
    let options = WorkerOptions {
        worker_id,
        kinds: vec![WorkKind::Transcribe],
        lease: Duration::from_secs(60),
        queues,
        retry_delay: Duration::from_secs(5),
    };
    run_loop(
        &handler.inner.store,
        &handler,
        &options,
        shutdown.subscribe(),
    )
    .await;
}

struct TrackEchoHandler {
    store: Store,
    audio_stores: AudioStoreRegistry,
    config: EchoConfig,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
}

#[derive(Deserialize)]
struct TrackEchoInput {
    session_id: SessionId,
    relationship: TrackRelationship,
}

#[async_trait]
impl WorkHandler for TrackEchoHandler {
    async fn ready(&self) -> bool {
        if let (Some(settings), Some(fallback)) = (&self.settings, self.fallback_concurrency)
            && settings.worker_concurrency(fallback).await <= self.slot_index
        {
            return false;
        }
        true
    }

    async fn handle(&self, claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        let stage = start_stage("track_echo");
        let owner = claim.resource_owner;
        let input: TrackEchoInput = serde_json::from_value(claim.input.clone())
            .map_err(|error| HandlerError::new(format!("invalid track echo input: {error}")))?;
        let relationship = input.relationship;
        let (_, mut local_transcript) = self
            .store
            .get_session_track_final_transcript(owner, input.session_id, relationship.local)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("local track transcript is not ready"))?;
        let (_, remote_transcript) = self
            .store
            .get_session_track_final_transcript(owner, input.session_id, relationship.remote)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("remote track transcript is not ready"))?;
        let local_audio = self
            .store
            .session_track_audio(owner, input.session_id, relationship.local)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("local track audio is not available"))?;
        let remote_audio = self
            .store
            .session_track_audio(owner, input.session_id, relationship.remote)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("remote track audio is not available"))?;
        let local_bytes = self.read_audio(&local_audio).await?;
        let remote_bytes = self.read_audio(&remote_audio).await?;
        let local_pcm = decode_pcm16k(&local_bytes, &local_audio.media_type)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let remote_pcm = decode_pcm16k(&remote_bytes, &remote_audio.media_type)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let config = match &self.settings {
            Some(settings) => settings.echo_config(self.config).await,
            None => self.config,
        };
        let report = mark_echo_utterances(
            &mut local_transcript,
            &remote_transcript,
            &local_pcm,
            &remote_pcm,
            &config,
        );
        tracing::info!(
            session_id = %input.session_id,
            marked_utterances = report.marked_utterances,
            marked_words = report.marked_words,
            "track echo post-processing complete"
        );
        let consumed_seconds = (local_pcm.len() + remote_pcm.len()) as f64 / 16_000.0;
        let usage = sap_store::NewUsageRecord::new(
            owner,
            "track_echo",
            sap_domain::usage_dimensions::AUDIO_SECONDS,
            consumed_seconds,
            sap_domain::UsageQuality::Measured,
        )
        .key(format!(
            "track_echo:{}:{}:audio_seconds",
            claim.job_id.0, claim.work_id.0
        ))
        .job(claim.job_id.0)
        .session(input.session_id.0)
        .stage("track_echo", claim.attempts);
        self.store
            .apply_track_echo_with_usage(claim, relationship.local, &local_transcript, Some(&usage))
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        stage.ok();
        Ok(HandlerOutcome::Committed)
    }
}

impl TrackEchoHandler {
    async fn read_audio(&self, audio: &AudioObject) -> Result<Vec<u8>, HandlerError> {
        let store = self.audio_stores.get(&audio.destination).ok_or_else(|| {
            HandlerError::new(format!("unknown destination {}", audio.destination))
        })?;
        let mut reader = store
            .get(&audio.object_key)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        Ok(bytes)
    }
}

pub async fn run_track_echo(
    store: Store,
    audio_stores: AudioStoreRegistry,
    queues: Vec<String>,
    worker_id: String,
    config: EchoConfig,
    shutdown: crate::shutdown::Shutdown,
) {
    run_track_echo_controlled(
        store,
        audio_stores,
        queues,
        worker_id,
        config,
        shutdown,
        None,
        0,
        None,
    )
    .await;
}

/// Runs one track-echo worker slot with live settings and concurrency gating.
#[allow(clippy::too_many_arguments)]
pub async fn run_track_echo_controlled(
    store: Store,
    audio_stores: AudioStoreRegistry,
    queues: Vec<String>,
    worker_id: String,
    config: EchoConfig,
    shutdown: crate::shutdown::Shutdown,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
) {
    let handler = TrackEchoHandler {
        store: store.clone(),
        audio_stores,
        config,
        settings,
        slot_index,
        fallback_concurrency,
    };
    let options = WorkerOptions {
        worker_id,
        kinds: vec![WorkKind::TrackEcho],
        lease: Duration::from_secs(60),
        queues,
        retry_delay: Duration::from_secs(5),
    };
    run_loop(&handler.store, &handler, &options, shutdown.subscribe()).await;
}

struct AssembleSessionHandler {
    store: Store,
    audio_stores: AudioStoreRegistry,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
}

#[derive(Deserialize)]
struct AssemblyInput {
    session_id: SessionId,
    #[serde(default)]
    stream_id: u16,
    #[serde(default)]
    channel_index: u16,
}

#[async_trait]
impl WorkHandler for AssembleSessionHandler {
    async fn ready(&self) -> bool {
        if let (Some(settings), Some(fallback)) = (&self.settings, self.fallback_concurrency)
            && settings.worker_concurrency(fallback).await <= self.slot_index
        {
            return false;
        }
        true
    }

    async fn handle(&self, claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        let stage = start_stage("assemble_session");
        let owner = claim.resource_owner;
        let input: AssemblyInput = serde_json::from_value(claim.input.clone())
            .map_err(|error| HandlerError::new(format!("invalid assembly input: {error}")))?;
        let session = self
            .store
            .get_session(owner, input.session_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("session disappeared"))?;
        if session.status != SessionStatus::Closed {
            return Err(HandlerError::new("session is not closed"));
        }
        let chunks: Vec<_> = self
            .store
            .list_session_chunks(owner, input.session_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .into_iter()
            .filter(|chunk| {
                chunk.stream_id == input.stream_id && chunk.channel_index == input.channel_index
            })
            .collect();
        if chunks.is_empty() {
            return Err(HandlerError::new("session stream has no audio chunks"));
        }
        for (expected, chunk) in chunks.iter().enumerate() {
            if chunk.sequence_index != expected as u64 {
                return Err(HandlerError::new(format!(
                    "chunk sequence gap: expected {expected}, found {}",
                    chunk.sequence_index
                )));
            }
        }
        let audio_store = self
            .audio_stores
            .get(&session.destination)
            .ok_or_else(|| HandlerError::new("session destination is unavailable"))?;
        let keys: Vec<String> = chunks
            .iter()
            .map(|chunk| chunk.object_key.clone())
            .collect();
        let source_store = audio_store.clone();
        let stream_keys = keys.clone();
        let stream: Pin<Box<dyn Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>> =
            Box::pin(async_stream::try_stream! {
                for key in stream_keys {
                    let mut reader = source_store
                        .get(&key)
                        .await
                        .map_err(|error| std::io::Error::other(error.to_string()))?;
                    let mut buffer = vec![0_u8; 64 * 1024];
                    loop {
                        let read = reader.read(&mut buffer).await?;
                        if read == 0 {
                            break;
                        }
                        yield bytes::Bytes::copy_from_slice(&buffer[..read]);
                    }
                }
            });
        let mut reader = StreamReader::new(stream);
        let key = format!(
            "sessions/{}/streams/{}/{}/final",
            input.session_id, input.stream_id, input.channel_index
        );
        crate::metering::begin_object_upload(
            &self.store,
            owner,
            None,
            &session.destination,
            &key,
            sap_store::StorageObjectKind::Audio,
            Some(input.session_id),
            None,
        )
        .await;
        let stored = match audio_store.put(&key, &mut reader).await {
            Ok(stored) => stored,
            Err(error) => {
                let _ = self
                    .store
                    .abort_storage_object(&session.destination, &key)
                    .await;
                return Err(HandlerError::new(error.to_string()));
            }
        };
        let size_bytes = match i64::try_from(stored.size) {
            Ok(size) => size,
            Err(_) => {
                let _ = self
                    .store
                    .abort_storage_object(&session.destination, &key)
                    .await;
                return Err(HandlerError::new("assembled audio is too large"));
            }
        };
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: session.destination,
            object_key: key,
            media_type: session.media_type,
            size_bytes,
        };
        let usage = sap_store::NewUsageRecord::new(
            owner,
            "assemble_session",
            sap_domain::usage_dimensions::BYTES,
            size_bytes as f64,
            sap_domain::UsageQuality::Measured,
        )
        .key(format!(
            "assemble_session:{}:{}:bytes",
            claim.job_id.0, claim.work_id.0
        ))
        .job(claim.job_id.0)
        .session(input.session_id.0)
        .stage("assemble_session", claim.attempts);
        let completion = self
            .store
            .complete_assembly_with_usage(claim, &audio, Some(&usage))
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        for key in keys.into_iter().chain(completion.deleted_object_keys) {
            if let Err(error) = audio_store.delete(&key).await {
                tracing::warn!(%error, "failed to delete assembled track object");
            }
        }
        stage.ok();
        Ok(HandlerOutcome::Committed)
    }
}

pub async fn run_session_assembly(
    store: Store,
    audio_stores: AudioStoreRegistry,
    queues: Vec<String>,
    worker_id: String,
    shutdown: crate::shutdown::Shutdown,
) {
    let scheduling = Arc::new(SchedulingState::default());
    run_session_assembly_with_scheduling(
        store,
        audio_stores,
        queues,
        worker_id,
        scheduling,
        shutdown,
    )
    .await;
}

pub async fn run_session_assembly_with_scheduling(
    store: Store,
    audio_stores: AudioStoreRegistry,
    queues: Vec<String>,
    worker_id: String,
    scheduling: Arc<SchedulingState>,
    shutdown: crate::shutdown::Shutdown,
) {
    run_session_assembly_controlled(
        store,
        audio_stores,
        queues,
        worker_id,
        scheduling,
        shutdown,
        None,
        0,
        None,
    )
    .await;
}

/// Runs one session-assembly worker slot with live settings, concurrency gating,
/// scheduling and graceful shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_session_assembly_controlled(
    store: Store,
    audio_stores: AudioStoreRegistry,
    queues: Vec<String>,
    worker_id: String,
    scheduling: Arc<SchedulingState>,
    shutdown: crate::shutdown::Shutdown,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
) {
    let handler = AssembleSessionHandler {
        store,
        audio_stores,
        settings,
        slot_index,
        fallback_concurrency,
    };
    let handler = MeteredHandler {
        inner: handler,
        scheduling,
    };
    let options = WorkerOptions {
        worker_id,
        kinds: vec![WorkKind::AssembleSession],
        lease: Duration::from_secs(60),
        queues,
        retry_delay: Duration::from_secs(5),
    };
    run_loop(
        &handler.inner.store,
        &handler,
        &options,
        shutdown.subscribe(),
    )
    .await;
}

fn model_identity_url(identity: &serde_json::Value) -> Option<String> {
    for key in ["base_url", "url", "endpoint"] {
        if let Some(value) = identity.get(key).and_then(serde_json::Value::as_str) {
            return Some(value.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use sap_audio_store::{AudioStore, LocalAudioStore};
    use sap_domain::DraftMode;
    use sap_domain::{AudioObject, AudioObjectId};
    use sap_processing::{
        ChunkedTranscriber, DiarizationTurn, Diarizer, PrimaryHttpTranscriber, ProcessingPipeline,
        SecondaryHttpTranscriber,
    };
    use sap_store::Store;
    use sap_worker::run_once;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

    async fn test_store() -> (
        tokio::sync::MutexGuard<'static, ()>,
        Store,
        sqlx::pool::PoolConnection<sqlx::Postgres>,
    ) {
        let guard = TEST_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let mut db_lock = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(424242)")
            .execute(&mut *db_lock)
            .await
            .unwrap();
        sqlx::query("TRUNCATE audio_objects, jobs, work_items, sessions CASCADE")
            .execute(store.pool())
            .await
            .unwrap();
        store
            .ensure_local_owner(
                crate::auth::LOCAL_TENANT_ID,
                crate::auth::LOCAL_APP_ID,
                crate::auth::LOCAL_PRINCIPAL_ID,
            )
            .await
            .unwrap();
        (guard, store, db_lock)
    }

    struct FlakyTranscriber {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl Transcriber for FlakyTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call == 0 {
                return Err(sap_processing::TranscribeError(
                    "first attempt failed".into(),
                ));
            }
            Ok(sap_domain::Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: "ok".into(),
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
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    struct StaticTranscriber;

    #[async_trait]
    impl Transcriber for StaticTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
            Ok(sap_domain::Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: "ok".into(),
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
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    struct ConstantEmbedder;

    #[async_trait]
    impl Embedder for ConstantEmbedder {
        async fn embed(
            &self,
            _audio: AudioInput<'_>,
        ) -> Result<Vec<f32>, sap_processing::TranscribeError> {
            Ok(vec![1.0, 0.0])
        }
    }

    async fn queue_local_audio_job(
        store: &Store,
        local: &Arc<LocalAudioStore>,
        label: &str,
    ) -> sap_domain::JobId {
        let id = AudioObjectId::new();
        let key = format!("{label}-{id}");
        let mut bytes: &[u8] = b"audio";
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        store
            .create_job(
                crate::auth::LOCAL_OWNER,
                id,
                serde_json::json!({"language": "en"}),
            )
            .await
            .unwrap()
    }

    async fn clear_local_quota(store: &Store) {
        for statement in [
            "DELETE FROM quota_policies WHERE tenant_id = $1",
            "DELETE FROM quota_usage WHERE tenant_id = $1",
            "DELETE FROM quota_reservation_items WHERE reservation_id IN \
                 (SELECT id FROM quota_reservations WHERE tenant_id = $1)",
            "DELETE FROM usage_records WHERE tenant_id = $1",
            "DELETE FROM usage_rollups WHERE tenant_id = $1",
            "DELETE FROM quota_reservations WHERE tenant_id = $1",
        ] {
            sqlx::query(statement)
                .bind(crate::auth::LOCAL_TENANT_ID.0)
                .execute(store.pool())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn batched_worker_streams_input_and_keeps_usage_split_by_tenant() {
        use sap_domain::{AppId, ResourceOwner, TenantId};
        let (_guard, store, _db_lock) = test_store().await;
        clear_local_quota(&store).await;
        let other_tenant = TenantId::new();
        let other_app = AppId::new();
        let other_name = format!("other-{}", uuid::Uuid::new_v4());
        store
            .create_tenant(other_tenant, &other_name)
            .await
            .unwrap();
        store
            .create_app(other_app, other_tenant, &other_name)
            .await
            .unwrap();
        let other_owner = ResourceOwner {
            tenant_id: other_tenant,
            app_id: other_app,
        };
        for tenant in [crate::auth::LOCAL_TENANT_ID, other_tenant] {
            sqlx::query("DELETE FROM quota_policies WHERE tenant_id = $1")
                .bind(tenant.0)
                .execute(store.pool())
                .await
                .unwrap();
            sqlx::query("DELETE FROM quota_usage WHERE tenant_id = $1")
                .bind(tenant.0)
                .execute(store.pool())
                .await
                .unwrap();
            sqlx::query("DELETE FROM usage_records WHERE tenant_id = $1")
                .bind(tenant.0)
                .execute(store.pool())
                .await
                .unwrap();
            sqlx::query("DELETE FROM usage_rollups WHERE tenant_id = $1")
                .bind(tenant.0)
                .execute(store.pool())
                .await
                .unwrap();
            store
                .set_quota_policy(
                    tenant,
                    "tenant",
                    &tenant.to_string(),
                    "processed_audio_seconds_month",
                    100,
                )
                .await
                .unwrap();
        }
        let root = std::env::temp_dir().join(format!("sap-worker-batch-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let local_job = queue_wav_audio_job(&store, &local, "tenant-local").await;
        let other_job = queue_wav_audio_job_for(&store, &local, other_owner, "tenant-other").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let transcriber: Arc<dyn Transcriber> = Arc::new(ChunkedTranscriber::with_batching(
            Box::new(StageAsr {
                calls: calls.clone(),
                fail_at: None,
            }),
            10_000,
            sap_processing::BatchConfig {
                batch_size: 4,
                batch_wait_ms: 20,
                max_parallel_segments: 4,
                ..sap_processing::BatchConfig::default()
            },
        ));
        assert!(transcriber.supports_reader());
        let handler = TranscriptionHandler {
            filter_invented_text: true,
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            store: store.clone(),
            audio_stores,
            transcriber,
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = transcribe_options("batch-usage-test");
        assert!(run_once(&store, &handler, &options).await.unwrap());
        assert!(run_once(&store, &handler, &options).await.unwrap());
        for (owner, job) in [
            (crate::auth::LOCAL_OWNER, local_job),
            (other_owner, other_job),
        ] {
            let snapshot = store.get_job(owner, job).await.unwrap().unwrap();
            assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        }
        for tenant in [crate::auth::LOCAL_TENANT_ID, other_tenant] {
            let used: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(used), 0)::bigint FROM quota_usage \
                 WHERE tenant_id = $1 AND dimension = 'processed_audio_seconds_month'",
            )
            .bind(tenant.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(used, 1, "each tenant charges only its own recording");
            let events: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM usage_records \
                 WHERE tenant_id = $1 AND dimension = 'audio_seconds' \
                   AND operation = 'transcribe' AND billable",
            )
            .bind(tenant.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(events, 1, "one usage event per recording/tenant");
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn processed_audio_quota_reserves_before_model_and_retries_are_charged_once() {
        let (_guard, store, _db_lock) = test_store().await;
        clear_local_quota(&store).await;
        let root = std::env::temp_dir().join(format!("sap-worker-quota-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        store
            .set_quota_policy(
                crate::auth::LOCAL_TENANT_ID,
                "tenant",
                &crate::auth::LOCAL_TENANT_ID.to_string(),
                "processed_audio_seconds_month",
                100,
            )
            .await
            .unwrap();
        let job = queue_local_audio_job(&store, &local, "retry").await;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(FlakyTranscriber {
                calls: calls.clone(),
            }),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "quota-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let reserved: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(reserved), 0)::bigint FROM quota_usage WHERE tenant_id = $1",
        )
        .bind(crate::auth::LOCAL_TENANT_ID.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(reserved, 0);
        let used: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(used), 0)::bigint FROM quota_usage WHERE tenant_id = $1",
        )
        .bind(crate::auth::LOCAL_TENANT_ID.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(used, 0);

        assert!(run_once(&store, &handler, &options).await.unwrap());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let used: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(used), 0)::bigint FROM quota_usage \
             WHERE tenant_id = $1 AND dimension = 'processed_audio_seconds_month'",
        )
        .bind(crate::auth::LOCAL_TENANT_ID.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(used, 1);
        let audit_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM usage_records \
             WHERE tenant_id = $1 AND dimension = 'audio_seconds' AND operation = 'transcribe' \
               AND billable",
        )
        .bind(crate::auth::LOCAL_TENANT_ID.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(audit_rows, 1);
        let failed_overhead: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM usage_records \
             WHERE tenant_id = $1 AND overhead_cause = 'failed_attempt' AND NOT billable",
        )
        .bind(crate::auth::LOCAL_TENANT_ID.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(failed_overhead, 1);

        store
            .set_quota_policy(
                crate::auth::LOCAL_TENANT_ID,
                "tenant",
                &crate::auth::LOCAL_TENANT_ID.to_string(),
                "processed_audio_seconds_month",
                0,
            )
            .await
            .unwrap();
        let _denied_job = queue_local_audio_job(&store, &local, "denied").await;
        let denied_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let denied_handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: AudioStoreRegistry::new(
                "local",
                std::collections::HashMap::from([(
                    "local".to_owned(),
                    local.clone() as Arc<dyn sap_audio_store::AudioStore>,
                )]),
            )
            .unwrap(),
            transcriber: Arc::new(FlakyTranscriber {
                calls: denied_calls.clone(),
            }),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(run_once(&store, &denied_handler, &options).await.unwrap());
        assert_eq!(
            denied_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "quota denial must happen before model invocation"
        );
        clear_local_quota(&store).await;
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn non_owner_worker_does_not_claim_transcribe_job_until_pipeline_loaded() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-worker-ready-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let job = queue_local_audio_job(&store, &local, "non-owner").await;

        let manifest_dir = root.join("manifests");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        let manifest_path = manifest_dir.join("asr.toml");
        std::fs::write(
            &manifest_path,
            r#"
schema = 1
id = "asr"
version = "1.0.0"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "s3://models/asr/v1.bin"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
        )
        .unwrap();
        let spec: sap_processing::PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://127.0.0.1:9\" }]").unwrap();
        let registry = sap_processing::ModelRegistry::load_paths(
            std::slice::from_ref(&manifest_path),
            sap_processing::CompliancePolicy::default(),
        )
        .unwrap();
        let pipeline = sap_processing::ValidatedPipeline::from_spec(
            &spec,
            &registry,
            &sap_processing::BackendRegistry::with_sidecar(),
        )
        .unwrap();
        let runtime = Arc::new(
            crate::model_pipeline::ModelPipelineRuntime::load_managed(
                crate::config::ModelPipelineConfig {
                    manifests: vec![manifest_path],
                    cache_dir: root.join("cache"),
                    compliance: sap_processing::CompliancePolicy::default(),
                    spec,
                    pipeline,
                    s3: sap_processing::S3WeightConfig {
                        endpoint: "http://localhost:9000".into(),
                        bucket: "models".into(),
                        region: "us-east-1".into(),
                        access_key_id: "key".into(),
                        secret_access_key: "secret".into(),
                        session_token: None,
                    },
                    window_ms: 30_000,
                    confidence: Default::default(),
                    speech_second_check: Default::default(),
                    filter_invented_text: true,
                    gpu_worker: crate::config::GpuWorkerConfig::default(),
                    worker_role: false,
                    asr_batch: sap_processing::BatchConfig::default(),
                },
                None,
                sap_processing::DeploymentCompliance::default(),
            )
            .await
            .unwrap(),
        );
        let options = WorkerOptions {
            worker_id: "non-owner".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        let non_owner = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: Arc::new(StaticTranscriber),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: Some(runtime),
            audit_sinks: Vec::new(),
        };
        assert!(!non_owner.ready().await);
        assert!(
            !run_once(&store, &non_owner, &options).await.unwrap(),
            "a node without the loaded pipeline must not claim transcribe work"
        );
        let status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE job_id = $1")
            .bind(job.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM work_items WHERE job_id = $1")
            .bind(job.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(status, "pending");
        assert_eq!(attempts, 0, "a skipped claim must not consume an attempt");

        let owner = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(StaticTranscriber),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(owner.ready().await);
        assert!(run_once(&store, &owner, &options).await.unwrap());
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn worker_stores_final_transcript_for_queued_job() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello",
                "language": "en",
                "tokens": [{"text": "hello", "confidence": 0.9, "start": 0.0, "end": 0.5}]
            })))
            .mount(&server)
            .await;

        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-server-test-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let id = AudioObjectId::new();
        let key = id.to_string();
        let mut bytes: &[u8] = b"audio";
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let job = store
            .create_job(
                crate::auth::LOCAL_OWNER,
                id,
                serde_json::json!({"language": "en"}),
            )
            .await
            .unwrap();

        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(SecondaryHttpTranscriber::new(server.uri())),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "test-worker".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());

        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let result = snapshot.result.unwrap();
        assert_eq!(result["utterances"][0]["text"], "hello");
        assert_eq!(result["model_provenance"][0]["model"], "whisper-large-v3");
        assert_eq!(result["model_provenance"][0]["version"], "large-v3");
        assert_eq!(result["model_provenance"][0]["purpose"], "asr");
        assert_eq!(result["model_provenance"][0]["status"], "succeeded");
        let final_transcripts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM transcripts WHERE job_id = $1 AND status = 'final'",
        )
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(final_transcripts, 1);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    struct SpeakerTranscriber;

    #[async_trait]
    impl Transcriber for SpeakerTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
            Ok(sap_domain::Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 800,
                    text: "thanks Dr. Alice Smith".into(),
                    speaker: Some(sap_domain::Speaker {
                        id: "speaker_00".into(),
                        external_id: None,
                        name: None,
                    }),
                    words: vec![
                        sap_domain::Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 200,
                            text: "thanks".into(),
                            confidence: None,
                            estimated: false,
                        },
                        sap_domain::Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 200,
                            end_ms: 400,
                            text: " Dr.".into(),
                            confidence: None,
                            estimated: false,
                        },
                        sap_domain::Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 400,
                            end_ms: 600,
                            text: " Alice".into(),
                            confidence: None,
                            estimated: false,
                        },
                        sap_domain::Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 600,
                            end_ms: 800,
                            text: " Smith".into(),
                            confidence: None,
                            estimated: false,
                        },
                    ],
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
            })
        }
    }

    fn wav_16k() -> Vec<u8> {
        let data_len: u32 = 16_000;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&16_000_u32.to_le_bytes());
        bytes.extend_from_slice(&32_000_u32.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(44 + data_len as usize, 0);
        bytes
    }

    async fn queue_speaker_job(
        store: &Store,
        local: &Arc<LocalAudioStore>,
        policy: serde_json::Value,
        label: &str,
    ) -> sap_domain::JobId {
        let id = AudioObjectId::new();
        let key = format!("{label}-{id}");
        let wav = wav_16k();
        let mut bytes: &[u8] = &wav;
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: wav.len() as i64,
                },
            )
            .await
            .unwrap();
        store
            .create_job(crate::auth::LOCAL_OWNER, id, policy)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn worker_applies_speaker_labels_name_replacement_and_channel_settings() {
        let (_guard, store, _db_lock) = test_store().await;
        let root =
            std::env::temp_dir().join(format!("sap-worker-speaker-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let external_id = format!("alice-{}", uuid::Uuid::new_v4());
        let speaker_id = store
            .create_speaker(
                crate::auth::LOCAL_OWNER,
                &external_id,
                Some("Alice"),
                &["Dr. Alice Smith".into()],
            )
            .await
            .unwrap();
        let sample = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: "unused-sample".into(),
            media_type: "audio/wav".into(),
            size_bytes: 1,
        };
        store
            .add_speaker_sample(
                crate::auth::LOCAL_OWNER,
                speaker_id,
                &sample,
                &[1.0, 0.0],
                "unknown@unknown",
            )
            .await
            .unwrap();

        let options = WorkerOptions {
            worker_id: "speaker-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: Arc::new(SpeakerTranscriber),
            embedder: Some(Arc::new(ConstantEmbedder)),
            speaker_sources: crate::speaker_sources::SpeakerSourceRegistry::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Local,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };

        // Top-level label override + default replacement.
        let mut labels = serde_json::Map::new();
        labels.insert(external_id.clone(), serde_json::json!("Clinician"));
        let job = queue_speaker_job(
            &store,
            &local,
            serde_json::json!({
                "language": "en",
                "speaker_labels": labels
            }),
            "top-level",
        )
        .await;
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let result = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        let utterance = &result["utterances"][0];
        assert_eq!(utterance["speaker"]["name"], "Clinician");
        assert_eq!(utterance["text"], "thanks Clinician");
        let words = utterance["words"].as_array().unwrap();
        assert_eq!(
            words
                .iter()
                .map(|word| word["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["thanks", " Clinician"]
        );
        assert_eq!(words[1]["start_ms"], 200);
        assert_eq!(words[1]["end_ms"], 800);

        // Channel 1 overrides the label; replacement flag falls back to top level.
        let mut channel_labels = serde_json::Map::new();
        channel_labels.insert(external_id.clone(), serde_json::json!("ChannelClinician"));
        let job = queue_speaker_job(
            &store,
            &local,
            serde_json::json!({
                "language": "en",
                "channel_index": 1,
                "speaker_labels": labels,
                "channel_speakers": [
                    {},
                    { "speaker_labels": channel_labels }
                ]
            }),
            "channel",
        )
        .await;
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let result = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        let utterance = &result["utterances"][0];
        assert_eq!(utterance["speaker"]["name"], "ChannelClinician");
        assert_eq!(utterance["text"], "thanks ChannelClinician");

        // Opting out of replacement still resolves the speaker label.
        let mut labels = serde_json::Map::new();
        labels.insert(external_id.clone(), serde_json::json!("Clinician"));
        let job = queue_speaker_job(
            &store,
            &local,
            serde_json::json!({
                "language": "en",
                "speaker_labels": labels,
                "replace_labels_in_transcript": false
            }),
            "no-replace",
        )
        .await;
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let result = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        let utterance = &result["utterances"][0];
        assert_eq!(utterance["speaker"]["name"], "Clinician");
        assert_eq!(utterance["text"], "thanks Dr. Alice Smith");

        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn worker_resolves_named_api_source_and_reports_skipped_ids() {
        let server = MockServer::start().await;
        let wav = sap_processing::pcm16k_to_wav(&vec![0_i16; 1600]).unwrap();
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/u1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .insert_header("Cache-Control", "max-age=3600")
                    .set_body_bytes(wav),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/bad"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .set_body_bytes(b"not audio".to_vec()),
            )
            .mount(&server)
            .await;

        let (_guard, store, _db_lock) = test_store().await;
        store
            .allow_speaker_source(crate::auth::LOCAL_APP_ID, "directory")
            .await
            .unwrap();
        let root = std::env::temp_dir().join(format!("sap-source-worker-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let id = AudioObjectId::new();
        let key = id.to_string();
        let audio_wav = sap_processing::pcm16k_to_wav(&vec![0_i16; 1600]).unwrap();
        let mut bytes: &[u8] = &audio_wav;
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: i64::try_from(audio_wav.len()).unwrap(),
                },
            )
            .await
            .unwrap();
        let job = store
            .create_job(
                crate::auth::LOCAL_OWNER,
                id,
                serde_json::json!({
                    "language": "en",
                    "speaker_source": {
                        "name": "directory",
                        "user_ids": ["u1", "missing", "bad"]
                    }
                }),
            )
            .await
            .unwrap();
        let source = crate::speaker_sources::ExternalApiSource::new(
            "directory",
            &server.uri(),
            &[],
            None,
            7200,
            None,
            sap_processing::ComplianceDeclaration::default(),
        )
        .unwrap();
        let registry =
            crate::speaker_sources::SpeakerSourceRegistry::new(std::collections::HashMap::from([
                (
                    "directory".to_owned(),
                    Arc::new(source) as Arc<dyn crate::speaker_sources::SpeakerSource>,
                ),
            ]));
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(StaticTranscriber),
            embedder: Some(Arc::new(ConstantEmbedder)),
            speaker_sources: registry,
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "source-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        assert_eq!(
            snapshot.result.unwrap()["skipped_speaker_ids"],
            serde_json::json!(["missing", "bad"])
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn worker_rejects_external_source_disallowed_by_job_compliance() {
        let server = MockServer::start().await;
        let (_guard, store, _db_lock) = test_store().await;
        store
            .allow_speaker_source(crate::auth::LOCAL_APP_ID, "directory")
            .await
            .unwrap();
        let root =
            std::env::temp_dir().join(format!("sap-source-compliance-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let id = AudioObjectId::new();
        let key = id.to_string();
        let audio_wav = sap_processing::pcm16k_to_wav(&vec![0_i16; 1600]).unwrap();
        let mut bytes: &[u8] = &audio_wav;
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: i64::try_from(audio_wav.len()).unwrap(),
                },
            )
            .await
            .unwrap();
        let job = store
            .create_job(
                crate::auth::LOCAL_OWNER,
                id,
                serde_json::json!({
                    "language": "en",
                    "speaker_source": {
                        "name": "directory",
                        "user_ids": ["u1"]
                    },
                    "compliance": {
                        "level": "private",
                        "zero_retention": true,
                        "allow_foreign_residency": false
                    }
                }),
            )
            .await
            .unwrap();
        let source = crate::speaker_sources::ExternalApiSource::new(
            "directory",
            &server.uri(),
            &[],
            None,
            7200,
            None,
            sap_processing::ComplianceDeclaration::default(),
        )
        .unwrap();
        let registry =
            crate::speaker_sources::SpeakerSourceRegistry::new(std::collections::HashMap::from([
                (
                    "directory".to_owned(),
                    Arc::new(source) as Arc<dyn crate::speaker_sources::SpeakerSource>,
                ),
            ]));
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(StaticTranscriber),
            embedder: Some(Arc::new(ConstantEmbedder)),
            speaker_sources: registry,
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "source-compliance-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        assert!(
            snapshot
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("compliance policy")),
            "job error should explain compliance rejection: {:?}",
            snapshot.last_error
        );
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "disallowed source must not be fetched"
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn worker_annotates_keyterms_and_reports_unsupported_models() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "um the secretterm report",
                "language": "en",
                "tokens": [
                    {"text": "the", "confidence": 0.9, "start": 0.0, "end": 0.2},
                    {"text": " secretterm", "confidence": 0.8, "start": 0.2, "end": 0.6},
                    {"text": " report", "confidence": 0.9, "start": 0.6, "end": 1.0}
                ]
            })))
            .mount(&server)
            .await;

        let (_guard, store, _db_lock) = test_store().await;
        let root =
            std::env::temp_dir().join(format!("sap-worker-keyterm-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let id = AudioObjectId::new();
        let key = id.to_string();
        let mut bytes: &[u8] = b"audio";
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let job = store
            .create_job(
                crate::auth::LOCAL_OWNER,
                id,
                serde_json::json!({
                    "language": "en",
                    "prompt": "A board meeting.",
                    "keyterms": ["secretterm", {"keys": ["secretterm", "secret term"]}],
                    "find_replace": [{"key": "report", "value": "summary", "replace": true}],
                    "filter_filler_words": true
                }),
            )
            .await
            .unwrap();

        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(SecondaryHttpTranscriber::new(server.uri())),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "keyterm-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());

        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let result = snapshot.result.unwrap();
        assert_eq!(result["utterances"][0]["text"], "the secretterm summary");
        let words = result["utterances"][0]["words"].as_array().unwrap();
        assert_eq!(
            words
                .iter()
                .map(|word| word["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["the", "secretterm", "summary"]
        );
        assert_eq!(words[2]["start_ms"], 600);
        assert_eq!(words[2]["end_ms"], 1000);
        let keyterms = result["utterances"][0]["keyterms"].as_array().unwrap();
        assert_eq!(keyterms.len(), 2);
        let keyterm = keyterms
            .iter()
            .find(|entry| entry["key"] == "secretterm")
            .unwrap();
        assert_eq!(keyterm["value"], "secretterm");
        assert_eq!(keyterm["start_index"], 4);
        assert_eq!(keyterm["end_index"], 14);
        assert_eq!(keyterm["confidence"], 1.0);
        assert_eq!(keyterm["replaced"], false);
        let rewritten = keyterms
            .iter()
            .find(|entry| entry["key"] == "report")
            .unwrap();
        assert_eq!(rewritten["value"], "summary");
        assert_eq!(rewritten["start_index"], 15);
        assert_eq!(rewritten["end_index"], 22);
        assert_eq!(rewritten["replaced"], true);
        let warnings = result["warnings"].as_array().unwrap();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("keyterm biasing"))
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("prompts"))
        );
        assert!(
            !warnings
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("secretterm"))
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn worker_resolves_mode_biasing_and_find_replace_end_to_end() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": {"content": "see § 5 cf. foo"},
                    "logprobs": []
                }]
            })))
            .mount(&server)
            .await;

        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-worker-mode-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let id = AudioObjectId::new();
        let key = id.to_string();
        let mut bytes: &[u8] = b"audio";
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                crate::auth::LOCAL_OWNER,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let job = store
            .create_job(
                crate::auth::LOCAL_OWNER,
                id,
                serde_json::json!({
                    "mode": "legal",
                    "find_replace": [{"key": "foo", "value": "bar", "replace": true}]
                }),
            )
            .await
            .unwrap();
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(PrimaryHttpTranscriber::new(server.uri())),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "mode-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let content = body["messages"][0]["content"].as_array().unwrap();
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect();
        assert_eq!(
            texts[1],
            "Legal domain: transcribe case law and citations precisely."
        );
        assert_eq!(
            texts[2],
            "Use these key terms for guidance: amicus curiae,subpoena,jury selection,voir dire"
        );

        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let result = snapshot.result.unwrap();
        assert_eq!(result["utterances"][0]["text"], "see section 5 cf. bar");
        let words = result["utterances"][0]["words"].as_array().unwrap();
        assert_eq!(
            words
                .iter()
                .map(|word| word["text"].as_str().unwrap())
                .collect::<Vec<_>>()
                .concat(),
            "see section 5 cf. bar"
        );
        let keyterms = result["utterances"][0]["keyterms"].as_array().unwrap();
        let section = keyterms.iter().find(|entry| entry["key"] == "§").unwrap();
        assert_eq!(section["value"], "section");
        assert_eq!(section["replaced"], true);
        assert_eq!(
            (
                section["start_index"].as_i64(),
                section["end_index"].as_i64()
            ),
            (Some(4), Some(11))
        );
        let compare = keyterms.iter().find(|entry| entry["key"] == "cf.").unwrap();
        assert_eq!(compare["value"], "compare");
        assert_eq!(compare["replaced"], false);
        assert_eq!(
            (
                compare["start_index"].as_i64(),
                compare["end_index"].as_i64()
            ),
            (Some(14), Some(17))
        );
        let bar = keyterms.iter().find(|entry| entry["key"] == "foo").unwrap();
        assert_eq!(bar["value"], "bar");
        assert_eq!(bar["replaced"], true);
        assert_eq!(
            (bar["start_index"].as_i64(), bar["end_index"].as_i64()),
            (Some(18), Some(21))
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn assembly_concatenates_chunks_verifies_sequence_and_queues_transcription() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-assembly-test-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let stores: std::collections::HashMap<String, Arc<dyn AudioStore>> =
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn AudioStore>,
            )]);
        let registry = AudioStoreRegistry::new("local", stores).unwrap();
        let session = store
            .create_session(
                crate::auth::LOCAL_OWNER,
                "local",
                DraftMode::Client,
                "audio/wav",
                serde_json::json!({"language": "en"}),
            )
            .await
            .unwrap();
        for (sequence, payload) in [(0_u64, b"hello ".as_slice()), (1_u64, b"world".as_slice())] {
            let key = format!("sessions/{session}/chunks/0/0/{sequence:020}");
            let mut reader: &[u8] = payload;
            local.put(&key, &mut reader).await.unwrap();
            store
                .add_session_chunk(
                    crate::auth::LOCAL_OWNER,
                    session,
                    0,
                    0,
                    sequence,
                    &key,
                    payload.len() as i64,
                )
                .await
                .unwrap();
        }
        let job = store
            .close_session(crate::auth::LOCAL_OWNER, session)
            .await
            .unwrap()[0];

        let registry_for_assembly = registry.clone();
        let handler = AssembleSessionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            store: store.clone(),
            audio_stores: registry_for_assembly,
        };
        let options = WorkerOptions {
            worker_id: "assembly-test".into(),
            kinds: vec![WorkKind::AssembleSession],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());

        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert!(!snapshot.job.audio_id.0.is_nil());
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Running);
        let mut reader = local
            .get(&format!("sessions/{session}/streams/0/0/final"))
            .await
            .unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"hello world");
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM work_items WHERE job_id = $1 AND kind = 'transcribe' AND status = 'pending'",
        )
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(pending, 1);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello world", "language": "en", "tokens": []
            })))
            .mount(&server)
            .await;
        let transcriber = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: registry,
            transcriber: Arc::new(SecondaryHttpTranscriber::new(server.uri())),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let transcribe_options = WorkerOptions {
            worker_id: "transcribe-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(
            run_once(&store, &transcriber, &transcribe_options)
                .await
                .unwrap()
        );
        let transcript = store
            .get_session_transcript(crate::auth::LOCAL_OWNER, session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(transcript.utterances[0].text, "hello world");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    struct StageAsr {
        calls: Arc<AtomicUsize>,
        fail_at: Option<usize>,
    }

    #[async_trait]
    impl Transcriber for StageAsr {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_at == Some(call) {
                return Err(sap_processing::TranscribeError("asr window failed".into()));
            }
            Ok(sap_domain::Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: format!("window-{call}"),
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
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }

        fn model_identity(&self) -> serde_json::Value {
            serde_json::json!({"kind": "stage-asr", "model": "test"})
        }
    }

    struct StageDiarizer {
        calls: Arc<AtomicUsize>,
        fail_at: Option<usize>,
        embedding_model: Option<&'static str>,
    }

    #[async_trait]
    impl Diarizer for StageDiarizer {
        async fn diarize(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, sap_processing::TranscribeError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_at == Some(call) {
                return Err(sap_processing::TranscribeError("diarization failed".into()));
            }
            Ok(vec![DiarizationTurn {
                start_ms: 0,
                end_ms: 3000,
                speaker: "speaker_00".into(),
            }])
        }

        async fn diarize_output(
            &self,
            audio: AudioInput<'_>,
            policy: &TranscribePolicy,
        ) -> Result<sap_processing::diarization::DiarizationOutput, sap_processing::TranscribeError>
        {
            let turns = self.diarize(audio, policy).await?;
            let speaker_embeddings = self
                .embedding_model
                .map(|_| {
                    vec![sap_processing::diarization::SpeakerEmbedding {
                        speaker: "speaker_00".into(),
                        embedding: vec![1.0, 0.0],
                    }]
                })
                .unwrap_or_default();
            Ok(sap_processing::diarization::DiarizationOutput {
                turns,
                speaker_embeddings,
            })
        }

        fn embedding_model_id(&self) -> Option<&str> {
            self.embedding_model
        }

        fn model_identity(&self) -> serde_json::Value {
            serde_json::json!({"kind": "stage-diarizer", "model": "test"})
        }
    }

    struct StageEmbedder {
        calls: Arc<AtomicUsize>,
        fail_at: Option<usize>,
    }

    #[async_trait]
    impl Embedder for StageEmbedder {
        async fn embed(
            &self,
            _audio: AudioInput<'_>,
        ) -> Result<Vec<f32>, sap_processing::TranscribeError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_at == Some(call) {
                return Err(sap_processing::TranscribeError("embedding failed".into()));
            }
            Ok(vec![1.0, 0.0])
        }

        fn model(&self) -> sap_processing::ModelInfo {
            sap_processing::ModelInfo::new("test-embedder", "1")
        }
    }

    fn stage_transcriber(
        asr_calls: Arc<AtomicUsize>,
        asr_fail_at: Option<usize>,
        diarize_calls: Arc<AtomicUsize>,
        diarize_fail_at: Option<usize>,
    ) -> Arc<dyn Transcriber> {
        stage_transcriber_with_embeddings(
            asr_calls,
            asr_fail_at,
            diarize_calls,
            diarize_fail_at,
            None,
        )
    }

    fn stage_transcriber_with_embeddings(
        asr_calls: Arc<AtomicUsize>,
        asr_fail_at: Option<usize>,
        diarize_calls: Arc<AtomicUsize>,
        diarize_fail_at: Option<usize>,
        embedding_model: Option<&'static str>,
    ) -> Arc<dyn Transcriber> {
        let pipeline = ProcessingPipeline::new(
            Box::new(ChunkedTranscriber::new(
                Box::new(StageAsr {
                    calls: asr_calls,
                    fail_at: asr_fail_at,
                }),
                1000,
            )),
            Some(Box::new(StageDiarizer {
                calls: diarize_calls,
                fail_at: diarize_fail_at,
                embedding_model,
            })),
        );
        Arc::new(crate::cluster::LoadTrackingTranscriber::new(
            Arc::new(pipeline),
            Arc::new(std::sync::atomic::AtomicU32::new(0)),
        ))
    }

    async fn queue_wav_audio_job(
        store: &Store,
        local: &Arc<LocalAudioStore>,
        label: &str,
    ) -> sap_domain::JobId {
        queue_wav_audio_job_for(store, local, crate::auth::LOCAL_OWNER, label).await
    }

    async fn queue_wav_audio_job_for(
        store: &Store,
        local: &Arc<LocalAudioStore>,
        owner: sap_domain::ResourceOwner,
        label: &str,
    ) -> sap_domain::JobId {
        let id = AudioObjectId::new();
        let key = format!("{label}-{id}.wav");
        let samples: Vec<i16> = (0..40_000)
            .map(|index| {
                let t = (index % 16_000) as f32 / 16_000.0;
                let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
                let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let tone = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                    + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
                ((tone * envelope * 0.6).clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
            })
            .collect();
        let wav = sap_processing::pcm16k_to_wav(&samples).unwrap();
        let mut bytes: &[u8] = &wav;
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(
                owner,
                &AudioObject {
                    id,
                    destination: "local".into(),
                    object_key: key,
                    media_type: "audio/wav".into(),
                    size_bytes: i64::try_from(wav.len()).unwrap(),
                },
            )
            .await
            .unwrap();
        store
            .create_job(owner, id, serde_json::json!({"language": "en"}))
            .await
            .unwrap()
    }

    fn transcribe_options(worker_id: &str) -> WorkerOptions {
        WorkerOptions {
            worker_id: worker_id.into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        }
    }

    fn local_registry(local: &Arc<LocalAudioStore>) -> AudioStoreRegistry {
        AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn retry_after_asr_window_failure_only_runs_missing_windows() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-stage-asr-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let job = queue_wav_audio_job(&store, &local, "asr").await;
        let asr_calls = Arc::new(AtomicUsize::new(0));
        let diarize_calls = Arc::new(AtomicUsize::new(0));
        let first = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(asr_calls.clone(), Some(1), diarize_calls.clone(), None),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = transcribe_options("stage-asr-a");
        assert!(run_once(&store, &first, &options).await.unwrap());
        assert_eq!(asr_calls.load(Ordering::SeqCst), 2);
        assert_eq!(diarize_calls.load(Ordering::SeqCst), 1);
        let saved: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM processing_stage_results \
             WHERE job_id = $1 AND stage = 'asr_segment'",
        )
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(saved, 1);

        let retry = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(asr_calls.clone(), None, diarize_calls.clone(), None),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &retry, &transcribe_options("stage-asr-b"))
                .await
                .unwrap()
        );
        assert_eq!(
            asr_calls.load(Ordering::SeqCst),
            5,
            "only segments after the failure should be transcribed again"
        );
        assert_eq!(diarize_calls.load(Ordering::SeqCst), 1);
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let result = snapshot.result.unwrap();
        let texts: Vec<&str> = result["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .map(|utterance| utterance["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, vec!["window-0", "window-2", "window-3 window-4"]);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn wrapped_non_streaming_transcriber_resumes_saved_asr_windows() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-stage-wrap-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let job = queue_wav_audio_job(&store, &local, "wrap").await;
        let asr_calls = Arc::new(AtomicUsize::new(0));
        let diarize_calls = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let wrapped = Arc::new(crate::cluster::LoadTrackingTranscriber::new(
            stage_transcriber(asr_calls.clone(), Some(1), diarize_calls.clone(), None),
            active,
        ));
        let first = TranscriptionHandler {
            filter_invented_text: true,
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: wrapped.clone(),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = transcribe_options("stage-wrap-a");
        assert!(run_once(&store, &first, &options).await.unwrap());
        assert_eq!(asr_calls.load(Ordering::SeqCst), 2);
        assert_eq!(diarize_calls.load(Ordering::SeqCst), 1);
        let saved: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM processing_stage_results \
             WHERE job_id = $1 AND stage = 'asr_segment'",
        )
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(saved, 1, "wrapped non-streaming path must persist segments");

        let retry = TranscriptionHandler {
            filter_invented_text: true,
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            store: store.clone(),
            audio_stores,
            transcriber: wrapped,
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &retry, &transcribe_options("stage-wrap-b"))
                .await
                .unwrap()
        );
        assert_eq!(
            asr_calls.load(Ordering::SeqCst),
            5,
            "retry must skip the saved first segment through LoadTrackingTranscriber"
        );
        assert_eq!(
            diarize_calls.load(Ordering::SeqCst),
            1,
            "retry must reuse saved diarization too"
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn retry_after_diarization_failure_runs_asr_on_retry() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-stage-dia-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let job = queue_wav_audio_job(&store, &local, "diarize").await;
        let asr_calls = Arc::new(AtomicUsize::new(0));
        let diarize_calls = Arc::new(AtomicUsize::new(0));
        let first = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(asr_calls.clone(), None, diarize_calls.clone(), Some(0)),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &first, &transcribe_options("stage-dia-a"))
                .await
                .unwrap()
        );
        assert_eq!(asr_calls.load(Ordering::SeqCst), 0);
        assert_eq!(diarize_calls.load(Ordering::SeqCst), 1);
        let saved: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM processing_stage_results \
             WHERE job_id = $1 AND stage = 'diarization'",
        )
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(saved, 0);

        let retry = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(asr_calls.clone(), None, diarize_calls.clone(), None),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &retry, &transcribe_options("stage-dia-b"))
                .await
                .unwrap()
        );
        assert_eq!(
            asr_calls.load(Ordering::SeqCst),
            4,
            "diarization retry runs ASR once speaker boundaries are available"
        );
        assert_eq!(diarize_calls.load(Ordering::SeqCst), 2);
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        assert_eq!(
            snapshot.result.unwrap()["utterances"][0]["speaker"]["id"],
            "speaker_00"
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn retry_after_speaker_matching_failure_reuses_asr_and_diarization() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-stage-match-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let external_id = format!("speaker-{}", uuid::Uuid::new_v4());
        let speaker_id = store
            .create_speaker(crate::auth::LOCAL_OWNER, &external_id, Some("Alex"), &[])
            .await
            .unwrap();
        let sample_audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("sample-{}.wav", uuid::Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 1,
        };
        store
            .add_speaker_sample(
                crate::auth::LOCAL_OWNER,
                speaker_id,
                &sample_audio,
                &[1.0, 0.0],
                "test-embedder@1",
            )
            .await
            .unwrap();
        let job = queue_wav_audio_job(&store, &local, "match").await;
        let asr_calls = Arc::new(AtomicUsize::new(0));
        let diarize_calls = Arc::new(AtomicUsize::new(0));
        let embed_calls = Arc::new(AtomicUsize::new(0));
        let first = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(asr_calls.clone(), None, diarize_calls.clone(), None),
            embedder: Some(Arc::new(StageEmbedder {
                calls: embed_calls.clone(),
                fail_at: Some(0),
            })),
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &first, &transcribe_options("stage-match-a"))
                .await
                .unwrap()
        );
        assert_eq!(asr_calls.load(Ordering::SeqCst), 4);
        assert_eq!(diarize_calls.load(Ordering::SeqCst), 1);
        assert_eq!(embed_calls.load(Ordering::SeqCst), 1);

        let retry = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(asr_calls.clone(), None, diarize_calls.clone(), None),
            embedder: Some(Arc::new(StageEmbedder {
                calls: embed_calls.clone(),
                fail_at: None,
            })),
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &retry, &transcribe_options("stage-match-b"))
                .await
                .unwrap()
        );
        assert_eq!(
            asr_calls.load(Ordering::SeqCst),
            4,
            "speaker matching retry must not repeat ASR"
        );
        assert_eq!(
            diarize_calls.load(Ordering::SeqCst),
            1,
            "speaker matching retry must not repeat diarization"
        );
        assert_eq!(embed_calls.load(Ordering::SeqCst), 2);
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let speaker = &snapshot.result.unwrap()["utterances"][0]["speaker"];
        assert_eq!(speaker["external_id"].as_str(), Some(external_id.as_str()));
        assert_eq!(speaker["name"], "Alex");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn precomputed_diarization_embeddings_match_without_reembedding() {
        let (_guard, store, _db_lock) = test_store().await;
        let root =
            std::env::temp_dir().join(format!("sap-stage-precomputed-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        let external_id = format!("speaker-{}", uuid::Uuid::new_v4());
        let speaker_id = store
            .create_speaker(crate::auth::LOCAL_OWNER, &external_id, Some("Alex"), &[])
            .await
            .unwrap();
        let sample_audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("sample-{}.wav", uuid::Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 1,
        };
        store
            .add_speaker_sample(
                crate::auth::LOCAL_OWNER,
                speaker_id,
                &sample_audio,
                &[1.0, 0.0],
                "test-embedder@1",
            )
            .await
            .unwrap();
        let job = queue_wav_audio_job(&store, &local, "precomputed").await;
        let asr_calls = Arc::new(AtomicUsize::new(0));
        let diarize_calls = Arc::new(AtomicUsize::new(0));
        let embed_calls = Arc::new(AtomicUsize::new(0));
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber_with_embeddings(
                asr_calls,
                None,
                diarize_calls,
                None,
                Some("test-embedder@1"),
            ),
            embedder: Some(Arc::new(StageEmbedder {
                calls: embed_calls.clone(),
                fail_at: None,
            })),
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &handler, &transcribe_options("stage-precomputed"))
                .await
                .unwrap()
        );
        assert_eq!(embed_calls.load(Ordering::SeqCst), 0);
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let speaker = &snapshot.result.unwrap()["utterances"][0]["speaker"];
        assert_eq!(speaker["external_id"].as_str(), Some(external_id.as_str()));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn stale_model_samples_are_excluded_from_matching() {
        let (_guard, store, _db_lock) = test_store().await;
        let root = std::env::temp_dir().join(format!("sap-stage-stale-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = local_registry(&local);
        for (external_id, embedding, model) in [
            (
                format!("legacy-{}", uuid::Uuid::new_v4()),
                [1.0, 0.0],
                "old-model",
            ),
            (
                format!("current-{}", uuid::Uuid::new_v4()),
                [0.0, 1.0],
                "test-embedder@1",
            ),
        ] {
            let speaker_id = store
                .create_speaker(crate::auth::LOCAL_OWNER, &external_id, None, &[])
                .await
                .unwrap();
            let sample_audio = AudioObject {
                id: AudioObjectId::new(),
                destination: "local".into(),
                object_key: format!("sample-{}.wav", uuid::Uuid::new_v4()),
                media_type: "audio/wav".into(),
                size_bytes: 1,
            };
            store
                .add_speaker_sample(
                    crate::auth::LOCAL_OWNER,
                    speaker_id,
                    &sample_audio,
                    &embedding,
                    model,
                )
                .await
                .unwrap();
        }
        let job = queue_wav_audio_job(&store, &local, "stale").await;
        let embed_calls = Arc::new(AtomicUsize::new(0));
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: stage_transcriber(
                Arc::new(AtomicUsize::new(0)),
                None,
                Arc::new(AtomicUsize::new(0)),
                None,
            ),
            embedder: Some(Arc::new(StageEmbedder {
                calls: embed_calls.clone(),
                fail_at: None,
            })),
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        assert!(
            run_once(&store, &handler, &transcribe_options("stage-stale"))
                .await
                .unwrap()
        );
        assert_eq!(embed_calls.load(Ordering::SeqCst), 1);
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        let speaker = &snapshot.result.unwrap()["utterances"][0]["speaker"];
        assert!(speaker["external_id"].is_null());
        let _ = tokio::fs::remove_dir_all(root).await;
    }
    fn echo_speech(pcm: &mut [i16], start_ms: usize, end_ms: usize, amplitude: f32, seed: f32) {
        let start = start_ms * 16;
        let end = end_ms * 16;
        for (offset, sample) in pcm[start..end].iter_mut().enumerate() {
            let t = offset as f32 / 16_000.0;
            let envelope = 0.35 + 0.65 * ((t * (6.0 + seed) * std::f32::consts::TAU).sin().abs());
            let carrier = (t * (170.0 + seed * 40.0) * std::f32::consts::TAU).sin();
            *sample = (amplitude * envelope * carrier * f32::from(i16::MAX)) as i16;
        }
    }

    fn echo_utterance(
        text: &str,
        start_ms: u64,
        end_ms: u64,
        speaker: Option<sap_domain::Speaker>,
    ) -> sap_domain::Utterance {
        sap_domain::Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: text.into(),
            speaker,
            words: Vec::new(),
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
        }
    }

    #[tokio::test]
    async fn track_echo_handler_marks_echo_preserves_speakers_and_usage() {
        let (_guard, store, _db_lock) = test_store().await;
        clear_local_quota(&store).await;
        let root = std::env::temp_dir().join(format!("sap-echo-worker-{}", uuid::Uuid::new_v4()));
        let local_store = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local_store.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let local_track = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 0,
        };
        let remote_track = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 1,
        };
        let relationship = sap_domain::TrackRelationship {
            local: local_track,
            remote: remote_track,
        };
        let owner = crate::auth::LOCAL_OWNER;
        let session = store
            .create_session_with_relationships(
                owner,
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
                &[relationship],
            )
            .await
            .unwrap();
        store
            .create_recording(
                owner,
                session,
                sap_domain::RecordingSource::Upload,
                None,
                Some(1),
                None,
            )
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET status = 'closed', closed_at = now() WHERE id = $1")
            .bind(session.0)
            .execute(store.pool())
            .await
            .unwrap();
        let mut remote_pcm = vec![0_i16; 32_000];
        echo_speech(&mut remote_pcm, 500, 1500, 0.6, 0.0);
        let mut local_pcm = vec![0_i16; 32_000];
        echo_speech(&mut local_pcm, 0, 300, 0.8, 2.9);
        let delay = 100 * 16;
        for (index, sample) in remote_pcm.iter().enumerate() {
            let target_index = index + delay;
            if target_index < local_pcm.len() {
                local_pcm[target_index] = (f32::from(*sample) * 0.25) as i16;
            }
        }
        let local_wav = sap_processing::pcm16k_to_wav(&local_pcm).unwrap();
        let remote_wav = sap_processing::pcm16k_to_wav(&remote_pcm).unwrap();
        let mut local_audio_id = AudioObjectId::new();
        let mut remote_audio_id = AudioObjectId::new();
        for (track, audio_id, bytes) in [
            (local_track, &mut local_audio_id, local_wav),
            (remote_track, &mut remote_audio_id, remote_wav),
        ] {
            let key = format!("track-{}-{audio_id}.wav", track.channel_index);
            let mut reader: &[u8] = &bytes;
            local_store.put(&key, &mut reader).await.unwrap();
            store
                .create_audio(
                    owner,
                    &AudioObject {
                        id: *audio_id,
                        destination: "local".into(),
                        object_key: key,
                        media_type: "audio/wav".into(),
                        size_bytes: i64::try_from(bytes.len()).unwrap(),
                    },
                )
                .await
                .unwrap();
        }
        let local_job = sap_domain::JobId::new();
        let remote_job = sap_domain::JobId::new();
        let speaker = sap_domain::Speaker {
            id: "local-speaker".into(),
            external_id: Some("local-user".into()),
            name: Some("Local".into()),
        };
        let local_transcript = sap_domain::Transcript {
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![
                echo_utterance("own words", 0, 300, Some(speaker.clone())),
                echo_utterance("hello how are you today", 600, 1600, Some(speaker.clone())),
            ],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        };
        let remote_transcript = sap_domain::Transcript {
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![echo_utterance(
                "hello how are you today",
                500,
                1500,
                Some(sap_domain::Speaker {
                    id: "remote-speaker".into(),
                    external_id: Some("remote-user".into()),
                    name: Some("Remote".into()),
                }),
            )],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        };
        for (job_id, track, audio_id, transcript) in [
            (local_job, local_track, local_audio_id, &local_transcript),
            (
                remote_job,
                remote_track,
                remote_audio_id,
                &remote_transcript,
            ),
        ] {
            sqlx::query(
                "INSERT INTO jobs \
                 (id, session_id, audio_id, policy, status, queue, priority, tenant_id, app_id) \
                 VALUES ($1, $2, $3, '{}'::jsonb, 'succeeded', 'default', 0, $4, $5)",
            )
            .bind(job_id.0)
            .bind(session.0)
            .bind(audio_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(store.pool())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO session_jobs \
                 (session_id, stream_id, channel_index, job_id, tenant_id, app_id) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(session.0)
            .bind(i32::from(track.stream_id))
            .bind(i32::from(track.channel_index))
            .bind(job_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(store.pool())
            .await
            .unwrap();
            let content = serde_json::to_value(transcript).unwrap();
            sqlx::query(
                "INSERT INTO transcripts \
                 (id, job_id, session_id, audio_id, status, content, stream_id, channel_index, \
                  tenant_id, app_id) \
                 VALUES ($1, $2, $3, $4, 'final', $5, $6, $7, $8, $9)",
            )
            .bind(uuid::Uuid::new_v4())
            .bind(job_id.0)
            .bind(session.0)
            .bind(audio_id.0)
            .bind(&content)
            .bind(i32::from(track.stream_id))
            .bind(i32::from(track.channel_index))
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(store.pool())
            .await
            .unwrap();
        }
        let echo_job = sap_domain::JobId::new();
        sqlx::query(
            "INSERT INTO jobs \
             (id, session_id, policy, status, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, '{}'::jsonb, 'queued', 'default', 0, $3, $4)",
        )
        .bind(echo_job.0)
        .bind(session.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
        let input = serde_json::json!({
            "session_id": session,
            "relationship": relationship,
        });
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, 'track_echo', $3, 'pending', 3, 'default', 0, $4, $5)",
        )
        .bind(sap_domain::WorkId::new().0)
        .bind(echo_job.0)
        .bind(&input)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
        let usage_before: i64 =
            sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE operation = 'track_echo'")
                .fetch_one(store.pool())
                .await
                .unwrap();
        let handler = TrackEchoHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            store: store.clone(),
            audio_stores,
            config: sap_processing::EchoConfig::default(),
        };
        let options = WorkerOptions {
            worker_id: "echo-test".into(),
            kinds: vec![WorkKind::TrackEcho],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let transcripts = store.get_session_transcripts(owner, session).await.unwrap();
        let local_entry = transcripts
            .iter()
            .find(|entry| {
                entry.stream_id == Some(local_track.stream_id)
                    && entry.channel_index == Some(local_track.channel_index)
            })
            .unwrap();
        assert_eq!(local_entry.transcript.utterances.len(), 2);
        let echo = local_entry.transcript.utterances[1]
            .echo
            .as_ref()
            .expect("local echo marked");
        assert!(echo.reason.contains("remote"));
        assert_eq!(
            local_entry.transcript.utterances[1]
                .speaker
                .as_ref()
                .unwrap()
                .name
                .as_deref(),
            Some("Local")
        );
        assert!(local_entry.transcript.utterances[0].echo.is_none());
        let remote_entry = transcripts
            .iter()
            .find(|entry| entry.channel_index == Some(remote_track.channel_index))
            .unwrap();
        assert!(remote_entry.transcript.utterances[0].echo.is_none());
        let echo_status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
            .bind(echo_job.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(echo_status, "succeeded");
        let usage_after: i64 =
            sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE operation = 'track_echo'")
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(usage_after, usage_before + 1);
        let events = store
            .list_recording_events(
                owner,
                store
                    .get_recording_by_session(owner, session)
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                0,
                100,
            )
            .await
            .unwrap();
        let event = events
            .iter()
            .rev()
            .find(|event| {
                event.event_type == "transcript"
                    && event.payload["stream_id"] == i64::from(local_track.stream_id)
            })
            .unwrap();
        assert_eq!(
            event.payload["transcript"]["utterances"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            event.payload["transcript"]["utterances"][0]["text"],
            "own words"
        );
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "status" && event.payload["status"] == "ready")
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    struct InventedCreditTranscriber;

    #[async_trait]
    impl Transcriber for InventedCreditTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
            Ok(sap_domain::Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: sap_domain::TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![sap_domain::Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "Hello. Subtitles by the Amara.org community".into(),
                    speaker: None,
                    words: vec![
                        sap_domain::Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 500,
                            text: "Hello.".into(),
                            confidence: Some(0.9),
                            estimated: false,
                        },
                        sap_domain::Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 500,
                            end_ms: 1_000,
                            text: " Subtitles by the Amara.org community".into(),
                            confidence: Some(0.9),
                            estimated: false,
                        },
                    ],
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
            })
        }
    }

    #[tokio::test]
    async fn worker_filters_invented_output_and_audits_counts_without_text() {
        let (_guard, store, _db_lock) = test_store().await;
        let root =
            std::env::temp_dir().join(format!("sap-worker-invented-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let job = queue_local_audio_job(&store, &local, "invented").await;
        let handler = TranscriptionHandler {
            settings: None,
            slot_index: 0,
            fallback_concurrency: None,
            filter_invented_text: true,
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(InventedCreditTranscriber),
            embedder: None,
            speaker_sources: Default::default(),
            compliance_profile: None,
            embedder_compliance: None,
            default_requirements: ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            pipeline: None,
            audit_sinks: Vec::new(),
        };
        let options = WorkerOptions {
            worker_id: "invented-test".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());
        let snapshot = store
            .get_job(crate::auth::LOCAL_OWNER, job)
            .await
            .unwrap()
            .unwrap();
        let result = snapshot.result.unwrap();
        assert_eq!(result["utterances"][0]["text"], "Hello.");
        assert_eq!(result["invented_text_removed"]["subtitle_credit"], 1);
        assert!(
            result["utterances"][0]["flag_reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|reason| reason == "subtitle_credit")
        );
        let parameters: serde_json::Value = sqlx::query_scalar(
            "SELECT parameters FROM model_audit_records WHERE job_id = $1 \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(parameters["invented_text_removed"]["subtitle_credit"], 1);
        assert_eq!(
            parameters["invented_text_removed"]["reasons"],
            serde_json::json!(["subtitle_credit"])
        );
        assert!(!parameters.to_string().contains("Amara"));
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}

#[cfg(test)]
mod hint_tests {
    use super::*;

    fn draft(stream_id: u16, channel_index: u16, text: &str) -> DraftAnnotation {
        DraftAnnotation {
            draft_id: None,
            revision: None,
            stream_id,
            channel_index,
            start_ms: 0,
            end_ms: 100,
            text: text.into(),
        }
    }

    #[test]
    fn client_supplied_hints_are_ignored_and_only_matching_part_drafts_apply() {
        let policy = serde_json::json!({
            "draft_hints": true,
            "stream_id": 1,
            "channel_index": 0,
            "hints": ["injected client hint"],
        });
        let mut policy: TranscribePolicy = serde_json::from_value(policy).unwrap();
        assert!(policy.hints.is_empty());
        apply_draft_hints(
            &mut policy,
            &[
                draft(0, 0, "other stream"),
                draft(1, 1, "other channel"),
                draft(1, 0, "matching draft"),
            ],
        );
        assert_eq!(policy.hints, vec!["matching draft".to_owned()]);
        assert_eq!(
            serde_json::to_value(&policy).unwrap()["hints"],
            serde_json::json!(["matching draft"])
        );
    }

    #[test]
    fn hints_are_cleared_when_disabled() {
        let json = serde_json::json!({"draft_hints": false, "hints": ["injected"]});
        let mut policy: TranscribePolicy = serde_json::from_value(json).unwrap();
        apply_draft_hints(&mut policy, &[draft(0, 0, "draft")]);
        assert!(policy.hints.is_empty());
    }

    #[test]
    fn validates_qa_flag_threshold_range() {
        let policy = TranscribePolicy {
            qa_flag_threshold: Some(0.9),
            ..Default::default()
        };
        assert!(validate_qa_flag_threshold(&policy).is_ok());
        for invalid in [-0.1, 1.1, f64::NAN] {
            let policy = TranscribePolicy {
                qa_flag_threshold: Some(invalid),
                ..Default::default()
            };
            assert!(validate_qa_flag_threshold(&policy).is_err());
        }
    }
    struct ModelListTranscriber {
        models: Vec<sap_processing::ModelInfo>,
    }

    #[async_trait]
    impl Transcriber for ModelListTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
            Err(sap_processing::TranscribeError::new("not used"))
        }

        fn models(&self) -> Vec<sap_processing::ModelInfo> {
            self.models.clone()
        }
    }

    #[test]
    fn transcriber_provenance_is_not_appended_when_pipeline_already_scoped_it() {
        let transcriber = ModelListTranscriber {
            models: vec![
                sap_processing::ModelInfo::new("private-asr", "1"),
                sap_processing::ModelInfo::new("third-party-asr", "1"),
            ],
        };
        let mut transcript = sap_domain::Transcript {
            language_evidence: None,
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: sap_domain::TranscriptStatus::Final,
            language: None,
            languages: Vec::new(),
            utterances: Vec::new(),
            model_provenance: vec![sap_domain::ModelProvenance {
                model: "private-asr".into(),
                version: "1".into(),
                purpose: sap_domain::ModelPurpose::Asr,
                status: sap_domain::ModelStatus::Succeeded,
                error: None,
                manifest_id: None,
            }],
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        };
        ensure_transcriber_provenance(&mut transcript, &transcriber);
        assert_eq!(transcript.model_provenance.len(), 1);
        assert_eq!(transcript.model_provenance[0].model, "private-asr");

        let mut empty = sap_domain::Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            model_provenance: Vec::new(),
            ..transcript
        };
        ensure_transcriber_provenance(&mut empty, &transcriber);
        assert_eq!(empty.model_provenance.len(), 2);
    }
}
