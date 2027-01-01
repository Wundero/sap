//! Rolling-correction worker: re-transcribe completed live windows and publish spans.

use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::AudioStoreRegistry;
use sap_domain::{
    CorrectionEvent, CorrectionRange, RollingCorrectionConfig, Transcript, TranscriptStatus,
};
use sap_processing::{
    AudioInput, StreamingAudioDecoder, TranscribePolicy, Transcriber, decode_pcm16k,
    diff_fast_vs_accurate, pcm16k_to_wav,
};
use sap_store::{CorrectionWindowRecord, Store};

/// Re-transcription timeout for one correction window.
const CORRECTION_TIMEOUT: Duration = Duration::from_secs(30);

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
        let Some(window) = self.store.claim_correction_window(worker_id, lease).await? else {
            return Ok(false);
        };
        let window_id = window.id;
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
                        owner,
                        "rolling_correction",
                        sap_domain::usage_dimensions::AUDIO_SECONDS,
                        (window.end_ms.saturating_sub(window.start_ms)) as f64 / 1000.0,
                        sap_domain::UsageQuality::Measured,
                    )
                    .key(format!(
                        "rolling_correction:{}:{}:audio_seconds",
                        window.id, window.attempts
                    ))
                    .session(session_id.0)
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
                    owner,
                    "rolling_correction",
                    sap_domain::usage_dimensions::ATTEMPTS,
                    1.0,
                    sap_domain::UsageQuality::Estimated,
                )
                .key(format!(
                    "failed_attempt:rolling_correction:{}:{}:attempts",
                    window.id, window.attempts
                ))
                .session(session_id.0)
                .stage("rolling_correction", window.attempts)
                .machine(worker_id)
                .overhead(sap_domain::OverheadCause::FailedAttempt);
                self.store
                    .fail_correction_window_with_usage(window_id, worker_id, &error, Some(&usage))
                    .await?;
            }
        }
        let _ = (owner, session_id);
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
        let chunks = self
            .store
            .list_session_chunks(window.owner, window.session_id)
            .await
            .map_err(|error| error.to_string())?;
        if chunks.is_empty() {
            return Err("session has no audio chunks".into());
        }
        let audio_store = self
            .audio_stores
            .get(&session.destination)
            .ok_or_else(|| "session destination is unavailable".to_owned())?;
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
        let start = usize::try_from(window.start_ms.saturating_mul(16)).unwrap_or(usize::MAX);
        let end = usize::try_from(window.end_ms.saturating_mul(16)).unwrap_or(usize::MAX);
        let start = start.min(pcm.len());
        let end = end.min(pcm.len()).max(start);
        if end == start {
            return Ok(None);
        }
        let wav = pcm16k_to_wav(&pcm[start..end]).map_err(|error| error.to_string())?;
        let mut policy: TranscribePolicy =
            serde_json::from_value(session.policy.clone()).unwrap_or_default();
        policy.hints.clear();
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
        for chunk in chunks {
            if decoder.push(chunk).await.is_err() {
                ok = false;
                break;
            }
        }
        if ok
            && let Ok(pcm) = decoder.finish().await
            && !pcm.is_empty()
        {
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
    )
    .await;
}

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
) {
    loop {
        if let (Some(settings), Some(fallback)) = (&settings, fallback_concurrency)
            && settings.rolling_correction_concurrency(fallback).await <= slot_index
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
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
            .process_next(&worker_id, Duration::from_secs(60))
            .await
        {
            Ok(true) => {}
            Ok(false) => tokio::time::sleep(Duration::from_millis(250)).await,
            Err(error) => {
                tracing::error!(%error, "rolling correction worker iteration failed");
                tokio::time::sleep(Duration::from_secs(1)).await;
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
}
