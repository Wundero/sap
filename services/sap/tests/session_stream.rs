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
    let root = std::env::temp_dir().join(format!("sap-session-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let audio_stores = AudioStoreRegistry::new("local", stores).unwrap();
    let session = store
        .create_session("local", DraftMode::Client, "audio/wav", json!({}))
        .await
        .unwrap();

    let app = api::router(api::AppState {
        store: store.clone(),
        audio_stores,
        embedder: None,
        live_transcriber: None,
        tts: None,
        agent: None,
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

    let mut frame = Vec::new();
    frame.extend_from_slice(&0_u16.to_be_bytes());
    frame.extend_from_slice(&0_u16.to_be_bytes());
    frame.extend_from_slice(&0_u64.to_be_bytes());
    frame.extend_from_slice(b"opus-bytes");
    socket.send(Message::Binary(frame)).await.unwrap();
    let ack = next_json(&mut socket).await;
    assert_eq!(ack["type"], "chunk_ack");

    socket
        .send(Message::Text(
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
    assert_eq!(next_json(&mut socket).await["type"], "draft_ack");

    socket
        .send(Message::Text(json!({"type": "close"}).to_string()))
        .await
        .unwrap();
    assert_eq!(next_json(&mut socket).await["type"], "closed");

    let chunks = store.list_session_chunks(session).await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].size_bytes, 10);
    assert!(local.head(&chunks[0].object_key).await.is_ok());
    assert_eq!(
        store.get_session(session).await.unwrap().unwrap().status,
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
