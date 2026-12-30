//! Optional `transcribe-cpp` engine hosted inside the GPU child process.

#[cfg(any(test, feature = "engine"))]
use crate::protocol::ClipPolicy;
#[cfg(any(test, feature = "engine"))]
use sap_domain::{Speaker, Transcript, TranscriptStatus, Utterance, Word};
#[cfg(any(test, feature = "engine"))]
use uuid::Uuid;

/// One segment row in engine-neutral form, used by pure transcript mapping tests.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SegmentRow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker_id: i32,
}

/// One word row in engine-neutral form, used by pure transcript mapping tests.
#[cfg(any(test, feature = "engine"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WordRow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub seg_index: i32,
}

/// Builds canonical vocabulary terms from keyterms and untrusted hints, preserving order.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn vocabulary(policy: &ClipPolicy) -> Vec<String> {
    policy
        .keyterms
        .iter()
        .chain(policy.hints.iter())
        .filter(|term| !term.trim().is_empty())
        .cloned()
        .collect()
}

#[cfg(any(test, feature = "engine"))]
fn timestamp(value: i64) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

#[cfg(any(test, feature = "engine"))]
fn canonical_word(word: &WordRow) -> Word {
    Word {
        id: Uuid::new_v4(),
        start_ms: timestamp(word.start_ms),
        end_ms: timestamp(word.end_ms),
        text: word.text.clone(),
        confidence: None,
        estimated: false,
    }
}

/// Maps engine segments/words to the canonical transcript structure.
#[cfg(any(test, feature = "engine"))]
pub(crate) fn build_transcript(
    text: &str,
    language: Option<String>,
    fallback_language: Option<&str>,
    segments: &[SegmentRow],
    words: &[WordRow],
) -> Transcript {
    let mut utterances = Vec::new();
    if segments.is_empty() {
        if !text.is_empty() {
            let start_ms = words
                .iter()
                .map(|word| timestamp(word.start_ms))
                .min()
                .unwrap_or(0);
            let end_ms = words
                .iter()
                .map(|word| timestamp(word.end_ms))
                .max()
                .unwrap_or(start_ms);
            utterances.push(Utterance {
                id: Uuid::new_v4(),
                start_ms,
                end_ms,
                text: text.to_owned(),
                speaker: None,
                words: words.iter().map(canonical_word).collect(),
                agreement_score: None,
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
            });
        }
    } else {
        for (index, segment) in segments.iter().enumerate() {
            let speaker = (segment.speaker_id > 0).then(|| Speaker {
                id: format!("speaker_{}", segment.speaker_id),
                external_id: None,
                name: None,
            });
            let segment_words = words
                .iter()
                .filter(|word| word.seg_index == i32::try_from(index).unwrap_or(i32::MAX))
                .map(canonical_word)
                .collect();
            utterances.push(Utterance {
                id: Uuid::new_v4(),
                start_ms: timestamp(segment.start_ms),
                end_ms: timestamp(segment.end_ms),
                text: segment.text.clone(),
                speaker,
                words: segment_words,
                agreement_score: None,
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
            });
        }
    }
    Transcript {
        status: TranscriptStatus::Final,
        language: language.or_else(|| fallback_language.map(str::to_owned)),
        utterances,
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
    }
}

#[cfg(feature = "engine")]
mod native {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::{SegmentRow, WordRow, build_transcript, vocabulary};
    use crate::child::Engine;
    use crate::protocol::{Clip, LoadedModel, ModelSpec};
    use sap_domain::Transcript;
    use transcribe_cpp::{Backend, Device, ModelOptions, RunOptions, Session};

    struct LoadedEngineModel {
        session: Session,
    }

    /// `transcribe-cpp` engine. One session per loaded model; `transcribe-cpp`
    /// 0.6.0 serializes compute per model and permits one active run at a time.
    pub struct TranscribeCppEngine {
        models: Mutex<BTreeMap<String, LoadedEngineModel>>,
    }

    impl Default for TranscribeCppEngine {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TranscribeCppEngine {
        /// Creates an empty engine; backends initialize on the first load.
        #[must_use]
        pub const fn new() -> Self {
            Self {
                models: Mutex::new(BTreeMap::new()),
            }
        }
    }

    fn parse_backend(value: &str) -> Result<Backend, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Backend::Auto),
            "cpu" => Ok(Backend::Cpu),
            "cpu_accel" | "cpu-accel" => Ok(Backend::CpuAccel),
            "metal" => Ok(Backend::Metal),
            "vulkan" => Ok(Backend::Vulkan),
            "cuda" => Ok(Backend::Cuda),
            "rocm" => Ok(Backend::Rocm),
            other => Err(format!("unknown transcribe-cpp backend '{other}'")),
        }
    }

    fn select_device(selector: &str) -> Result<Device, String> {
        transcribe_cpp::init_backends_default()
            .map_err(|error| format!("initialize transcribe-cpp backends: {error}"))?;
        let devices = transcribe_cpp::devices();
        devices
            .into_iter()
            .find(|device| {
                device.name == selector
                    || device.description == selector
                    || device.device_id.as_deref() == Some(selector)
                    || device.device_uuid.as_deref() == Some(selector)
                    || device.index.is_some_and(|index| {
                        format!("{}:{index}", device.kind) == selector
                            || index.to_string() == selector
                    })
            })
            .ok_or_else(|| format!("transcribe-cpp device '{selector}' was not found"))
    }

    impl Engine for TranscribeCppEngine {
        fn load(&self, spec: &ModelSpec) -> Result<LoadedModel, String> {
            let mut backend = parse_backend(&spec.backend)?;
            let device = match spec
                .device
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(selector) => {
                    let device = select_device(selector)?;
                    if backend == Backend::Auto {
                        backend = match device.kind.as_str() {
                            "cpu" => Backend::Cpu,
                            "cuda" => Backend::Cuda,
                            "metal" => Backend::Metal,
                            "vulkan" => Backend::Vulkan,
                            "rocm" => Backend::Rocm,
                            other => return Err(format!("unsupported device kind '{other}'")),
                        };
                    }
                    Some(device)
                }
                None => None,
            };
            let options = ModelOptions {
                backend,
                device,
                ..ModelOptions::default()
            };
            let model = transcribe_cpp::Model::load_with(&spec.weights_path, &options).map_err(
                |error| {
                    format!(
                        "load model '{}' from {}: {error}",
                        spec.id,
                        spec.weights_path.display()
                    )
                },
            )?;
            let loaded = LoadedModel {
                id: spec.id.clone(),
                version: spec.version.clone(),
                precision: spec.precision.clone(),
                backend: Some(model.backend()),
                device: model.device().ok().map(|device| {
                    if device.description.is_empty() {
                        device.name
                    } else {
                        device.description
                    }
                }),
            };
            let session = model
                .session()
                .map_err(|error| format!("open session for '{}': {error}", spec.id))?;
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            models.insert(spec.id.clone(), LoadedEngineModel { session });
            drop(models);
            Ok(loaded)
        }

        fn unload(&self, model_id: &str) -> Result<(), String> {
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            models
                .remove(model_id)
                .map(|_| ())
                .ok_or_else(|| format!("model '{model_id}' is not loaded"))
        }

        fn transcribe(&self, model_id: &str, clip: &Clip) -> Result<Transcript, String> {
            if clip.audio.len() % 4 != 0 {
                return Err("clip PCM byte length is not a multiple of 4".into());
            }
            let pcm: Vec<f32> = clip
                .audio
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| f32::from_le_bytes(*bytes))
                .collect();
            let options = RunOptions {
                language: clip.policy.language.clone(),
                prompt: clip.policy.prompt.clone(),
                vocabulary: vocabulary(&clip.policy),
                ..RunOptions::default()
            };
            let mut models = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let loaded = models
                .get_mut(model_id)
                .ok_or_else(|| format!("model '{model_id}' is not loaded"))?;
            let result = loaded
                .session
                .run(&pcm, &options)
                .map_err(|error| format!("transcribe with '{model_id}': {error}"))?;
            drop(models);
            let segments: Vec<SegmentRow> = result
                .segments
                .iter()
                .map(|segment| SegmentRow {
                    start_ms: segment.t0_ms,
                    end_ms: segment.t1_ms,
                    text: segment.text.clone(),
                    speaker_id: segment.speaker_id,
                })
                .collect();
            let words: Vec<WordRow> = result
                .words
                .iter()
                .map(|word| WordRow {
                    start_ms: word.t0_ms,
                    end_ms: word.t1_ms,
                    text: word.text.clone(),
                    seg_index: word.seg_index,
                })
                .collect();
            Ok(build_transcript(
                &result.text,
                result.language,
                clip.policy.language.as_deref(),
                &segments,
                &words,
            ))
        }
    }
}

#[cfg(feature = "engine")]
pub use native::TranscribeCppEngine;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_combines_keyterms_and_hints_without_blank_entries() {
        let policy = ClipPolicy {
            language: Some("en".into()),
            prompt: Some("context".into()),
            keyterms: vec!["CBT".into(), " ".into()],
            hints: vec!["see BT".into()],
        };
        assert_eq!(vocabulary(&policy), vec!["CBT", "see BT"]);
    }

    #[test]
    fn maps_segments_and_words_with_speaker_labels() {
        let transcript = build_transcript(
            "unused",
            None,
            Some("fr"),
            &[
                SegmentRow {
                    start_ms: -5,
                    end_ms: 1_200,
                    text: "bonjour".into(),
                    speaker_id: 2,
                },
                SegmentRow {
                    start_ms: 1_200,
                    end_ms: 2_000,
                    text: "monde".into(),
                    speaker_id: 0,
                },
            ],
            &[
                WordRow {
                    start_ms: 0,
                    end_ms: 500,
                    text: " bonjour".into(),
                    seg_index: 0,
                },
                WordRow {
                    start_ms: 1_300,
                    end_ms: 1_800,
                    text: " monde".into(),
                    seg_index: 1,
                },
            ],
        );
        assert_eq!(transcript.language.as_deref(), Some("fr"));
        assert_eq!(transcript.utterances.len(), 2);
        let utterance_ids: Vec<_> = transcript.utterances.iter().map(|u| u.id).collect();
        assert!(utterance_ids.iter().all(|id| !id.is_nil()));
        assert_ne!(utterance_ids[0], utterance_ids[1]);
        let word_ids: Vec<_> = transcript
            .utterances
            .iter()
            .flat_map(|utterance| utterance.words.iter().map(|word| word.id))
            .collect();
        assert_eq!(word_ids.len(), 2);
        assert!(word_ids.iter().all(|id| !id.is_nil()));
        assert_ne!(word_ids[0], word_ids[1]);
        assert_eq!(transcript.utterances[0].start_ms, 0);
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_2"
        );
        assert_eq!(transcript.utterances[0].words.len(), 1);
        assert_eq!(transcript.utterances[1].words[0].text, " monde");
        assert!(transcript.utterances[1].speaker.is_none());
    }

    #[test]
    fn falls_back_to_one_utterance_when_segments_are_absent() {
        let transcript = build_transcript(
            "hello world",
            Some("en".into()),
            Some("fr"),
            &[],
            &[
                WordRow {
                    start_ms: 100,
                    end_ms: 400,
                    text: "hello".into(),
                    seg_index: 0,
                },
                WordRow {
                    start_ms: 400,
                    end_ms: 900,
                    text: "world".into(),
                    seg_index: 0,
                },
            ],
        );
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].text, "hello world");
        assert_eq!(transcript.utterances[0].start_ms, 100);
        assert_eq!(transcript.utterances[0].end_ms, 900);
        assert_eq!(transcript.utterances[0].words.len(), 2);
        assert!(!transcript.utterances[0].id.is_nil());
        assert!(
            transcript.utterances[0]
                .words
                .iter()
                .all(|word| !word.id.is_nil())
        );
        assert_ne!(
            transcript.utterances[0].words[0].id,
            transcript.utterances[0].words[1].id
        );
    }

    #[test]
    fn empty_result_has_no_utterances() {
        let transcript = build_transcript("", None, None, &[], &[]);
        assert_eq!(transcript.utterances.len(), 0);
        assert!(transcript.language.is_none());
    }
}
