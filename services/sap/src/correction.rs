//! Rolling-correction worker: re-transcribe completed live windows and publish spans.

use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::AudioStoreRegistry;
use sap_domain::{
    CorrectionEvent, CorrectionRange, ResourceOwner, RollingCorrectionConfig, SessionId,
    Transcript, TranscriptStatus,
};
use sap_processing::{
    AudioInput, StreamingAudioDecoder, TranscribePolicy, Transcriber, decode_pcm16k,
    diff_fast_vs_accurate, pcm16k_to_wav,
};
use sap_store::{CorrectionWindowRecord, Store};

use crate::scheduling::{SchedulingState, WorkClass};

/// Re-transcription timeout for one correction window.
const CORRECTION_TIMEOUT: Duration = Duration::from_secs(30);

/// Extra decoded audio read on each side of a correction window.
const CORRECTION_CACHE_PADDING_MS: u64 = 2_000;

/// Handler that claims and processes live rolling-correction windows.
pub struct CorrectionHandler {
    /// Durable store.
    pub store: Store,
    /// Configured audio destinations.
    pub audio_stores: AudioStoreRegistry,
    /// Higher-accuracy transcription model.
    pub transcriber: Arc<dyn Transcriber>,
    /// Whether invented model output filters run on accurate transcripts.
    pub filter_invented_text: bool,
}

impl CorrectionHandler {
    /// Claims and processes at most one pending correction window.
    ///
    /// Returns `true` when a window was claimed, including skipped windows.
    #[tracing::instrument(skip_all, level = "debug", fields(worker_id = %worker_id))]
    pub async fn process_next(
        &self,
        worker_id: &str,
        lease: Duration,
    ) -> Result<bool, sap_store::StoreError> {
        let scheduling = SchedulingState::default();
        self.process_next_with(worker_id, lease, &scheduling).await
    }

    /// Claims and processes one window with the configured role limits and metrics.
    #[tracing::instrument(skip_all, level = "debug", fields(worker_id = %worker_id))]
    pub async fn process_next_with(
        &self,
        worker_id: &str,
        lease: Duration,
        scheduling: &SchedulingState,
    ) -> Result<bool, sap_store::StoreError> {
        let Some(window) = self.store.claim_correction_window(worker_id, lease).await? else {
            return Ok(false);
        };
        let window_id = window.id;
        let age = Duration::from_millis(u64::try_from(window.age_ms.max(0)).unwrap_or(0));
        scheduling.metrics.record_wait(WorkClass::Correction, age);
        if scheduling
            .correction_age_limit()
            .is_some_and(|max_age| age > max_age)
        {
            tracing::info!(window_id = %window_id, "rolling correction skipped: too late");
            self.store
                .skip_correction_window(window_id, worker_id, "too late to be useful")
                .await?;
            scheduling
                .metrics
                .record_skip(WorkClass::Correction, "too_late");
            return Ok(true);
        }
        if self
            .store
            .session_has_final_transcript(window.owner, window.session_id)
            .await?
        {
            self.store
                .skip_correction_window(window_id, worker_id, "final transcript exists")
                .await?;
            scheduling
                .metrics
                .record_skip(WorkClass::Correction, "final_exists");
            return Ok(true);
        }
        let _run = scheduling.metrics.start_run(WorkClass::Correction);
        let owner = window.owner;
        let session_id = window.session_id;
        let attribution = sap_telemetry::MeasurementAttribution {
            tenant_id: Some(owner.tenant_id.0),
            app_id: Some(owner.app_id.0),
            session_id: Some(session_id.0),
            stage: Some("rolling_correction".into()),
            attempt: window.attempts,
            machine: Some(sap_telemetry::machine_id()),
            key_prefix: Some(format!("correction:{}:{}", window.id, window.attempts)),
            ..sap_telemetry::MeasurementAttribution::default()
        };
        match sap_telemetry::with_measurement_attribution(attribution, self.process_window(&window))
            .await
        {
            Ok(event) => {
                let usage = event.as_ref().map(|_| {
                    let (model, model_version) =
                        crate::usage::transcriber_model(self.transcriber.as_ref());
                    sap_store::NewUsageRecord::new(
                        window.owner,
                        "rolling_correction",
                        sap_domain::usage_dimensions::AUDIO_SECONDS,
                        (window.end_ms.saturating_sub(window.start_ms)) as f64 / 1000.0,
                        sap_domain::UsageQuality::Measured,
                    )
                    .key(format!(
                        "rolling_correction:{}:{}:audio_seconds",
                        window.id, window.attempts
                    ))
                    .session(window.session_id.0)
                    .stage("rolling_correction", window.attempts)
                    .machine(worker_id)
                    .model(model, model_version)
                });
                self.store
                    .complete_correction_window_with_usage(
                        window_id,
                        worker_id,
                        event.as_ref(),
                        usage.as_ref(),
                    )
                    .await?;
            }
            Err(error) => {
                tracing::warn!(%error, window_id = %window_id, "rolling correction skipped");
                let usage = sap_store::NewUsageRecord::new(
                    window.owner,
                    "rolling_correction",
                    sap_domain::usage_dimensions::ATTEMPTS,
                    1.0,
                    sap_domain::UsageQuality::Estimated,
                )
                .key(format!(
                    "failed_attempt:rolling_correction:{}:{}:attempts",
                    window.id, window.attempts
                ))
                .session(window.session_id.0)
                .stage("rolling_correction", window.attempts)
                .machine(worker_id)
                .overhead(sap_domain::OverheadCause::FailedAttempt);
                self.store
                    .fail_correction_window_with_usage(window_id, worker_id, &error, Some(&usage))
                    .await?;
                scheduling
                    .metrics
                    .record_skip(WorkClass::Correction, "failed");
            }
        }
        Ok(true)
    }

    async fn process_window(
        &self,
        window: &CorrectionWindowRecord,
    ) -> Result<Option<CorrectionEvent>, String> {
        if self
            .store
            .session_has_final_transcript(window.owner, window.session_id)
            .await
            .map_err(|error| error.to_string())?
        {
            return Ok(None);
        }
        let session = self
            .store
            .get_session(window.owner, window.session_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "session disappeared".to_owned())?;
        let config = RollingCorrectionConfig::from_policy(&session.policy);
        if !config.enabled {
            return Ok(None);
        }
        let audio_store = self
            .audio_stores
            .get(&session.destination)
            .ok_or_else(|| "session destination is unavailable".to_owned())?;
        let pcm = match cached_window_pcm(
            &self.store,
            audio_store.as_ref(),
            window.owner,
            window.session_id,
            window.start_ms,
            window.end_ms,
        )
        .await?
        {
            Some(pcm) => pcm,
            None => {
                let chunks = self
                    .store
                    .list_session_chunks(window.owner, window.session_id)
                    .await
                    .map_err(|error| error.to_string())?;
                if chunks.is_empty() {
                    return Err("session has no audio chunks".into());
                }
                let mut chunk_bytes = Vec::with_capacity(chunks.len());
                for chunk in &chunks {
                    let mut reader = audio_store
                        .get(&chunk.object_key)
                        .await
                        .map_err(|error| error.to_string())?;
                    let mut bytes = Vec::new();
                    tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut bytes)
                        .await
                        .map_err(|error| error.to_string())?;
                    chunk_bytes.push(bytes);
                }
                let pcm = decode_session_chunks(&chunk_bytes, &session.media_type).await?;
                let start =
                    usize::try_from(window.start_ms.saturating_mul(16)).unwrap_or(usize::MAX);
                let end = usize::try_from(window.end_ms.saturating_mul(16)).unwrap_or(usize::MAX);
                let start = start.min(pcm.len());
                let end = end.min(pcm.len()).max(start);
                if end == start {
                    return Ok(None);
                }
                pcm[start..end].to_vec()
            }
        };
        let wav = pcm16k_to_wav(&pcm).map_err(|error| error.to_string())?;
        let policy = correction_policy(&session.policy, window.owner);
        let mut accurate = tokio::time::timeout(
            CORRECTION_TIMEOUT,
            self.transcriber.transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            ),
        )
        .await
        .map_err(|_| format!("rolling correction timed out after {CORRECTION_TIMEOUT:?}"))?
        .map_err(|error| error.to_string())?;
        filter_correction_output(&mut accurate, &policy, self.filter_invented_text);
        let fast = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Provisional,
            language: accurate.language.clone(),
            utterances: window.fast_utterances.clone(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: accurate.languages.clone(),
        };
        let spans = diff_fast_vs_accurate(&fast, &accurate);
        if spans.is_empty() {
            return Ok(None);
        }
        Ok(Some(CorrectionEvent {
            window_id: window.id,
            session_id: window.session_id,
            window: CorrectionRange {
                start_ms: window.start_ms,
                end_ms: window.end_ms,
            },
            spans,
        }))
    }
}

fn correction_policy(
    session_policy: &serde_json::Value,
    owner: sap_domain::ResourceOwner,
) -> TranscribePolicy {
    let mut policy: TranscribePolicy =
        serde_json::from_value(session_policy.clone()).unwrap_or_default();
    policy.hints.clear();
    crate::apply_tenant_batch_isolation(&mut policy, owner);
    policy
}

async fn cached_window_pcm(
    store: &Store,
    audio_store: &dyn sap_audio_store::AudioStore,
    owner: ResourceOwner,
    session_id: SessionId,
    start_ms: u64,
    end_ms: u64,
) -> Result<Option<Vec<i16>>, String> {
    let start_sample = start_ms.saturating_mul(16);
    let end_sample = end_ms.saturating_mul(16);
    if end_sample <= start_sample {
        return Ok(None);
    }
    let tracks = store
        .session_track_keys(owner, session_id)
        .await
        .map_err(|error| error.to_string())?;
    if tracks.len() != 1 {
        // shortcut: correction windows carry no track id, so multi-track sessions use
        // the full decode fallback; add per-track windows before optimising multi-track.
        return Ok(None);
    }
    let (stream_id, channel_index) = tracks[0];
    let padding = CORRECTION_CACHE_PADDING_MS.saturating_mul(16);
    let padded_start = start_sample.saturating_sub(padding);
    let padded_end = end_sample.saturating_add(padding);
    let selected = store
        .list_session_audio_cache_range(
            owner,
            session_id,
            stream_id,
            channel_index,
            padded_start,
            padded_end,
        )
        .await
        .map_err(|error| error.to_string())?;
    let Some(first) = selected.first() else {
        return Ok(None);
    };
    if first.start_sample > start_sample {
        return Ok(None);
    }
    let mut expected = first.end_sample;
    for segment in selected.iter().skip(1) {
        if segment.start_sample != expected {
            return Ok(None);
        }
        expected = segment.end_sample;
    }
    let Some(last) = selected.last() else {
        return Ok(None);
    };
    if last.end_sample < end_sample {
        return Ok(None);
    }
    let offset = first.start_sample;
    let mut pcm = Vec::new();
    for segment in &selected {
        let Ok(mut reader) = audio_store.get(&segment.object_key).await else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        if tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut bytes)
            .await
            .is_err()
        {
            return Ok(None);
        }
        let expected_len = segment.end_sample.saturating_sub(segment.start_sample);
        if bytes.len() % 2 != 0 || u64::try_from(bytes.len() / 2).ok() != Some(expected_len) {
            return Ok(None);
        }
        pcm.extend(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair)),
        );
    }
    let slice_start = usize::try_from(start_sample.saturating_sub(offset)).unwrap_or(usize::MAX);
    let slice_end = usize::try_from(end_sample.saturating_sub(offset)).unwrap_or(usize::MAX);
    if slice_start >= slice_end || slice_end > pcm.len() {
        return Ok(None);
    }
    Ok(Some(pcm[slice_start..slice_end].to_vec()))
}

async fn decode_session_chunks(chunks: &[Vec<u8>], media_type: &str) -> Result<Vec<i16>, String> {
    if chunks.iter().all(|chunk| chunk.starts_with(b"RIFF")) {
        let mut pcm = Vec::new();
        for chunk in chunks {
            let samples = decode_pcm16k(chunk, media_type)
                .await
                .map_err(|error| error.to_string())?;
            pcm.extend(samples);
        }
        return Ok(pcm);
    }
    if let Ok(mut decoder) = StreamingAudioDecoder::new() {
        let mut ok = true;
        let mut pcm = Vec::new();
        for chunk in chunks {
            if decoder.push_into(chunk, &mut pcm).await.is_err() {
                ok = false;
                break;
            }
        }
        if ok {
            decoder.end_input();
            loop {
                match decoder.next_pcm().await {
                    Ok(Some(samples)) => pcm.extend(samples),
                    Ok(None) => break,
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if ok && !pcm.is_empty() {
            return Ok(pcm);
        }
    }
    let mut pcm = Vec::new();
    for chunk in chunks {
        if let Ok(samples) = decode_pcm16k(chunk, media_type).await {
            pcm.extend(samples);
        }
    }
    if pcm.is_empty() {
        return Err("cannot decode session audio for rolling correction".into());
    }
    Ok(pcm)
}

fn filter_correction_output(transcript: &mut Transcript, policy: &TranscribePolicy, enabled: bool) {
    if enabled {
        let keyterms = policy.resolved().keyterms;
        sap_processing::filter_transcript(transcript, keyterms.as_deref(), false);
    }
}

/// Runs the rolling-correction worker loop for one worker slot.
pub async fn run(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    worker_id: String,
    filter_invented_text: bool,
) {
    run_controlled(
        store,
        audio_stores,
        transcriber,
        worker_id,
        filter_invented_text,
        None,
        0,
        None,
        Arc::new(SchedulingState::default()),
        crate::shutdown::Shutdown::new(),
    )
    .await;
}

/// Runs a correction worker slot with configured limits, metrics, and graceful shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_scheduled(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    worker_id: String,
    scheduling: Arc<SchedulingState>,
    shutdown: crate::shutdown::Shutdown,
    filter_invented_text: bool,
) {
    run_controlled(
        store,
        audio_stores,
        transcriber,
        worker_id,
        filter_invented_text,
        None,
        0,
        None,
        scheduling,
        shutdown,
    )
    .await;
}

/// Runs one correction slot with live settings, concurrency gating, scheduling and shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_controlled(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    worker_id: String,
    fallback_filter_invented_text: bool,
    settings: Option<crate::settings::SettingsRuntime>,
    slot_index: usize,
    fallback_concurrency: Option<usize>,
    scheduling: Arc<SchedulingState>,
    shutdown: crate::shutdown::Shutdown,
) {
    let mut drain = shutdown.subscribe();
    loop {
        if shutdown.is_draining() {
            return;
        }
        if let (Some(settings), Some(fallback)) = (&settings, fallback_concurrency)
            && settings.rolling_correction_concurrency(fallback).await <= slot_index
        {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
                () = crate::shutdown::wait_for_drain(&mut drain) => return,
            }
            continue;
        }
        let filter_invented_text = match &settings {
            Some(settings) => {
                settings
                    .filter_invented_text(fallback_filter_invented_text)
                    .await
            }
            None => fallback_filter_invented_text,
        };
        let handler = CorrectionHandler {
            store: store.clone(),
            audio_stores: audio_stores.clone(),
            transcriber: transcriber.clone(),
            filter_invented_text,
        };
        match handler
            .process_next_with(&worker_id, Duration::from_secs(60), &scheduling)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(250)) => {}
                    () = crate::shutdown::wait_for_drain(&mut drain) => return,
                }
            }
            Err(error) => {
                tracing::error!(%error, "rolling correction worker iteration failed");
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                    () = crate::shutdown::wait_for_drain(&mut drain) => return,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use sap_domain::{InventedTextRemovals, TranscriptStatus, Utterance};

    use super::*;

    fn transcript(text: &str) -> Transcript {
        Transcript {
            language_evidence: None,
            invented_text_removed: InventedTextRemovals::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Provisional,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1_000,
                text: text.into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                language: None,
                language_confidence: None,
                language_source: None,
                echo: None,
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        }
    }

    #[test]
    fn correction_filter_strips_credit_and_honors_off_switch() {
        let policy = TranscribePolicy::default();
        let mut accurate = transcript("Hello. Subtitles by the Amara.org community");
        filter_correction_output(&mut accurate, &policy, true);
        assert_eq!(accurate.utterances[0].text, "Hello.");
        assert_eq!(accurate.invented_text_removed.subtitle_credit, 1);

        let mut disabled = transcript("Hello. Subtitles by the Amara.org community");
        filter_correction_output(&mut disabled, &policy, false);
        assert_eq!(
            disabled.utterances[0].text,
            "Hello. Subtitles by the Amara.org community"
        );
        assert!(disabled.invented_text_removed.is_empty());
    }

    #[test]
    fn correction_policy_scopes_batch_isolation_to_owner() {
        let owner = sap_domain::ResourceOwner {
            tenant_id: sap_domain::TenantId::new(),
            app_id: sap_domain::AppId::new(),
        };
        let policy = correction_policy(
            &serde_json::json!({"hints": ["secret"], "language": "en"}),
            owner,
        );
        assert!(policy.hints.is_empty());
        assert_eq!(
            policy.batch_isolation_key,
            Some(format!("{}:{}", owner.tenant_id.0, owner.app_id.0))
        );
    }

    #[tokio::test]
    async fn decode_session_chunks_streams_more_than_30s_audio() {
        let compressed =
            include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
        let chunks: Vec<Vec<u8>> = compressed.chunks(4096).map(<[u8]>::to_vec).collect();
        let pcm = decode_session_chunks(&chunks, "audio/webm").await.unwrap();
        let mut reference = StreamingAudioDecoder::new().unwrap();
        let mut expected = Vec::new();
        for chunk in compressed.chunks(4096) {
            reference.push_into(chunk, &mut expected).await.unwrap();
        }
        reference.end_input();
        while let Some(samples) = reference.next_pcm().await.unwrap() {
            expected.extend(samples);
        }
        assert!(expected.len() > 30 * 16_000);
        assert_eq!(pcm.len(), expected.len());
    }
}
