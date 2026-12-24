use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::api;
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn upload_recording_resumes_checks_checksums_and_deletes() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-recording-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let app = api::router(api::AppState {
        store: store.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        embedder: None,
        live_transcriber: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let wav = wav_bytes();
    let checksum = sap_server::upload::sha256_hex(&wav);

    let created: Value = client
        .post(format!("http://{address}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "media_type": "audio/wav",
            "expected_size_bytes": wav.len(),
            "checksum_sha256": checksum,
            "title": "sample.wav"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["status"], "uploading");

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/recordings/{id}/stream"))
            .await
            .unwrap();
    assert_eq!(next_json(&mut socket).await["type"], "snapshot");
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::Binary(frame.clone())).await.unwrap();
    let ack = next_json(&mut socket).await;
    assert_eq!(ack["type"], "chunk_ack");
    assert_eq!(ack["watermark"], 1);
    socket.send(Message::Binary(frame.clone())).await.unwrap();
    assert_eq!(next_json(&mut socket).await["watermark"], 1);

    let conflict = sap_server::upload::encode_chunk(0, 0, 0, b"different");
    socket.send(Message::Binary(conflict)).await.unwrap();
    let error = next_json(&mut socket).await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["code"], "sequence_conflict");

    let gap = sap_server::upload::encode_chunk(0, 0, 2, b"gap");
    socket.send(Message::Binary(gap)).await.unwrap();
    assert_eq!(next_json(&mut socket).await["code"], "sequence_gap");

    let feedback: Value = client
        .get(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(feedback["uploaded_bytes"], wav.len());

    let finalized = client
        .post(format!("http://{address}/v1/recordings/{id}/finalize"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(finalized.status().is_success());

    let list: Value = client
        .get(format!("http://{address}/v1/recordings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"][0]["id"], id);

    let deleted = client
        .delete(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    let gone = client
        .get(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

async fn next_json(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("message timeout")
            .expect("socket ended")
            .expect("socket error");
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

fn wav_bytes() -> Vec<u8> {
    let data_len: u32 = 16000;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&16000_u32.to_le_bytes());
    bytes.extend_from_slice(&32000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    bytes
}
