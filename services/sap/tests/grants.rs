use std::collections::HashMap;
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn recording_grants_re_mint_revoke_and_mint_single_use_tickets() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424246)")
        .execute(&mut *db_lock)
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("grant-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("grant-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let secret = generate_api_key("sapk_");
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();

    let root = std::env::temp_dir().join(format!("sap-grant-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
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
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .json(&json!({
            "source": "live",
            "destination": "local",
            "grant": {"user_ref": "user-42"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = created["id"].as_str().unwrap().to_owned();
    let first_grant = created["grant"]["token"].as_str().unwrap().to_owned();

    let read = client
        .get(format!("{base}/v1/recordings/{recording_id}"))
        .bearer_auth(&first_grant)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 200);

    let listing = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth(&first_grant)
        .send()
        .await
        .unwrap();
    assert_eq!(listing.status(), 403);

    let deleting = client
        .delete(format!("{base}/v1/recordings/{recording_id}"))
        .bearer_auth(&first_grant)
        .send()
        .await
        .unwrap();
    assert_eq!(deleting.status(), 403);

    let reminted: Value = client
        .post(format!("{base}/v1/recordings/{recording_id}/grants"))
        .bearer_auth(&secret)
        .json(&json!({"user_ref": "user-42", "scopes": ["jobs:read", "live:use"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second_grant = reminted["token"].as_str().unwrap().to_owned();
    let reminted_id = reminted["id"].as_str().unwrap().to_owned();
    assert_eq!(
        client
            .get(format!("{base}/v1/recordings/{recording_id}"))
            .bearer_auth(&second_grant)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let ticket_response: Value = client
        .post(format!("{base}/v1/live-tickets"))
        .bearer_auth(&second_grant)
        .json(&json!({
            "resource_kind": "recording",
            "resource_id": recording_id,
            "operation": "stream"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ws_url = format!("ws://{address}/v1/recordings/{recording_id}/stream");
    let ticket = ticket_response["ticket"].as_str().unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    socket
        .send(Message::text(
            json!({"type": "authenticate", "ticket": ticket}).to_string(),
        ))
        .await
        .unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(text) if text.contains("authenticated")));
    socket.close(None).await.unwrap();
    let (mut replay, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    replay
        .send(Message::text(
            json!({"type": "authenticate", "ticket": ticket}).to_string(),
        ))
        .await
        .unwrap();
    let rejected = tokio::time::timeout(std::time::Duration::from_secs(2), replay.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(&rejected, Message::Text(text) if text.contains("auth_failed"))
            || matches!(rejected, Message::Close(_))
    );

    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .json(&json!({
            "destination": "local",
            "grant": {"user_ref": "user-42"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let conversation_id = conversation["id"].as_str().unwrap();
    let conversation_grant = conversation["grant"]["token"].as_str().unwrap();
    let conversation_read = client
        .get(format!("{base}/v1/conversations/{conversation_id}"))
        .bearer_auth(conversation_grant)
        .send()
        .await
        .unwrap();
    assert_eq!(conversation_read.status(), 200);

    let revoked = client
        .delete(format!("{base}/v1/grants/{reminted_id}"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 200);
    let after_revoke = client
        .get(format!("{base}/v1/recordings/{recording_id}"))
        .bearer_auth(&second_grant)
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), 401);

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
