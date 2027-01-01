//! Cross-model forced word alignment behind a stage contract.
//!
//! Concrete alignment-capable model adapters are not included in this build; the
//! shared worker support for #141/#146 will implement [`Aligner`] behind this
//! language-routed, concurrency-limited contract.

use std::sync::Arc;

use async_trait::async_trait;
use sap_domain::{ModelProvenance, ModelPurpose, ModelStatus, Transcript, Utterance, Word};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::provenance::{ModelInfo, merge_model_provenance};
use crate::{AudioInput, TranscribeError, TranscribePolicy, Transcriber, TranscriptionOutput};

/// One timed word or character unit returned by an aligner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlignedTiming {
    /// Recognized text for the timed unit.
    pub text: String,
    /// Start offset in milliseconds from the start of the supplied audio.
    pub start_ms: u64,
    /// End offset in milliseconds from the start of the supplied audio.
    pub end_ms: u64,
}

/// Model-agnostic forced alignment contract for transcript text.
///
/// An aligner declares the languages it handles through
/// [`Aligner::supported_languages`] so [`AlignerRouter`] can send each utterance
/// to the matching model (for example Qwen and Cohere adapters added later).
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Aligner: Send + Sync {
    /// Aligns `text` to `audio`, returning word or character timings.
    async fn align(
        &self,
        audio: AudioInput<'_>,
        language: &str,
        text: &str,
    ) -> Result<Vec<AlignedTiming>, TranscribeError>;

    /// Identifies the aligner model for provenance and calibration.
    fn model(&self) -> ModelInfo {
        ModelInfo::unknown()
    }

    /// Lowercase language codes this aligner supports.
    fn supported_languages(&self) -> &'static [&'static str] {
        &[]
    }

    /// Stable identity of the aligner configuration.
    fn model_identity(&self) -> Value {
        json!({"kind": std::any::type_name::<Self>()})
    }
}

/// Routes utterances to the first configured aligner that supports their language.
///
/// Calls are bounded by a shared concurrency permit (default one) so future
/// external model adapters cannot run unbounded inference concurrently.
pub struct AlignerRouter {
    aligners: Vec<Arc<dyn Aligner>>,
    permits: Arc<Semaphore>,
}

impl AlignerRouter {
    /// Creates a router with serialized aligner calls.
    #[must_use]
    pub fn new(aligners: Vec<Arc<dyn Aligner>>) -> Self {
        Self::with_concurrency_limit(aligners, 1)
    }

    /// Creates a router with at most `max_concurrency` in-flight aligner calls.
    #[must_use]
    pub fn with_concurrency_limit(aligners: Vec<Arc<dyn Aligner>>, max_concurrency: usize) -> Self {
        Self {
            aligners,
            permits: Arc::new(Semaphore::new(max_concurrency.max(1))),
        }
    }

    /// Returns the configured aligners in routing order.
    #[must_use]
    pub fn aligners(&self) -> &[Arc<dyn Aligner>] {
        &self.aligners
    }

    /// Returns whether no aligners are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.aligners.is_empty()
    }

    /// Selects the first aligner whose declared languages include `language`.
    #[must_use]
    pub fn route(&self, language: &str) -> Option<&Arc<dyn Aligner>> {
        let language = crate::rover::normalize_language(language)?;
        self.aligners.iter().find(|aligner| {
            crate::rover::language_supported(aligner.supported_languages(), &language)
        })
    }

    /// Calls `aligner` under the shared concurrency limit.
    ///
    /// # Errors
    ///
    /// Returns an error when the limiter is closed or the aligner fails.
    pub async fn call(
        &self,
        aligner: &Arc<dyn Aligner>,
        audio: AudioInput<'_>,
        language: &str,
        text: &str,
    ) -> Result<Vec<AlignedTiming>, TranscribeError> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| TranscribeError::new("word alignment limiter is closed"))?;
        aligner.align(audio, language, text).await
    }
}

/// Maps aligner timings onto an utterance's existing words.
///
/// Timings are matched by normalized alphanumeric characters, so
/// character-level output combines into each word's span. Returns `false`
/// without modifying the utterance when the timing text does not match.
pub fn apply_alignment(utterance: &mut Utterance, timings: &[AlignedTiming]) -> bool {
    let word_chars: Vec<char> = utterance
        .words
        .iter()
        .flat_map(|word| normalized_chars(&word.text))
        .collect();
    let mut timing_chars: Vec<(char, u64, u64)> = Vec::new();
    for timing in timings {
        for character in normalized_chars(&timing.text) {
            timing_chars.push((character, timing.start_ms, timing.end_ms));
        }
    }
    if word_chars.is_empty()
        || word_chars.len() != timing_chars.len()
        || word_chars
            .iter()
            .zip(&timing_chars)
            .any(|(word, timing)| *word != timing.0)
    {
        return false;
    }
    let mut cursor = 0_usize;
    let mut last_end = utterance.start_ms;
    let mut rebuilt = utterance.words.clone();
    for word in &mut rebuilt {
        let chars = normalized_chars(&word.text);
        if chars.is_empty() {
            word.start_ms = last_end;
            word.end_ms = last_end;
            word.estimated = false;
            continue;
        }
        let end = cursor + chars.len();
        let slice = &timing_chars[cursor..end];
        let start_ms = slice
            .iter()
            .map(|timing| timing.1)
            .min()
            .unwrap_or(last_end);
        let end_ms = slice
            .iter()
            .map(|timing| timing.2)
            .max()
            .unwrap_or(start_ms)
            .max(start_ms);
        word.start_ms = start_ms;
        word.end_ms = end_ms;
        word.estimated = false;
        last_end = end_ms;
        cursor = end;
    }
    normalize_word_times(&mut rebuilt, utterance.start_ms, utterance.end_ms);
    utterance.words = rebuilt;
    true
}

/// Clamps word times inside the segment and makes them monotonic and non-overlapping.
pub fn normalize_word_times(words: &mut [Word], segment_start_ms: u64, segment_end_ms: u64) {
    let segment_end_ms = segment_end_ms.max(segment_start_ms);
    let mut previous_end = segment_start_ms;
    for word in words {
        let start = word
            .start_ms
            .clamp(segment_start_ms, segment_end_ms)
            .max(previous_end);
        let end = word.end_ms.clamp(start, segment_end_ms);
        word.start_ms = start;
        word.end_ms = end;
        previous_end = end;
    }
}

fn normalized_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Wraps a transcriber with optional forced alignment of estimated word timings.
pub struct AlignedTranscriber {
    inner: Box<dyn Transcriber>,
    router: Arc<AlignerRouter>,
}

impl AlignedTranscriber {
    /// Creates a transcriber that aligns estimated words with one aligner.
    #[must_use]
    pub fn new(inner: Box<dyn Transcriber>, aligner: Arc<dyn Aligner>) -> Self {
        Self::with_router(inner, Arc::new(AlignerRouter::new(vec![aligner])))
    }

    /// Creates a transcriber that routes estimated words through `router`.
    #[must_use]
    pub fn with_router(inner: Box<dyn Transcriber>, router: Arc<AlignerRouter>) -> Self {
        Self { inner, router }
    }

    async fn align_transcript(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        transcript: &mut Transcript,
    ) {
        if !policy.align_words || self.router.is_empty() {
            return;
        }
        let transcript_language = transcript.language.clone();
        let policy_language = policy.language.clone();
        let mut stats: Vec<AlignmentStat> = Vec::new();
        let mut total_succeeded = 0_usize;
        let mut total_failed = 0_usize;
        for utterance in &mut transcript.utterances {
            if !utterance.words.iter().any(|word| word.estimated)
                || utterance.text.trim().is_empty()
            {
                continue;
            }
            let Some(language) = utterance
                .language
                .as_deref()
                .or(transcript_language.as_deref())
                .or(policy_language.as_deref())
                .and_then(crate::rover::normalize_language)
            else {
                continue;
            };
            let Some(aligner) = self.router.route(&language) else {
                continue;
            };
            let model = aligner.model();
            let stat_index = match stats.iter().position(|stat| stat.model == model) {
                Some(index) => index,
                None => {
                    stats.push(AlignmentStat {
                        model,
                        succeeded: 0,
                        failed: 0,
                    });
                    stats.len() - 1
                }
            };
            let aligned = match self
                .router
                .call(aligner, audio, &language, &utterance.text)
                .await
            {
                Ok(timings) => apply_alignment(utterance, &timings),
                Err(_) => false,
            };
            if aligned {
                stats[stat_index].succeeded += 1;
                total_succeeded += 1;
            } else {
                stats[stat_index].failed += 1;
                total_failed += 1;
            }
        }
        if total_succeeded == 0 && total_failed == 0 {
            return;
        }
        for stat in stats {
            let status = if stat.failed == 0 {
                ModelStatus::Succeeded
            } else {
                ModelStatus::Failed
            };
            let error = if stat.failed == 0 {
                None
            } else if stat.succeeded > 0 {
                Some(format!(
                    "forced alignment failed for {} of {} utterances",
                    stat.failed,
                    stat.succeeded + stat.failed
                ))
            } else {
                Some(format!(
                    "forced alignment failed for {} utterances",
                    stat.failed
                ))
            };
            merge_model_provenance(
                &mut transcript.model_provenance,
                [ModelProvenance {
                    model: stat.model.model,
                    version: stat.model.version,
                    purpose: ModelPurpose::Alignment,
                    status,
                    error,
                    manifest_id: stat.model.manifest_id,
                }],
            );
        }
        if total_failed > 0 {
            let warning = if total_succeeded > 0 {
                "word alignment partially failed; some word timings remain estimated"
            } else {
                "word alignment failed; word timings remain estimated"
            };
            if !transcript.warnings.iter().any(|entry| entry == warning) {
                transcript.warnings.push(warning.to_owned());
            }
        }
    }
}

struct AlignmentStat {
    model: ModelInfo,
    succeeded: usize,
    failed: usize,
}

#[async_trait]
impl Transcriber for AlignedTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let mut transcript = self.inner.transcribe(audio, policy).await?;
        self.align_transcript(audio, policy, &mut transcript).await;
        Ok(transcript)
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        let mut transcript = self.inner.transcribe_tracked(audio, policy, stages).await?;
        self.align_transcript(audio, policy, &mut transcript).await;
        Ok(transcript)
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        let mut transcript = self
            .inner
            .transcribe_with_boundaries(audio, policy, stages, speaker_boundaries_ms)
            .await?;
        self.align_transcript(audio, policy, &mut transcript).await;
        Ok(transcript)
    }

    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn crate::StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        let mut output = self.inner.transcribe_output(audio, policy, stages).await?;
        self.align_transcript(audio, policy, &mut output.transcript)
            .await;
        Ok(output)
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.inner.transcribe_source(url, policy).await
    }

    fn supports_source(&self) -> bool {
        false
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "aligned_transcriber",
            "inner": self.inner.model_identity(),
            "aligners": self
                .router
                .aligners()
                .iter()
                .map(|aligner| aligner.model_identity())
                .collect::<Vec<_>>(),
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn crate::streaming::StreamingSession>, TranscribeError> {
        self.inner.open_stream(language).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use sap_domain::{TranscriptStatus, Utterance, Word};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::provenance::ModelInfo;
    use crate::{AudioInput, TranscribeError, TranscribePolicy, Transcriber};

    const TEST_LANGUAGES: &[&str] = &["en", "fr", "es"];

    fn word(text: &str, start_ms: u64, end_ms: u64, estimated: bool) -> Word {
        Word {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: text.to_owned(),
            confidence: Some(0.8),
            estimated,
        }
    }

    fn utterance_with(text: &str, words: Vec<Word>, language: Option<&str>) -> Utterance {
        Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 100,
            end_ms: 500,
            text: text.to_owned(),
            speaker: None,
            words,
            agreement_score: None,
            confidence_score: None,
            flagged_for_review: false,
            flag_reasons: Vec::new(),
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: language.map(str::to_owned),
            language_confidence: language.map(|_| 1.0),
            language_source: language.map(|_| sap_domain::LanguageSource::Detected),
        }
    }

    fn utterance(text: &str, words: Vec<Word>) -> Utterance {
        utterance_with(text, words, Some("en"))
    }

    fn transcript(utterance: Utterance) -> Transcript {
        Transcript {
            language_evidence: None,
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: vec!["en".into()],
            utterances: vec![utterance],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn apply_alignment_merges_character_timings_into_word_span() {
        let mut utterance = utterance("你好", vec![word("你好", 0, 500, true)]);
        let timings = vec![
            AlignedTiming {
                text: "你".into(),
                start_ms: 120,
                end_ms: 250,
            },
            AlignedTiming {
                text: "好".into(),
                start_ms: 250,
                end_ms: 480,
            },
        ];
        assert!(apply_alignment(&mut utterance, &timings));
        assert_eq!(
            (utterance.words[0].start_ms, utterance.words[0].end_ms),
            (120, 480)
        );
        assert!(!utterance.words[0].estimated);
    }

    #[test]
    fn apply_alignment_maps_words_and_preserves_ids_and_confidence() {
        let mut utterance = utterance(
            "hello world",
            vec![word("hello", 0, 500, true), word(" world", 0, 500, true)],
        );
        let ids: Vec<_> = utterance.words.iter().map(|word| word.id).collect();
        let timings = vec![
            AlignedTiming {
                text: "hello".into(),
                start_ms: 150,
                end_ms: 300,
            },
            AlignedTiming {
                text: "world".into(),
                start_ms: 300,
                end_ms: 450,
            },
        ];
        assert!(apply_alignment(&mut utterance, &timings));
        assert_eq!(
            utterance
                .words
                .iter()
                .map(|word| word.id)
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(utterance.words[0].start_ms, 150);
        assert_eq!(utterance.words[1].start_ms, 300);
        assert_eq!(utterance.words[1].confidence, Some(0.8));
        assert!(utterance.words.iter().all(|word| !word.estimated));
    }

    #[test]
    fn apply_alignment_rejects_mismatched_text_without_mutation() {
        let mut utterance = utterance("hello world", vec![word("hello world", 0, 500, true)]);
        let timings = vec![AlignedTiming {
            text: "goodbye".into(),
            start_ms: 100,
            end_ms: 200,
        }];
        assert!(!apply_alignment(&mut utterance, &timings));
        assert_eq!(
            (utterance.words[0].start_ms, utterance.words[0].end_ms),
            (0, 500)
        );
        assert!(utterance.words[0].estimated);
    }

    #[test]
    fn apply_alignment_clamps_and_orders_out_of_order_timings() {
        let mut utterance = utterance(
            "one two",
            vec![word("one", 0, 500, true), word(" two", 0, 500, true)],
        );
        utterance.start_ms = 1_000;
        utterance.end_ms = 3_000;
        let timings = vec![
            AlignedTiming {
                text: "one".into(),
                start_ms: 2_500,
                end_ms: 2_900,
            },
            AlignedTiming {
                text: "two".into(),
                start_ms: 1_100,
                end_ms: 1_400,
            },
        ];
        assert!(apply_alignment(&mut utterance, &timings));
        assert_eq!(utterance.words[0].start_ms, 2_500);
        assert!(utterance.words[0].end_ms <= 3_000);
        assert!(utterance.words[1].start_ms >= utterance.words[0].end_ms);
        assert!(utterance.words[1].end_ms <= 3_000);
    }

    #[test]
    fn normalize_word_times_clamps_out_of_order_and_out_of_bounds() {
        let mut words = vec![
            word("one", 0, 500, false),
            word("two", 300, 2_400, false),
            word("three", 1_900, 1_800, false),
        ];
        normalize_word_times(&mut words, 1_000, 2_000);
        assert_eq!((words[0].start_ms, words[0].end_ms), (1_000, 1_000));
        assert_eq!((words[1].start_ms, words[1].end_ms), (1_000, 2_000));
        assert_eq!((words[2].start_ms, words[2].end_ms), (2_000, 2_000));
    }

    struct EstimatedTranscriber {
        utterances: Vec<Utterance>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Transcriber for EstimatedTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut transcript = transcript(
                self.utterances
                    .first()
                    .cloned()
                    .unwrap_or_else(|| utterance("hello world", Vec::new())),
            );
            transcript.utterances = self.utterances.clone();
            transcript.language = transcript
                .utterances
                .first()
                .and_then(|utterance| utterance.language.clone());
            transcript.languages = transcript.language.clone().into_iter().collect();
            Ok(transcript)
        }

        fn models(&self) -> Vec<ModelInfo> {
            vec![ModelInfo::new("qwen3-asr", "1.7b")]
        }
    }

    struct FakeAligner {
        model_name: &'static str,
        languages: &'static [&'static str],
        timings: Result<Vec<AlignedTiming>, String>,
        fail_on_call: Option<usize>,
        calls: Arc<AtomicUsize>,
        seen_texts: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Aligner for FakeAligner {
        async fn align(
            &self,
            _audio: AudioInput<'_>,
            _language: &str,
            text: &str,
        ) -> Result<Vec<AlignedTiming>, TranscribeError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            self.seen_texts.lock().unwrap().push(text.to_owned());
            if self.fail_on_call == Some(call) {
                return Err(TranscribeError::new(
                    self.timings.clone().err().unwrap_or_default(),
                ));
            }
            self.timings.clone().map_err(TranscribeError::new)
        }

        fn model(&self) -> ModelInfo {
            ModelInfo::new(self.model_name, "1.0").with_manifest_id("aligner-manifest")
        }

        fn supported_languages(&self) -> &'static [&'static str] {
            self.languages
        }
    }

    fn single_aligned(
        words_estimated: bool,
        language: Option<&str>,
        timings: Result<Vec<AlignedTiming>, String>,
        languages: &'static [&'static str],
    ) -> (AlignedTranscriber, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let inner_calls = Arc::new(AtomicUsize::new(0));
        let aligner_calls = Arc::new(AtomicUsize::new(0));
        let inner = EstimatedTranscriber {
            utterances: vec![utterance_with(
                "hello world",
                vec![
                    word("hello", 0, 250, words_estimated),
                    word(" world", 250, 500, words_estimated),
                ],
                language,
            )],
            calls: inner_calls.clone(),
        };
        let aligner = FakeAligner {
            model_name: "test-aligner",
            languages,
            timings,
            fail_on_call: None,
            calls: aligner_calls.clone(),
            seen_texts: Arc::new(Mutex::new(Vec::new())),
        };
        (
            AlignedTranscriber::new(Box::new(inner), Arc::new(aligner)),
            inner_calls,
            aligner_calls,
        )
    }

    fn good_timings() -> Vec<AlignedTiming> {
        vec![
            AlignedTiming {
                text: "hello".into(),
                start_ms: 120,
                end_ms: 240,
            },
            AlignedTiming {
                text: "world".into(),
                start_ms: 240,
                end_ms: 460,
            },
        ]
    }

    #[tokio::test]
    async fn aligned_transcriber_skips_when_disabled_or_unsupported() {
        let audio = AudioInput {
            bytes: b"audio",
            media_type: "audio/wav",
        };
        let (transcriber, _, aligner_calls) =
            single_aligned(true, Some("en"), Ok(good_timings()), TEST_LANGUAGES);
        let disabled = transcriber
            .transcribe(
                audio,
                &TranscribePolicy {
                    align_words: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(
            disabled.utterances[0]
                .words
                .iter()
                .all(|word| word.estimated)
        );
        assert_eq!(aligner_calls.load(Ordering::SeqCst), 0);

        let (transcriber, inner_calls, aligner_calls) =
            single_aligned(true, Some("nl"), Ok(good_timings()), TEST_LANGUAGES);
        let unsupported = transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert!(
            unsupported.utterances[0]
                .words
                .iter()
                .all(|word| word.estimated)
        );
        assert_eq!(aligner_calls.load(Ordering::SeqCst), 0);
        assert_eq!(inner_calls.load(Ordering::SeqCst), 1);

        let (transcriber, _, aligner_calls) =
            single_aligned(true, Some("en"), Ok(good_timings()), TEST_LANGUAGES);
        let aligned_transcript = transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert!(
            aligned_transcript.utterances[0]
                .words
                .iter()
                .all(|word| !word.estimated)
        );
        assert_eq!(aligned_transcript.utterances[0].words[0].start_ms, 120);
        assert_eq!(aligned_transcript.utterances[0].words[1].end_ms, 460);
        assert_eq!(aligner_calls.load(Ordering::SeqCst), 1);
        let provenance = aligned_transcript
            .model_provenance
            .iter()
            .find(|entry| entry.purpose == ModelPurpose::Alignment)
            .unwrap();
        assert_eq!(provenance.status, ModelStatus::Succeeded);
        assert_eq!(provenance.manifest_id.as_deref(), Some("aligner-manifest"));

        let (transcriber, _, aligner_calls) =
            single_aligned(false, Some("en"), Ok(good_timings()), TEST_LANGUAGES);
        transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert_eq!(aligner_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn aligned_transcriber_falls_back_with_generic_warning_on_error() {
        let (transcriber, _, _) = single_aligned(
            true,
            Some("en"),
            Err("internal aligner error with patient secret".into()),
            TEST_LANGUAGES,
        );
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert!(
            transcript.utterances[0]
                .words
                .iter()
                .all(|word| word.estimated)
        );
        assert_eq!(
            transcript.warnings,
            vec!["word alignment failed; word timings remain estimated".to_owned()]
        );
        let provenance = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.purpose == ModelPurpose::Alignment)
            .unwrap();
        assert_eq!(provenance.status, ModelStatus::Failed);
        let error = provenance.error.as_deref().unwrap();
        assert!(error.contains("forced alignment failed for 1 utterances"));
        assert!(!error.contains("patient"));
    }

    #[tokio::test]
    async fn aligned_transcriber_warns_when_timings_do_not_match() {
        let (transcriber, _, _) = single_aligned(
            true,
            Some("en"),
            Ok(vec![AlignedTiming {
                text: "different".into(),
                start_ms: 0,
                end_ms: 100,
            }]),
            TEST_LANGUAGES,
        );
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert!(
            transcript.utterances[0]
                .words
                .iter()
                .all(|word| word.estimated)
        );
        assert_eq!(
            transcript.warnings,
            vec!["word alignment failed; word timings remain estimated".to_owned()]
        );
    }

    #[tokio::test]
    async fn aligned_transcriber_reports_partial_failure_accurately() {
        let inner_calls = Arc::new(AtomicUsize::new(0));
        let aligner_calls = Arc::new(AtomicUsize::new(0));
        let inner = EstimatedTranscriber {
            utterances: vec![
                utterance("hello world", vec![word("hello world", 0, 500, true)]),
                utterance("hello world", vec![word("hello world", 0, 500, true)]),
            ],
            calls: inner_calls,
        };
        let aligner = FakeAligner {
            model_name: "partial-aligner",
            languages: TEST_LANGUAGES,
            timings: Ok(vec![AlignedTiming {
                text: "hello world".into(),
                start_ms: 100,
                end_ms: 400,
            }]),
            fail_on_call: Some(2),
            calls: aligner_calls,
            seen_texts: Arc::new(Mutex::new(Vec::new())),
        };
        let transcriber = AlignedTranscriber::new(Box::new(inner), Arc::new(aligner));
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert!(!transcript.utterances[0].words[0].estimated);
        assert!(transcript.utterances[1].words[0].estimated);
        assert_eq!(
            transcript.warnings,
            vec!["word alignment partially failed; some word timings remain estimated".to_owned()]
        );
        let provenance = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.purpose == ModelPurpose::Alignment)
            .unwrap();
        assert_eq!(provenance.status, ModelStatus::Failed);
        assert_eq!(
            provenance.error.as_deref(),
            Some("forced alignment failed for 1 of 2 utterances")
        );
    }

    struct RecordingAligner {
        name: &'static str,
        languages: &'static [&'static str],
        seen: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Aligner for RecordingAligner {
        async fn align(
            &self,
            _audio: AudioInput<'_>,
            _language: &str,
            text: &str,
        ) -> Result<Vec<AlignedTiming>, TranscribeError> {
            self.seen.lock().unwrap().push(text.to_owned());
            Ok(vec![AlignedTiming {
                text: text.to_owned(),
                start_ms: 100,
                end_ms: 400,
            }])
        }

        fn model(&self) -> ModelInfo {
            ModelInfo::new(self.name, "1.0")
        }

        fn supported_languages(&self) -> &'static [&'static str] {
            self.languages
        }
    }

    #[tokio::test]
    async fn multi_aligner_router_routes_by_language_and_records_each_model() {
        let english_seen = Arc::new(Mutex::new(Vec::new()));
        let spanish_seen = Arc::new(Mutex::new(Vec::new()));
        let router = Arc::new(AlignerRouter::new(vec![
            Arc::new(RecordingAligner {
                name: "english-aligner",
                languages: &["en"],
                seen: english_seen.clone(),
            }) as Arc<dyn Aligner>,
            Arc::new(RecordingAligner {
                name: "spanish-aligner",
                languages: &["es", "fr"],
                seen: spanish_seen.clone(),
            }) as Arc<dyn Aligner>,
        ]));
        let inner = EstimatedTranscriber {
            utterances: vec![
                utterance_with("hello", vec![word("hello", 0, 500, true)], Some("en")),
                utterance_with("hola", vec![word("hola", 0, 500, true)], Some("es")),
            ],
            calls: Arc::new(AtomicUsize::new(0)),
        };
        let transcriber = AlignedTranscriber::with_router(Box::new(inner), router);
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert!(transcript.utterances.iter().all(|utterance| {
            utterance
                .words
                .iter()
                .all(|word| !word.estimated && word.start_ms == 100)
        }));
        assert_eq!(*english_seen.lock().unwrap(), vec!["hello".to_owned()]);
        assert_eq!(*spanish_seen.lock().unwrap(), vec!["hola".to_owned()]);
        let models: Vec<_> = transcript
            .model_provenance
            .iter()
            .filter(|entry| entry.purpose == ModelPurpose::Alignment)
            .map(|entry| entry.model.as_str())
            .collect();
        assert_eq!(models, vec!["english-aligner", "spanish-aligner"]);
    }

    struct ConcurrencyProbe {
        active: Arc<AtomicUsize>,
        max_active: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Aligner for ConcurrencyProbe {
        async fn align(
            &self,
            _audio: AudioInput<'_>,
            _language: &str,
            _text: &str,
        ) -> Result<Vec<AlignedTiming>, TranscribeError> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        fn supported_languages(&self) -> &'static [&'static str] {
            TEST_LANGUAGES
        }
    }

    #[tokio::test]
    async fn aligner_router_serializes_calls_by_default() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let aligner: Arc<dyn Aligner> = Arc::new(ConcurrencyProbe {
            active: active.clone(),
            max_active: max_active.clone(),
        });
        let router = AlignerRouter::new(vec![aligner.clone()]);
        let audio = AudioInput {
            bytes: b"audio",
            media_type: "audio/wav",
        };
        let (first, second) = tokio::join!(
            router.call(&aligner, audio, "en", "one"),
            router.call(&aligner, audio, "en", "two")
        );
        assert!(first.is_ok());
        assert!(second.is_ok());
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }
}
