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
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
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
    assert_eq!(bound.model_identity()["kind"], "streaming-fake");
    let mut stream = bound.open_stream(Some("en")).await.unwrap();
    assert_eq!(stream.finish().await.unwrap().len(), 1);
}
