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
        match self.process_window(&window).await {
            Ok(event) => {
                self.store
                    .complete_correction_window(window_id, worker_id, event.as_ref())
                    .await?;
            }
            Err(error) => {
                tracing::warn!(%error, window_id = %window_id, "rolling correction skipped");
                self.store
                    .fail_correction_window(window_id, worker_id, &error)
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
        let accurate = tokio::time::timeout(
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

/// Runs the rolling-correction worker loop for one worker slot.
pub async fn run(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    worker_id: String,
) {
    let handler = CorrectionHandler {
        store,
        audio_stores,
        transcriber,
    };
    loop {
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
