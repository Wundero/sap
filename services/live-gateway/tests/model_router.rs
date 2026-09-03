//! Integration tests for ASR model routing (Task 3).
//!
//! Tests 1-4 cover pure routing decisions; tests 5-8 exercise the real
//! WebSocket connect lifecycle against an in-process echo server (fallback
//! degradation, per-turn selection, graceful close).

use std::collections::HashMap;

use futures_util::{SinkExt, StreamExt};
use live_gateway::language_id::LidResult;
use live_gateway::model_router::{ModelRouter, ModelRouterConfig, ModelType};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn lid(language: &str, confidence: f32) -> LidResult {
    LidResult {
        language_code: language.to_string(),
        confidence,
    }
}

fn router(fallback_url: &str, fast_languages: HashMap<String, String>) -> ModelRouter {
    ModelRouter::new(ModelRouterConfig {
        fallback_url: fallback_url.to_string(),
        fast_languages,
        min_lid_confidence: 0.5,
    })
}

/// Bind an ephemeral port then drop it so connections are refused.
fn refused_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("ws://{addr}")
}

/// Spawn a WS echo server on an ephemeral port; returns its URL.
async fn spawn_echo_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        Message::Binary(data) => {
                            if ws.send(Message::Binary(data)).await.is_err() {
                                break;
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });
    format!("ws://{addr}")
}

#[test]
fn test_fast_language_routes_to_fast_model() {
    let router = router(
        "ws://fallback/stream",
        HashMap::from([("en".to_string(), "ws://fast-en/stream".to_string())]),
    );
    let selection = router.select_model(Some(&lid("en", 0.9)));
    assert_eq!(selection.url, "ws://fast-en/stream");
    assert_eq!(
        selection.model_type,
        ModelType::Fast {
            language: "en".to_string()
        }
    );
}

#[test]
fn test_unknown_language_routes_to_fallback() {
    let router = router(
        "ws://fallback/stream",
        HashMap::from([("en".to_string(), "ws://fast-en/stream".to_string())]),
    );
    let selection = router.select_model(Some(&lid("xx", 0.9)));
    assert_eq!(selection.url, "ws://fallback/stream");
    assert_eq!(selection.model_type, ModelType::Fallback);
}

#[test]
fn test_low_confidence_routes_to_fallback() {
    let router = router(
        "ws://fallback/stream",
        HashMap::from([("en".to_string(), "ws://fast-en/stream".to_string())]),
    );
    let selection = router.select_model(Some(&lid("en", 0.3)));
    assert_eq!(selection.url, "ws://fallback/stream");
    assert_eq!(selection.model_type, ModelType::Fallback);
}

#[test]
fn test_missing_lid_routes_to_fallback() {
    let router = router(
        "ws://fallback/stream",
        HashMap::from([("en".to_string(), "ws://fast-en/stream".to_string())]),
    );
    let selection = router.select_model(None);
    assert_eq!(selection.url, "ws://fallback/stream");
    assert_eq!(selection.model_type, ModelType::Fallback);
}

#[tokio::test]
async fn test_fast_connection_failure_falls_back_to_fallback() {
    let fallback_url = spawn_echo_server().await;
    let fast_url = refused_url();
    let router = router(&fallback_url, HashMap::from([("en".to_string(), fast_url)]));
    let selection = router.select_model(Some(&lid("en", 0.9)));
    assert!(matches!(selection.model_type, ModelType::Fast { .. }));

    let conn = router
        .connect(&selection)
        .await
        .expect("fallback connect should succeed");
    assert_eq!(*conn.model_type(), ModelType::Fallback);
    assert_eq!(conn.model_url(), fallback_url);
}

#[tokio::test]
async fn test_fallback_connection_failure_returns_error() {
    let router = router(&refused_url(), HashMap::new());
    let selection = router.select_model(None);
    assert!(matches!(selection.model_type, ModelType::Fallback));
    assert!(router.connect(&selection).await.is_err());
}

#[tokio::test]
async fn test_connection_cleanup_on_turn_end() {
    let url = spawn_echo_server().await;
    let router = router(&url, HashMap::new());
    let selection = router.select_model(None);
    let mut conn = router.connect(&selection).await.unwrap();

    conn.send_audio(&[1, 2, 3]).await.unwrap();
    let echoed = conn.next_message().await.unwrap().unwrap();
    match echoed {
        Message::Binary(data) => assert_eq!(data, vec![1, 2, 3]),
        other => panic!("expected binary echo, got {other:?}"),
    }

    conn.close().await.unwrap();
}

#[test]
fn test_mixed_language_session_per_turn_routing() {
    let router = router(
        "ws://fallback/stream",
        HashMap::from([
            ("en".to_string(), "ws://fast-en/stream".to_string()),
            ("zh".to_string(), "ws://fast-zh/stream".to_string()),
        ]),
    );
    let en = router.select_model(Some(&lid("en", 0.9)));
    let zh = router.select_model(Some(&lid("zh", 0.9)));
    assert!(matches!(&en.model_type, ModelType::Fast { language } if language == "en"));
    assert!(matches!(&zh.model_type, ModelType::Fast { language } if language == "zh"));
    assert_ne!(en.url, zh.url);
}
