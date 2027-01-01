//! `Transcriber` adapter that sends PCM to the supervised GPU child.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use sap_domain::{ModelPurpose, Transcript};
use sap_processing::{
    AudioInput, ModelInfo, TranscribeError, TranscribePolicy, Transcriber, decode_pcm16k,
    ensure_model_provenance, expand_keyterms, keyterm_sounds_like,
};
use serde_json::{Value, json};

use crate::protocol::{Clip, ClipPolicy};
use crate::supervisor::{GpuSupervisor, ModelLease};

/// Converts signed 16-bit PCM into little-endian f32 bytes for the child protocol.
#[must_use]
pub fn pcm16_to_f32_le(pcm: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(pcm.len() * 4);
    for sample in pcm {
        bytes.extend_from_slice(&(f32::from(*sample) / 32_768.0).to_le_bytes());
    }
    bytes
}

/// Maps request policy biasing fields to the child protocol.
#[must_use]
pub fn clip_policy_for(policy: &TranscribePolicy) -> ClipPolicy {
    let keyterms = expand_keyterms(policy.keyterms.as_deref()).unwrap_or_default();
    let sounds_like =
        keyterm_sounds_like(policy.keyterms.as_deref(), policy.find_replace.as_deref());
    let expected_languages = policy
        .effective_expected_languages()
        .map_or_else(Vec::new, sap_processing::canonical_language_list);
    ClipPolicy {
        language: policy.language.clone(),
        expected_languages,
        prompt: policy.prompt.clone(),
        keyterms,
        sounds_like,
        hints: policy.hints.clone(),
    }
}

static LANGUAGE_CACHE: OnceLock<Mutex<HashMap<Vec<String>, &'static [&'static str]>>> =
    OnceLock::new();

fn static_languages(languages: &[String]) -> Option<&'static [&'static str]> {
    if languages.is_empty() {
        return None;
    }
    let mut cache = LANGUAGE_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = cache.get(languages) {
        let existing = *existing;
        drop(cache);
        return Some(existing);
    }
    let leaked: Vec<&'static str> = languages
        .iter()
        .map(|language| &*Box::leak(language.clone().into_boxed_str()))
        .collect();
    let slice = Box::leak(leaked.into_boxed_slice());
    cache.insert(languages.to_vec(), slice);
    drop(cache);
    Some(slice)
}

/// `Transcriber` implementation backed by one model in a shared GPU child.
pub struct GpuTranscriber {
    supervisor: Arc<GpuSupervisor>,
    model_id: String,
    precision: String,
    info: ModelInfo,
    supported_languages: Option<&'static [&'static str]>,
    _lease: ModelLease,
}

impl GpuTranscriber {
    /// Creates a transcriber for a loaded model on `supervisor`.
    #[must_use]
    pub fn new(
        supervisor: Arc<GpuSupervisor>,
        model_id: impl Into<String>,
        version: impl Into<String>,
        precision: impl Into<String>,
        manifest_id: Option<String>,
        languages: &[String],
    ) -> Self {
        let model_id = model_id.into();
        let mut info = ModelInfo::new(model_id.clone(), version);
        if let Some(manifest_id) = manifest_id {
            info = info.with_manifest_id(manifest_id);
        }
        let lease = GpuSupervisor::lease(supervisor.clone(), model_id.clone());
        Self {
            supervisor,
            model_id,
            precision: precision.into(),
            info,
            supported_languages: static_languages(languages),
            _lease: lease,
        }
    }

    fn snapshot_mismatch(&self) -> Option<String> {
        let health = self.supervisor.health_snapshot();
        let model = health.models.get(&self.model_id)?;
        (model.version != self.info.version || model.precision != self.precision).then(|| {
            format!(
                "GPU model '{}' snapshot version '{}' precision '{}' was replaced by version '{}' precision '{}'; use the current pipeline snapshot",
                self.model_id, self.info.version, self.precision, model.version, model.precision
            )
        })
    }
}

#[async_trait]
impl Transcriber for GpuTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if let Some(message) = self.snapshot_mismatch() {
            return Err(TranscribeError::new(message));
        }
        let pcm = decode_pcm16k(audio.bytes, audio.media_type).await?;
        let sample_count = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
        let audio_seconds = f64::from(sample_count) / 16_000.0;
        let bytes = pcm16_to_f32_le(&pcm);
        let tracker = sap_telemetry::usage::service_tracker(
            format!("transcribe:{}", self.model_id),
            sap_telemetry::usage::env_uses_gpu(true),
            sap_telemetry::BatchBasis::AudioSeconds,
        );
        let ticket = tracker.begin(audio_seconds.max(1e-6), 0.0);
        let result = self
            .supervisor
            .transcribe(&self.model_id, bytes, clip_policy_for(policy))
            .await;
        let report = tracker.finish(
            ticket,
            "transcribe",
            &self.model_id,
            Some(self.info.version.clone()),
            Some(audio_seconds),
            None,
            if result.is_ok() {
                sap_telemetry::MeasurementOutcome::Succeeded
            } else {
                sap_telemetry::MeasurementOutcome::Failed
            },
            result.as_ref().err().map(|_| "model_error"),
        );
        sap_telemetry::model_call::record_reported_usage(&report);
        let mut transcript = result.map_err(|error| TranscribeError::new(error.to_string()))?;
        ensure_model_provenance(&mut transcript, &self.models(), ModelPurpose::Asr);
        Ok(transcript)
    }

    async fn transcribe_batch(
        &self,
        clips: &[AudioInput<'_>],
        policy: &TranscribePolicy,
    ) -> Vec<Result<Transcript, TranscribeError>> {
        if clips.is_empty() {
            return Vec::new();
        }
        if let Some(message) = self.snapshot_mismatch() {
            return clips
                .iter()
                .map(|_| Err(TranscribeError::new(message.clone())))
                .collect();
        }
        let mut slots: Vec<Option<Result<Transcript, TranscribeError>>> =
            (0..clips.len()).map(|_| None).collect();
        let mut valid_indices = Vec::new();
        let mut valid_clips = Vec::new();
        let clip_policy = clip_policy_for(policy);
        for (index, audio) in clips.iter().enumerate() {
            match decode_pcm16k(audio.bytes, audio.media_type).await {
                Ok(pcm) => {
                    valid_indices.push(index);
                    valid_clips.push(Clip {
                        audio: pcm16_to_f32_le(&pcm),
                        policy: clip_policy.clone(),
                    });
                }
                Err(error) => {
                    slots[index] = Some(Err(error));
                }
            }
        }
        if !valid_clips.is_empty() {
            match self
                .supervisor
                .transcribe_batch(&self.model_id, valid_clips)
                .await
            {
                Ok(results) => {
                    for (slot, result) in valid_indices.into_iter().zip(results) {
                        slots[slot] = Some(match result {
                            Ok(mut transcript) => {
                                ensure_model_provenance(
                                    &mut transcript,
                                    &self.models(),
                                    ModelPurpose::Asr,
                                );
                                Ok(transcript)
                            }
                            Err(message) => Err(TranscribeError::new(message)),
                        });
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    for index in valid_indices {
                        slots[index] = Some(Err(TranscribeError::new(message.clone())));
                    }
                }
            }
        }
        slots
            .into_iter()
            .map(|slot| {
                slot.unwrap_or_else(|| Err(TranscribeError::new("missing GPU batch result")))
            })
            .collect()
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "transcribe_cpp",
            "model": self.info.model,
            "version": self.info.version,
            "precision": self.precision,
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![self.info.clone()]
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.supported_languages
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_domain::KeytermEntry;

    #[test]
    fn pcm16_conversion_scales_to_unit_range() {
        let bytes = pcm16_to_f32_le(&[0, i16::MAX, i16::MIN]);
        assert_eq!(bytes.len(), 12);
        let values: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(values[0], 0.0);
        assert!((values[1] - 0.999_969_5).abs() < 1e-6);
        assert_eq!(values[2], -1.0);
    }

    #[test]
    fn clip_policy_keeps_hints_separate_and_gates_sounds_like() {
        let policy = TranscribePolicy {
            language: Some("de".into()),
            prompt: Some("visit".into()),
            keyterms: Some(vec![
                KeytermEntry::Plain("abattoir".into()),
                KeytermEntry::Group {
                    keys: vec!["see".into(), "see bee tee".into()],
                },
            ]),
            find_replace: Some(vec![
                sap_domain::FindReplaceEntry {
                    key: "abattoir".into(),
                    value: "abattoir".into(),
                    replace: true,
                    keys: Some(vec!["a bat war".into()]),
                },
                sap_domain::FindReplaceEntry {
                    key: "see".into(),
                    value: "see".into(),
                    replace: false,
                    keys: Some(vec!["sea".into()]),
                },
            ]),
            hints: vec!["draft".into()],
            ..TranscribePolicy::default()
        };
        let clip = clip_policy_for(&policy);
        assert_eq!(clip.language.as_deref(), Some("de"));
        assert_eq!(clip.prompt.as_deref(), Some("visit"));
        assert_eq!(clip.keyterms, vec!["abattoir", "see bee tee", "see"]);
        assert_eq!(clip.hints, vec!["draft"]);
        assert_eq!(
            clip.sounds_like,
            vec![sap_processing::KeytermSoundsLike {
                term: "abattoir".into(),
                spelling: "a bat war".into(),
            }]
        );
        assert_eq!(clip.expected_languages.len(), 0);
    }

    #[test]
    fn clip_policy_carries_expected_languages_only_without_language_hint() {
        let with_list = TranscribePolicy {
            expected_languages: Some(vec![
                "iw".into(),
                "EN-us".into(),
                "es_MX".into(),
                "he".into(),
                "fr".into(),
                "FR".into(),
            ]),
            ..TranscribePolicy::default()
        };
        assert_eq!(
            clip_policy_for(&with_list).expected_languages,
            vec!["he", "en", "es", "fr"]
        );

        let with_language = TranscribePolicy {
            language: Some("fr".into()),
            expected_languages: Some(vec!["en".into(), "es".into()]),
            ..TranscribePolicy::default()
        };
        let clip = clip_policy_for(&with_language);
        assert_eq!(clip.language.as_deref(), Some("fr"));
        assert_eq!(clip.expected_languages.len(), 0);
    }

    #[test]
    fn languages_are_propagated_to_supported_languages() {
        let supervisor = Arc::new(GpuSupervisor::new(
            crate::supervisor::SupervisorConfig::new(crate::ChildCommand::new(
                "/bin/false",
                vec![],
            )),
        ));
        let transcriber = GpuTranscriber::new(
            supervisor,
            "m",
            "1",
            "bf16",
            None,
            &["en".to_owned(), "fr".to_owned()],
        );
        assert_eq!(transcriber.supported_languages(), Some(&["en", "fr"][..]));
        let empty = GpuTranscriber::new(
            Arc::new(GpuSupervisor::new(
                crate::supervisor::SupervisorConfig::new(crate::ChildCommand::new(
                    "/bin/false",
                    vec![],
                )),
            )),
            "m",
            "1",
            "bf16",
            None,
            &[],
        );
        assert!(empty.supported_languages().is_none());
    }
}
