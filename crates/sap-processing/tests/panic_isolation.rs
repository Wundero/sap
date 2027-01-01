use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sap_domain::{Transcript, TranscriptStatus};
use sap_processing::{
    AudioInput, BoundAsr, FaultIsolatedTranscriber, ModelManifest, StreamEvent, StreamingSession,
    TranscribeError, TranscribePolicy, Transcriber,
};

struct PanicOnce {
    panicked: AtomicBool,
}

#[async_trait]
impl Transcriber for PanicOnce {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if !self.panicked.swap(true, Ordering::SeqCst) {
            panic!("simulated tinyasr panic");
        }
        Ok(Transcript {
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        })
    }
}

#[tokio::test]
async fn release_profile_unwinds_and_panic_fails_only_that_call() {
    const {
        assert!(
            cfg!(panic = "unwind"),
            "release profile must use panic = \"unwind\" so in-process model panics are contained"
        );
    }
    let isolated = FaultIsolatedTranscriber::new(
        Box::new(PanicOnce {
            panicked: AtomicBool::new(false),
        }),
        1,
        Duration::from_secs(1),
    );
    let audio = AudioInput {
        bytes: b"audio",
        media_type: "audio/wav",
    };
    let error = isolated
        .transcribe(audio, &TranscribePolicy::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("panicked"), "{error}");
    let transcript = isolated
        .transcribe(audio, &TranscribePolicy::default())
        .await
        .unwrap();
    assert_eq!(transcript.language.as_deref(), Some("en"));
}

struct FakeStream;

#[async_trait]
impl StreamingSession for FakeStream {
    async fn push_pcm(&mut self, _pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(vec![StreamEvent::Partial {
            text: "hello".into(),
        }])
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(vec![StreamEvent::Final {
            text: "hello".into(),
            language: Some("en".into()),
        }])
    }
}

struct StreamingFake;

#[async_trait]
impl Transcriber for StreamingFake {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError::new("unused"))
    }

    fn model_identity(&self) -> serde_json::Value {
        serde_json::json!({"kind": "streaming-fake"})
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        _language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        Ok(Box::new(FakeStream))
    }
}

struct TimedStream;

#[async_trait]
impl StreamingSession for TimedStream {
    async fn push_pcm(&mut self, _pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(vec![StreamEvent::Partial {
            text: "timed".into(),
        }])
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(vec![StreamEvent::Final {
            text: "timed".into(),
            language: Some("en".into()),
        }])
    }

    fn last_first_text_ms(&self) -> Option<u64> {
        Some(7)
    }
}

struct ImmediateStreaming;

#[async_trait]
impl Transcriber for ImmediateStreaming {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError::new("unused"))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        _language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        Ok(Box::new(TimedStream))
    }
}

#[tokio::test]
async fn stream_open_respects_concurrency_limit_and_timeout() {
    let isolated =
        FaultIsolatedTranscriber::new(Box::new(ImmediateStreaming), 1, Duration::from_millis(20));
    let mut first = isolated.open_stream(Some("en")).await.unwrap();
    let error = isolated.open_stream(Some("en")).await.err().unwrap();
    assert!(error.to_string().contains("concurrency limit"), "{error}");
    let events = first.push_pcm(&[0]).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(first.last_first_text_ms(), Some(7));
    first.finish().await.unwrap();
    let mut next = isolated.open_stream(Some("en")).await.unwrap();
    next.finish().await.unwrap();
}

struct SlowOpenStreaming;

#[async_trait]
impl Transcriber for SlowOpenStreaming {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError::new("unused"))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        _language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(Box::new(TimedStream))
    }
}

#[tokio::test]
async fn stream_open_times_out_when_backend_hangs() {
    let isolated =
        FaultIsolatedTranscriber::new(Box::new(SlowOpenStreaming), 1, Duration::from_millis(20));
    let started = std::time::Instant::now();
    let error = isolated.open_stream(Some("en")).await.err().unwrap();
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_millis(150));
    let error = isolated.open_stream(Some("en")).await.err().unwrap();
    assert!(error.to_string().contains("timed out"), "{error}");
}

struct PanickingOpenStreaming;

#[async_trait]
impl Transcriber for PanickingOpenStreaming {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError::new("unused"))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        _language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        panic!("simulated stream open panic");
    }
}

#[tokio::test]
async fn stream_open_contains_panics() {
    let isolated = FaultIsolatedTranscriber::new(
        Box::new(PanickingOpenStreaming),
        1,
        Duration::from_millis(50),
    );
    let error = isolated.open_stream(Some("en")).await.err().unwrap();
    assert!(error.to_string().contains("panicked"), "{error}");
}

#[tokio::test]
async fn wrappers_preserve_streaming_and_model_identity() {
    let manifest = ModelManifest::parse(
        r#"
schema = 1
id = "tinyasr"
version = "1.0.0"
architecture = "tinyasr"
backend = "native"
[capabilities]
stages = ["asr"]
[license]
spdx = "Apache-2.0"
commercial_use = "allowed"
[weights]
uri = "s3://models/tinyasr.tar"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
    )
    .unwrap();
    let isolated =
        FaultIsolatedTranscriber::new(Box::new(StreamingFake), 1, Duration::from_secs(1));
    let bound = BoundAsr::new(manifest.binding(), Box::new(isolated));
    assert!(bound.supports_streaming());
    assert_eq!(bound.model_identity()["kind"], "bound_asr");
    assert_eq!(bound.model_identity()["model"], "tinyasr");
    let mut stream = bound.open_stream(Some("en")).await.unwrap();
    assert_eq!(stream.finish().await.unwrap().len(), 1);
}
