use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::DraftMode;
use sap_server::api;
use sap_store::Store;
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn stream_stores_chunk_and_opt_in_draft_then_closes_session() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-session-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let audio_stores = AudioStoreRegistry::new("local", stores).unwrap();
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Client,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();

    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores,
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    assert_eq!(next_json(&mut socket).await["type"], "snapshot");

    let wav = wav_bytes();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::binary(frame)).await.unwrap();
    let ack = next_json(&mut socket).await;
    assert_eq!(ack["type"], "chunk_ack");

    socket
        .send(Message::text(
            json!({
                "type": "draft",
                "draft": {
                    "stream_id": 0,
                    "channel_index": 0,
                    "start_ms": 0,
                    "end_ms": 500,
                    "text": "untrusted local draft"
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let draft_ack = next_json(&mut socket).await;
    assert_eq!(draft_ack["type"], "draft_ack", "{draft_ack}");

    socket
        .send(Message::text(json!({"type": "close"}).to_string()))
        .await
        .unwrap();
    loop {
        let message = next_json(&mut socket).await;
        match message["type"].as_str() {
            Some("event") => continue,
            _ => {
                assert_eq!(message["type"], "closed");
                break;
            }
        }
    }

    let chunks = store
        .list_session_chunks(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].size_bytes, wav.len() as i64);
    assert!(local.head(&chunks[0].object_key).await.is_ok());
    assert_eq!(
        store
            .get_session(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap()
            .unwrap()
            .status,
        sap_domain::SessionStatus::Closed
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

async fn next_json(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> serde_json::Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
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
