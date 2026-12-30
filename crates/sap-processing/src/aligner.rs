//! Cross-model forced word alignment behind a stage contract.

use std::sync::Arc;

use async_trait::async_trait;
use sap_domain::{ModelProvenance, ModelPurpose, ModelStatus, Transcript, Utterance, Word};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::provenance::{ModelInfo, merge_model_provenance};
use crate::{AudioInput, TranscribeError, TranscribePolicy, Transcriber, TranscriptionOutput};

/// Language codes supported by Qwen3-ForcedAligner-0.6B.
pub const QWEN3_ALIGNER_LANGUAGES: &[&str] = &[
    "zh", "en", "yue", "fr", "de", "it", "ja", "ko", "pt", "ru", "es",
];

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
    aligner: Arc<dyn Aligner>,
}

impl AlignedTranscriber {
    /// Creates a transcriber that aligns estimated words before returning results.
    #[must_use]
    pub fn new(inner: Box<dyn Transcriber>, aligner: Arc<dyn Aligner>) -> Self {
        Self { inner, aligner }
    }

    async fn align_transcript(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        transcript: &mut Transcript,
    ) {
        if !policy.align_words {
            return;
        }
        let model = self.aligner.model();
        let supported = self.aligner.supported_languages();
        let transcript_language = transcript.language.clone();
        let policy_language = policy.language.clone();
        let mut succeeded = false;
        let mut failure: Option<String> = None;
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
            if !crate::rover::language_supported(supported, &language) {
                continue;
            }
            match self.aligner.align(audio, &language, &utterance.text).await {
                Ok(timings) if apply_alignment(utterance, &timings) => {
                    succeeded = true;
                }
                Ok(_) => {
                    failure.get_or_insert_with(|| {
                        "forced alignment did not match transcript text".to_owned()
                    });
                }
                Err(error) => {
                    failure.get_or_insert_with(|| error.to_string());
                }
            }
        }
        if !succeeded && failure.is_none() {
            return;
        }
        let (status, error) = match failure {
            Some(error) => (ModelStatus::Failed, Some(error)),
            None => (ModelStatus::Succeeded, None),
        };
        merge_model_provenance(
            &mut transcript.model_provenance,
            [ModelProvenance {
                model: model.model,
                version: model.version,
                purpose: ModelPurpose::Alignment,
                status,
                error: error.clone(),
                manifest_id: model.manifest_id,
            }],
        );
        if let Some(error) = error {
            let warning = format!("word alignment failed; word timings remain estimated: {error}");
            if !transcript.warnings.contains(&warning) {
                transcript.warnings.push(warning);
            }
        }
    }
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
            "aligner": self.aligner.model_identity(),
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

/// Client for the Qwen3-ForcedAligner sidecar endpoint.
pub struct QwenForcedAlignerClient {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    model: ModelInfo,
}

impl QwenForcedAlignerClient {
    /// Creates a client targeting `/v1/align`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            model: ModelInfo::new("qwen3-forced-aligner", "0.6b"),
        }
    }

    /// Sends `Authorization: Bearer <token>` on requests to the service.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Overrides the model name and version recorded in transcript provenance.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>, version: impl Into<String>) -> Self {
        self.model = ModelInfo::new(model, version);
        self
    }

    /// Attaches an optional model manifest identifier to transcript provenance.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.model = self.model.with_manifest_id(manifest_id);
        self
    }
}

#[derive(Serialize)]
struct AlignRequest<'a> {
    audio: String,
    language: &'a str,
    text: &'a str,
}

#[derive(Deserialize)]
struct AlignResponse {
    #[serde(default)]
    words: Vec<AlignedTiming>,
}

#[async_trait]
impl Aligner for QwenForcedAlignerClient {
    async fn align(
        &self,
        audio: AudioInput<'_>,
        language: &str,
        text: &str,
    ) -> Result<Vec<AlignedTiming>, TranscribeError> {
        use base64::Engine as _;

        let request = AlignRequest {
            audio: base64::engine::general_purpose::STANDARD.encode(audio.bytes),
            language,
            text,
        };
        let response = crate::apply_bearer(
            self.client
                .post(format!("{}/v1/align", self.base_url))
                .json(&request),
            self.token.as_deref(),
        )
        .send()
        .await
        .map_err(|error| TranscribeError::new(format!("forced aligner request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "forced aligner returned {}",
                response.status()
            )));
        }
        let parsed: AlignResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid forced aligner response: {error}"))
        })?;
        Ok(parsed.words)
    }

    fn model(&self) -> ModelInfo {
        self.model.clone()
    }

    fn supported_languages(&self) -> &'static [&'static str] {
        QWEN3_ALIGNER_LANGUAGES
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "qwen_forced_aligner",
            "model": self.model.model,
            "version": self.model.version,
            "manifest_id": &self.model.manifest_id,
            "base_url": self.base_url,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use base64::Engine as _;
    use sap_domain::{ModelPurpose, ModelStatus, Transcript, TranscriptStatus, Utterance, Word};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::provenance::ModelInfo;
    use crate::{AudioInput, TranscribeError, TranscribePolicy, Transcriber};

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

    fn utterance(text: &str, words: Vec<Word>) -> Utterance {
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
            language: Some("en".into()),
            language_confidence: Some(1.0),
            language_source: Some(sap_domain::LanguageSource::Detected),
        }
    }

    fn transcript(utterance: Utterance) -> Transcript {
        Transcript {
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
        words_estimated: bool,
        language: Option<String>,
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
            let mut utterance = utterance(
                "hello world",
                vec![
                    word("hello", 0, 250, self.words_estimated),
                    word(" world", 250, 500, self.words_estimated),
                ],
            );
            utterance.language = self.language.clone();
            let mut transcript = transcript(utterance);
            transcript.language = self.language.clone();
            transcript.languages = self.language.clone().into_iter().collect();
            Ok(transcript)
        }

        fn models(&self) -> Vec<ModelInfo> {
            vec![ModelInfo::new("qwen3-asr", "1.7b")]
        }
    }

    struct FakeAligner {
        timings: Result<Vec<AlignedTiming>, String>,
        calls: Arc<AtomicUsize>,
        languages: &'static [&'static str],
    }

    #[async_trait]
    impl Aligner for FakeAligner {
        async fn align(
            &self,
            _audio: AudioInput<'_>,
            _language: &str,
            _text: &str,
        ) -> Result<Vec<AlignedTiming>, TranscribeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.timings.clone().map_err(TranscribeError::new)
        }

        fn model(&self) -> ModelInfo {
            ModelInfo::new("qwen3-forced-aligner", "0.6b").with_manifest_id("aligner-manifest")
        }

        fn supported_languages(&self) -> &'static [&'static str] {
            self.languages
        }
    }

    fn aligned(
        words_estimated: bool,
        language: Option<&str>,
        timings: Result<Vec<AlignedTiming>, String>,
        languages: &'static [&'static str],
    ) -> (AlignedTranscriber, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let inner_calls = Arc::new(AtomicUsize::new(0));
        let aligner_calls = Arc::new(AtomicUsize::new(0));
        let inner = EstimatedTranscriber {
            words_estimated,
            language: language.map(str::to_owned),
            calls: inner_calls.clone(),
        };
        let aligner = FakeAligner {
            timings,
            calls: aligner_calls.clone(),
            languages,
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
        let (transcriber, _, aligner_calls) = aligned(
            true,
            Some("en"),
            Ok(good_timings()),
            QWEN3_ALIGNER_LANGUAGES,
        );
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

        let (transcriber, inner_calls, aligner_calls) = aligned(
            true,
            Some("nl"),
            Ok(good_timings()),
            QWEN3_ALIGNER_LANGUAGES,
        );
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

        let (transcriber, _, aligner_calls) = aligned(
            true,
            Some("en"),
            Ok(good_timings()),
            QWEN3_ALIGNER_LANGUAGES,
        );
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

        let (transcriber, _, aligner_calls) = aligned(
            false,
            Some("en"),
            Ok(good_timings()),
            QWEN3_ALIGNER_LANGUAGES,
        );
        transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert_eq!(aligner_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn aligned_transcriber_falls_back_with_warning_on_error() {
        let (transcriber, _, _) = aligned(
            true,
            Some("en"),
            Err("aligner down".into()),
            QWEN3_ALIGNER_LANGUAGES,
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
        assert!(
            transcript
                .warnings
                .iter()
                .any(|warning| warning.contains("word alignment failed")
                    && warning.contains("aligner down")),
            "{:?}",
            transcript.warnings
        );
        let provenance = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.purpose == ModelPurpose::Alignment)
            .unwrap();
        assert_eq!(provenance.status, ModelStatus::Failed);
        assert_eq!(provenance.error.as_deref(), Some("aligner down"));
    }

    #[tokio::test]
    async fn aligned_transcriber_warns_when_timings_do_not_match() {
        let (transcriber, _, _) = aligned(
            true,
            Some("en"),
            Ok(vec![AlignedTiming {
                text: "different".into(),
                start_ms: 0,
                end_ms: 100,
            }]),
            QWEN3_ALIGNER_LANGUAGES,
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
        assert!(
            transcript
                .warnings
                .iter()
                .any(|warning| warning.contains("word alignment failed"))
        );
    }

    #[tokio::test]
    async fn qwen_client_sends_audio_text_language_and_parses_words() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/align"))
            .and(header("authorization", "Bearer token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "language": "es",
                "words": [
                    {"text": "hola", "start_ms": 100, "end_ms": 300},
                    {"text": "mundo", "start_ms": 300, "end_ms": 600}
                ]
            })))
            .mount(&server)
            .await;
        let client = QwenForcedAlignerClient::new(server.uri())
            .with_token("token")
            .with_model("aligned", "1.2")
            .with_manifest_id("manifest");
        let timings = client
            .align(
                AudioInput {
                    bytes: b"wav",
                    media_type: "audio/wav",
                },
                "es",
                "hola mundo",
            )
            .await
            .unwrap();
        assert_eq!(timings.len(), 2);
        assert_eq!(timings[0].text, "hola");
        assert_eq!((timings[1].start_ms, timings[1].end_ms), (300, 600));
        assert_eq!(client.supported_languages(), QWEN3_ALIGNER_LANGUAGES);
        assert_eq!(
            client.model(),
            ModelInfo::new("aligned", "1.2").with_manifest_id("manifest")
        );
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = requests[0].body_json().unwrap();
        assert_eq!(body["language"], "es");
        assert_eq!(body["text"], "hola mundo");
        assert_eq!(
            body["audio"],
            base64::engine::general_purpose::STANDARD.encode(b"wav")
        );
    }

    #[tokio::test]
    async fn qwen_client_reports_http_failure() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/align"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let error = QwenForcedAlignerClient::new(server.uri())
            .align(
                AudioInput {
                    bytes: b"wav",
                    media_type: "audio/wav",
                },
                "en",
                "hello",
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("503"), "{error}");
    }
}
