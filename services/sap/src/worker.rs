use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sap_audio_store::AudioStoreRegistry;
use sap_domain::WorkKind;
use sap_processing::{AudioInput, TranscribePolicy, Transcriber};
use sap_store::{Claim, Store};
use sap_worker::{HandlerError, WorkHandler, WorkerOptions, run_once};
use serde_json::Value;
use tokio::io::AsyncReadExt;

struct TranscriptionHandler {
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
}

#[async_trait]
impl WorkHandler for TranscriptionHandler {
    async fn handle(&self, claim: &Claim) -> Result<Value, HandlerError> {
        let snapshot = self
            .store
            .get_job(claim.job_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("job disappeared"))?;
        let audio = self
            .store
            .get_audio(snapshot.job.audio_id)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?
            .ok_or_else(|| HandlerError::new("audio object disappeared"))?;
        let audio_store = self.audio_stores.get(&audio.destination).ok_or_else(|| {
            HandlerError::new(format!("unknown destination {}", audio.destination))
        })?;
        let mut reader = audio_store
            .get(&audio.object_key)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        let policy: TranscribePolicy = serde_json::from_value(claim.input.clone())
            .map_err(|error| HandlerError::new(format!("invalid policy: {error}")))?;
        let transcript = self
            .transcriber
            .transcribe(
                AudioInput {
                    bytes: &bytes,
                    media_type: &audio.media_type,
                },
                &policy,
            )
            .await
            .map_err(|error| HandlerError::new(error.to_string()))?;
        serde_json::to_value(transcript)
            .map_err(|error| HandlerError::new(format!("invalid transcript: {error}")))
    }
}

pub async fn run(
    store: Store,
    audio_stores: AudioStoreRegistry,
    transcriber: Arc<dyn Transcriber>,
    worker_id: String,
) {
    let handler = TranscriptionHandler {
        store,
        audio_stores,
        transcriber,
    };
    let options = WorkerOptions {
        worker_id,
        kinds: vec![WorkKind::Transcribe],
        lease: Duration::from_secs(60),
        retry_delay: Duration::from_secs(5),
    };
    loop {
        match run_once(&handler.store, &handler, &options).await {
            Ok(true) => {}
            Ok(false) => tokio::time::sleep(Duration::from_millis(250)).await,
            Err(error) => {
                tracing::error!(%error, "worker iteration failed");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_audio_store::{AudioStore, LocalAudioStore};
    use sap_domain::{AudioObject, AudioObjectId};
    use sap_processing::SecondaryHttpTranscriber;
    use sap_store::Store;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn worker_stores_final_transcript_for_queued_job() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello",
                "language": "en",
                "tokens": [{"text": "hello", "confidence": 0.9, "start": 0.0, "end": 0.5}]
            })))
            .mount(&server)
            .await;

        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let root = std::env::temp_dir().join(format!("sap-server-test-{}", uuid::Uuid::new_v4()));
        let local = Arc::new(LocalAudioStore::new(&root));
        let audio_stores = AudioStoreRegistry::new(
            "local",
            std::collections::HashMap::from([(
                "local".to_owned(),
                local.clone() as Arc<dyn sap_audio_store::AudioStore>,
            )]),
        )
        .unwrap();
        let id = AudioObjectId::new();
        let key = id.to_string();
        let mut bytes: &[u8] = b"audio";
        local.put(&key, &mut bytes).await.unwrap();
        store
            .create_audio(&AudioObject {
                id,
                destination: "local".into(),
                object_key: key,
                media_type: "audio/wav".into(),
                size_bytes: 5,
            })
            .await
            .unwrap();
        let job = store
            .create_job(id, serde_json::json!({"language": "en"}))
            .await
            .unwrap();

        let handler = TranscriptionHandler {
            store: store.clone(),
            audio_stores,
            transcriber: Arc::new(SecondaryHttpTranscriber::new(server.uri())),
        };
        let options = WorkerOptions {
            worker_id: "test-worker".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(10),
            retry_delay: Duration::ZERO,
        };
        assert!(run_once(&store, &handler, &options).await.unwrap());

        let snapshot = store.get_job(job).await.unwrap().unwrap();
        assert_eq!(snapshot.job.status, sap_domain::JobStatus::Succeeded);
        assert_eq!(snapshot.result.unwrap()["utterances"][0]["text"], "hello");
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
