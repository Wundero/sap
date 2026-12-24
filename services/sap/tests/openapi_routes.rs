use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::api::{self, AppState};
use sap_server::auth::{AuthMode, AuthService};
use sap_server::openapi::{admin_document, public_document};
use sap_store::Store;

fn normalize_router_path(path: &str) -> String {
    path.split('/')
        .map(|segment| match segment.strip_prefix(':') {
            Some(name) => format!("{{{name}}}"),
            None => segment.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn router_routes_and_openapi_documents_stay_in_sync() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let root = std::env::temp_dir().join(format!("sap-openapi-routes-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let state = AppState {
        store: store.clone(),
        auth: AuthService::new(store, AuthMode::Disabled),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        embedder: None,
        live_transcriber: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
    };
    let (_router, inventory) = api::router_with_inventory(state);
    let router_routes: BTreeSet<(String, String)> = inventory
        .into_iter()
        .map(|(path, method)| (method.to_ascii_uppercase(), normalize_router_path(path)))
        .collect();
    let mut documented = BTreeSet::new();
    for document in [public_document(), admin_document()] {
        for (path, item) in document["paths"].as_object().unwrap() {
            for (method, operation) in item.as_object().unwrap() {
                if operation.get("operationId").is_some() {
                    documented.insert((method.to_ascii_uppercase(), path.clone()));
                }
            }
        }
    }
    assert_eq!(router_routes, documented);
    let _ = tokio::fs::remove_dir_all(root).await;
}
