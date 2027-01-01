//! Resolve diarization clusters against enrolled speaker snippet embeddings.

use std::collections::{HashMap, HashSet};

use sap_domain::{ModelPurpose, ModelStatus, Transcript, Utterance};

use crate::name_replace::ResolvedSpeaker;
use crate::{
    AudioInput, Embedder, ModelInfo, TranscribeError, decode_pcm16k, merge_model_provenance,
    pcm16k_to_wav,
};

/// One enrolled speaker and its sample embeddings.
#[derive(Debug, Clone)]
pub struct SpeakerCandidate {
    /// Caller-owned speaker identifier.
    pub external_id: String,
    /// Optional display name.
    pub display_name: Option<String>,
    /// Candidate names used for in-transcript name replacement.
    pub candidate_names: Vec<String>,
    /// Embeddings from the speaker's retained samples.
    pub embeddings: Vec<Vec<f32>>,
}

/// Default minimum cosine similarity for accepting a speaker match.
pub const DEFAULT_MATCH_THRESHOLD: f32 = 0.7;

/// Maximum audio sent to `/embed` per speaker cluster.
pub const MAX_EMBED_CLIP_SECONDS: u32 = 30;

/// Labels matching diarization speakers in `transcript` from snippet candidates.
///
/// Transcripts without diarization speakers are left unchanged.
/// Non-WAV input is decoded to 16 kHz mono before embedding. `speaker_labels`
/// overrides an external id's output label (otherwise the candidate display name
/// is used). Returns the matched speakers for in-transcript name replacement.
#[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), candidates = candidates.len(), threshold))]
pub async fn match_speakers(
    audio: AudioInput<'_>,
    transcript: &mut Transcript,
    candidates: &[SpeakerCandidate],
    embedder: &dyn Embedder,
    threshold: f32,
    speaker_labels: Option<&HashMap<String, String>>,
) -> Result<Vec<ResolvedSpeaker>, TranscribeError> {
    let model = embedder.model();
    if candidates.is_empty() || !has_speakers(transcript) {
        let reason = if candidates.is_empty() {
            "no enrolled speaker candidates"
        } else {
            "transcript has no speaker turns"
        };
        merge_model_provenance(
            &mut transcript.model_provenance,
            [model.provenance(
                ModelPurpose::Embedding,
                ModelStatus::Skipped,
                Some(reason.into()),
            )],
        );
        return Ok(Vec::new());
    }
    let samples = decode_pcm16k(audio.bytes, audio.media_type).await?;
    let intervals = speaker_intervals(&transcript.utterances);
    let mut cluster_embeddings = HashMap::new();
    for (speaker_id, ranges) in intervals {
        let clip = collect_ranges(&samples, &ranges);
        if clip.is_empty() {
            continue;
        }
        let bytes = pcm16k_to_wav(&clip)?;
        let embedding = embedder
            .embed(AudioInput {
                bytes: &bytes,
                media_type: "audio/wav",
            })
            .await?;
        cluster_embeddings.insert(speaker_id, embedding);
    }
    match_speaker_embeddings(
        transcript,
        &cluster_embeddings,
        candidates,
        threshold,
        &model,
        speaker_labels,
    )
}

/// Labels transcript utterances from precomputed diarization speaker embeddings.
///
/// This is the reusable-embedding path for backends that already return a
/// centroid per speaker. `cluster_embeddings` maps diarization speaker labels to
/// embeddings; speakers without an embedding or above `threshold` stay unmatched.
/// `speaker_labels` overrides an external id's output label; returns matched
/// speakers for in-transcript name replacement.
pub fn match_speaker_embeddings(
    transcript: &mut Transcript,
    cluster_embeddings: &HashMap<String, Vec<f32>>,
    candidates: &[SpeakerCandidate],
    threshold: f32,
    model: &ModelInfo,
    speaker_labels: Option<&HashMap<String, String>>,
) -> Result<Vec<ResolvedSpeaker>, TranscribeError> {
    if candidates.is_empty() || !has_speakers(transcript) {
        let reason = if candidates.is_empty() {
            "no enrolled speaker candidates"
        } else {
            "transcript has no speaker turns"
        };
        merge_model_provenance(
            &mut transcript.model_provenance,
            [model.provenance(
                ModelPurpose::Embedding,
                ModelStatus::Skipped,
                Some(reason.into()),
            )],
        );
        return Ok(Vec::new());
    }
    let mut resolved = Vec::new();
    let mut seen = HashSet::new();
    for utterance in &mut transcript.utterances {
        let Some(speaker) = &mut utterance.speaker else {
            continue;
        };
        let Some(embedding) = cluster_embeddings.get(&speaker.id) else {
            continue;
        };
        if let Some(candidate) = best_candidate(embedding, candidates, threshold) {
            let label = speaker_labels
                .and_then(|labels| labels.get(&candidate.external_id))
                .cloned()
                .or_else(|| candidate.display_name.clone());
            speaker.external_id = Some(candidate.external_id.clone());
            speaker.name = label.clone();
            if seen.insert(candidate.external_id.clone()) {
                resolved.push(ResolvedSpeaker {
                    external_id: candidate.external_id.clone(),
                    resolved_label: label.unwrap_or_default(),
                    candidate_names: candidate.candidate_names.clone(),
                });
            }
        }
    }
    let (status, error) = if cluster_embeddings.is_empty() {
        (
            ModelStatus::Skipped,
            Some("no speaker audio to embed".into()),
        )
    } else {
        (ModelStatus::Succeeded, None)
    };
    merge_model_provenance(
        &mut transcript.model_provenance,
        [model.provenance(ModelPurpose::Embedding, status, error)],
    );
    Ok(resolved)
}

/// Computes cosine similarity, treating zero vectors as no similarity.
#[must_use]
pub fn cosine_similarity(left: &[f32], right: &[f32]) -> f32 {
    if left.len() != right.len() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut left_norm = 0.0;
    let mut right_norm = 0.0;
    for (a, b) in left.iter().zip(right) {
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    if left_norm == 0.0 || right_norm == 0.0 {
        return 0.0;
    }
    dot / (left_norm.sqrt() * right_norm.sqrt())
}

fn has_speakers(transcript: &Transcript) -> bool {
    transcript
        .utterances
        .iter()
        .any(|utterance| utterance.speaker.is_some())
}

fn speaker_intervals(utterances: &[Utterance]) -> HashMap<String, Vec<(u64, u64)>> {
    let mut ranges: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
    for utterance in utterances {
        if let Some(speaker) = &utterance.speaker {
            ranges
                .entry(speaker.id.clone())
                .or_default()
                .push((utterance.start_ms, utterance.end_ms));
        }
    }
    ranges
}

fn collect_ranges(samples: &[i16], ranges: &[(u64, u64)]) -> Vec<i16> {
    const SAMPLE_RATE: u64 = 16_000;
    let max_samples =
        usize::try_from(SAMPLE_RATE * u64::from(MAX_EMBED_CLIP_SECONDS)).unwrap_or(usize::MAX);
    let mut output = Vec::new();
    for &(start_ms, end_ms) in ranges {
        if output.len() >= max_samples {
            break;
        }
        let start =
            usize::try_from(start_ms.saturating_mul(SAMPLE_RATE) / 1000).unwrap_or(usize::MAX);
        let end = usize::try_from(end_ms.saturating_mul(SAMPLE_RATE) / 1000)
            .unwrap_or(samples.len())
            .min(samples.len());
        if start < end {
            let take = (end - start).min(max_samples - output.len());
            output.extend_from_slice(&samples[start..start + take]);
        }
    }
    output
}

fn best_candidate<'a>(
    embedding: &[f32],
    candidates: &'a [SpeakerCandidate],
    threshold: f32,
) -> Option<&'a SpeakerCandidate> {
    let mut best: Option<(f32, &SpeakerCandidate)> = None;
    for candidate in candidates {
        if candidate.embeddings.is_empty() {
            continue;
        }
        let centroid = centroid(&candidate.embeddings);
        let similarity = cosine_similarity(embedding, &centroid);
        if similarity >= threshold && best.is_none_or(|(score, _)| similarity > score) {
            best = Some((similarity, candidate));
        }
    }
    best.map(|(_, candidate)| candidate)
}

fn centroid(embeddings: &[Vec<f32>]) -> Vec<f32> {
    let Some(first) = embeddings.first() else {
        return Vec::new();
    };
    let mut sum = vec![0.0_f32; first.len()];
    let mut count = 0_usize;
    for embedding in embeddings {
        if embedding.len() != sum.len() {
            continue;
        }
        for (total, value) in sum.iter_mut().zip(embedding) {
            *total += value;
        }
        count += 1;
    }
    if count > 0 {
        for value in &mut sum {
            *value /= count as f32;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    struct ConstantEmbedder(Vec<f32>);

    #[async_trait::async_trait]
    impl Embedder for ConstantEmbedder {
        async fn embed(&self, _audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
            Ok(self.0.clone())
        }

        fn model(&self) -> crate::ModelInfo {
            crate::ModelInfo::new("embedder", "1")
        }
    }

    #[test]
    fn cosine_and_threshold_choose_best_candidate() {
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        let candidates = vec![
            SpeakerCandidate {
                external_id: "a".into(),
                display_name: Some("A".into()),
                candidate_names: Vec::new(),
                embeddings: vec![vec![1.0, 0.0]],
            },
            SpeakerCandidate {
                external_id: "b".into(),
                display_name: Some("B".into()),
                candidate_names: Vec::new(),
                embeddings: vec![vec![0.0, 1.0]],
            },
        ];
        assert_eq!(
            best_candidate(&[0.9, 0.1], &candidates, 0.7)
                .unwrap()
                .external_id,
            "a"
        );
        assert!(best_candidate(&[0.0, 0.0], &candidates, 0.7).is_none());
    }

    #[test]
    fn collect_ranges_bounds_clip_to_max_embed_seconds() {
        let samples = vec![0_i16; 40 * 16_000];
        let ranges = vec![(0, 20_000), (20_000, 40_000)];
        let clip = collect_ranges(&samples, &ranges);
        assert_eq!(clip.len(), 30 * 16_000);
    }

    #[tokio::test]
    async fn matching_sets_external_identity_and_display_name() {
        let wav = wav_bytes();
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: None,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1000,
                text: "hello".into(),
                speaker: Some(sap_domain::Speaker {
                    id: "speaker_00".into(),
                    external_id: None,
                    name: None,
                }),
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
        };
        let candidates = vec![SpeakerCandidate {
            external_id: "customer-1".into(),
            display_name: Some("Alex".into()),
            candidate_names: vec!["Dr. Alex".into()],
            embeddings: vec![vec![1.0, 0.0]],
        }];
        match_speakers(
            AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            },
            &mut transcript,
            &candidates,
            &ConstantEmbedder(vec![1.0, 0.0]),
            DEFAULT_MATCH_THRESHOLD,
            None,
        )
        .await
        .unwrap();
        let speaker = transcript.utterances[0].speaker.as_ref().unwrap();
        assert_eq!(speaker.external_id.as_deref(), Some("customer-1"));
        assert_eq!(speaker.name.as_deref(), Some("Alex"));
        assert_eq!(transcript.model_provenance.len(), 1);
        assert_eq!(transcript.model_provenance[0].model, "embedder");
        assert_eq!(
            transcript.model_provenance[0].purpose,
            ModelPurpose::Embedding
        );
        assert_eq!(
            transcript.model_provenance[0].status,
            ModelStatus::Succeeded
        );
    }

    #[tokio::test]
    async fn skipped_matching_is_recorded() {
        let wav = wav_bytes();
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: None,
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        };
        match_speakers(
            AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            },
            &mut transcript,
            &[],
            &ConstantEmbedder(vec![1.0, 0.0]),
            DEFAULT_MATCH_THRESHOLD,
            None,
        )
        .await
        .unwrap();
        assert_eq!(transcript.model_provenance.len(), 1);
        assert_eq!(transcript.model_provenance[0].status, ModelStatus::Skipped);
        assert!(
            transcript.model_provenance[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("no enrolled speaker candidates"))
        );
    }

    #[test]
    fn precomputed_embeddings_match_without_reembedding_audio() {
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: None,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1000,
                text: "hello".into(),
                speaker: Some(sap_domain::Speaker {
                    id: "speaker_00".into(),
                    external_id: None,
                    name: None,
                }),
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
            warnings: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            languages: Vec::new(),
        };
        let candidates = vec![SpeakerCandidate {
            external_id: "customer-1".into(),
            display_name: Some("Alex".into()),
            candidate_names: Vec::new(),
            embeddings: vec![vec![1.0, 0.0]],
        }];
        let embeddings = HashMap::from([("speaker_00".to_owned(), vec![1.0, 0.0])]);
        let model = ModelInfo::new("embedder", "1");
        match_speaker_embeddings(
            &mut transcript,
            &embeddings,
            &candidates,
            DEFAULT_MATCH_THRESHOLD,
            &model,
            None,
        )
        .unwrap();
        let speaker = transcript.utterances[0].speaker.as_ref().unwrap();
        assert_eq!(speaker.external_id.as_deref(), Some("customer-1"));
        assert_eq!(speaker.name.as_deref(), Some("Alex"));
        assert_eq!(transcript.model_provenance.len(), 1);
        assert_eq!(
            transcript.model_provenance[0].purpose,
            ModelPurpose::Embedding
        );
        assert_eq!(
            transcript.model_provenance[0].status,
            ModelStatus::Succeeded
        );
    }

    #[tokio::test]
    async fn speaker_labels_override_display_name_and_return_candidates() {
        let wav = wav_bytes();
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: None,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1000,
                text: "hello".into(),
                speaker: Some(sap_domain::Speaker {
                    id: "speaker_00".into(),
                    external_id: None,
                    name: None,
                }),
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
        };
        let candidates = vec![SpeakerCandidate {
            external_id: "customer-1".into(),
            display_name: Some("Alex".into()),
            candidate_names: vec!["Dr. Alex".into()],
            embeddings: vec![vec![1.0, 0.0]],
        }];
        let labels = HashMap::from([("customer-1".to_owned(), "Clinician".to_owned())]);
        let resolved = match_speakers(
            AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            },
            &mut transcript,
            &candidates,
            &ConstantEmbedder(vec![1.0, 0.0]),
            DEFAULT_MATCH_THRESHOLD,
            Some(&labels),
        )
        .await
        .unwrap();
        assert_eq!(
            transcript.utterances[0]
                .speaker
                .as_ref()
                .unwrap()
                .name
                .as_deref(),
            Some("Clinician")
        );
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].resolved_label, "Clinician");
        assert_eq!(resolved[0].candidate_names, vec!["Dr. Alex".to_owned()]);
    }

    #[tokio::test]
    async fn matching_webm_audio_sets_external_identity_and_display_name() {
        let webm = include_bytes!("../tests/fixtures/tone.webm");
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: None,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 400,
                text: "hello".into(),
                speaker: Some(sap_domain::Speaker {
                    id: "speaker_00".into(),
                    external_id: None,
                    name: None,
                }),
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
        };
        let candidates = vec![SpeakerCandidate {
            external_id: "customer-1".into(),
            display_name: Some("Alex".into()),
            candidate_names: vec!["Dr. Alex".into()],
            embeddings: vec![vec![1.0, 0.0]],
        }];
        match_speakers(
            AudioInput {
                bytes: webm,
                media_type: "audio/webm",
            },
            &mut transcript,
            &candidates,
            &ConstantEmbedder(vec![1.0, 0.0]),
            DEFAULT_MATCH_THRESHOLD,
            None,
        )
        .await
        .unwrap();
        let speaker = transcript.utterances[0].speaker.as_ref().unwrap();
        assert_eq!(speaker.external_id.as_deref(), Some("customer-1"));
        assert_eq!(speaker.name.as_deref(), Some("Alex"));
        assert_eq!(transcript.model_provenance.len(), 1);
        assert_eq!(
            transcript.model_provenance[0].status,
            ModelStatus::Succeeded
        );
    }

    fn wav_bytes() -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut bytes = Vec::new();
        let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), spec).unwrap();
        for index in 0..16_000 {
            writer.write_sample((index % 100) as i16).unwrap();
        }
        writer.finalize().unwrap();
        bytes
    }
}
