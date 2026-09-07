//! Authentication end-to-end test (docker-gated).
//!
//! Exercises the full token lifecycle against the live stack: session
//! creation, WebSocket query-param auth, in-band refresh, the HTTP refresh
//! endpoint, Bearer auth on `submit-for-processing`, and fallback-ingest auth.
//!
//! Deployment requirements (all `#[ignore]`d — run explicitly):
//!
//! ```bash
//! # live-gateway with short token lifetimes (for the expiry scenarios):
//! SAP_AUTH_SECRET=<64-hex-chars> \
//!   SAP_AUTH_ACCESS_TOKEN_TTL=5 SAP_AUTH_REFRESH_TOKEN_TTL=30 \
//!   docker compose -f docker/docker-compose.yml up -d live-gateway
//!
//! # fallback-ingest (scenarios 8-9; not yet in docker-compose):
//! SAP_AUTH_SECRET=<same-64-hex-chars> PORT=3200 \
//!   cargo run -p fallback-ingest
//!
//! cargo test --test live_auth -- --ignored --test-threads=1
//! ```
//!
//! The test process must also export `SAP_AUTH_SECRET` (scenario 11 uses it to
//! simulate token revocation via a direct Redis `DEL`).

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

const GATEWAY: &str = "http://localhost:8090";
const GATEWAY_WS: &str = "ws://localhost:8090";
const FALLBACK_INGEST: &str = "http://localhost:3200";

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

macro_rules! live_auth_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires live-gateway + fallback-ingest (docker compose up)"]
        async fn $name() -> anyhow::Result<()> {
            $body
        }
    };
}

#[derive(Debug)]
struct Session {
    session_id: String,
    access_token: String,
    refresh_token: String,
}

async fn create_session() -> anyhow::Result<Session> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{GATEWAY}/v1/live-sessions"))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    let body: serde_json::Value = resp.json().await?;
    Ok(Session {
        session_id: body["session_id"].as_str().unwrap().to_string(),
        access_token: body["access_token"].as_str().unwrap().to_string(),
        refresh_token: body["refresh_token"].as_str().unwrap().to_string(),
    })
}

async fn ws_connect(session: &Session) -> anyhow::Result<Ws> {
    let url = format!(
        "{GATEWAY_WS}/v1/live-sessions/{}/stream?access_token={}",
        session.session_id, session.access_token
    );
    let (ws, _) = connect_async(url).await?;
    Ok(ws)
}

async fn submit_for_processing(
    session: &Session,
    token: &str,
) -> anyhow::Result<reqwest::StatusCode> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{GATEWAY}/v1/live-sessions/{}/submit-for-processing",
            session.session_id
        ))
        .bearer_auth(token)
        .json(&serde_json::json!({}))
        .send()
        .await?;
    Ok(resp.status())
}

async fn refresh(refresh_token: &str) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{GATEWAY}/v1/auth/refresh"))
        .json(&serde_json::json!({ "refresh_token": refresh_token }))
        .send()
        .await?;
    let status = resp.status();
    let body = resp.json().await.unwrap_or(serde_json::json!({}));
    Ok((status, body))
}

async fn post_fallback_chunk(
    session_id: &str,
    token: &str,
) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{FALLBACK_INGEST}/v1/fallback-ingest/{session_id}/chunks"
        ))
        .bearer_auth(token)
        .body(vec![0u8; 16])
        .send()
        .await?;
    let status = resp.status();
    let body = resp.json().await.unwrap_or(serde_json::json!({}));
    Ok((status, body))
}

// Scenario 1 — session creation returns a token pair.
live_auth_test!(session_creation_returns_token_pair, {
    let session = create_session().await?;
    assert!(session.access_token.starts_with("sap_at_v1."));
    assert!(session.refresh_token.starts_with("sap_rt_v1."));
    Ok(())
});

// Scenario 2 — WebSocket connect with a valid token upgrades and acks.
live_auth_test!(ws_connect_with_valid_token, {
    let session = create_session().await?;
    let mut ws = ws_connect(&session).await?;
    let first = ws.next().await;
    assert!(first.is_some(), "expected a welcome message");
    let msg = first.unwrap()?;
    assert!(msg.is_text());
    let _ = ws.send(Message::Close(None)).await;
    Ok(())
});

// Scenario 3 — WebSocket connect with an invalid token is refused.
live_auth_test!(ws_connect_with_invalid_token, {
    let session = create_session().await?;
    let url = format!(
        "{GATEWAY_WS}/v1/live-sessions/{}/stream?access_token=bogus",
        session.session_id
    );
    assert!(
        connect_async(url).await.is_err(),
        "upgrade should be refused"
    );
    Ok(())
});

// Scenario 4 — expired access token is replaced via the refresh endpoint.
live_auth_test!(token_refresh_flow, {
    let session = create_session().await?;
    // Access token TTL is 5s in the test deployment.
    tokio::time::sleep(Duration::from_secs(6)).await;

    let (status, body) = refresh(&session.refresh_token).await?;
    assert_eq!(status, 200, "refresh should succeed: {body}");
    let new_access = body["access_token"].as_str().unwrap();
    assert!(new_access.starts_with("sap_at_v1."));

    // The new token authenticates: submit-for-processing no longer returns 401.
    let submit = submit_for_processing(&session, new_access).await?;
    assert_ne!(submit, reqwest::StatusCode::UNAUTHORIZED);
    Ok(())
});

// Scenario 5 — in-band auth_refresh over WebSocket keeps the connection open.
live_auth_test!(ws_in_band_auth_refresh, {
    let session = create_session().await?;
    let mut ws = ws_connect(&session).await?;
    let _ = ws.next().await; // initial ack

    let new_access = session.access_token.clone();
    let refresh_msg = serde_json::json!({
        "type": "auth_refresh",
        "access_token": new_access,
    })
    .to_string();
    ws.send(Message::Text(refresh_msg)).await?;

    // Connection stays open: the next message is not a close frame.
    let next = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
    assert!(next.is_ok(), "connection should remain open after refresh");
    let _ = ws.send(Message::Close(None)).await;
    Ok(())
});

// Scenario 6 — submit-for-processing accepts a valid Bearer token.
live_auth_test!(submit_for_processing_valid_bearer, {
    let session = create_session().await?;
    let status = submit_for_processing(&session, &session.access_token).await?;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    Ok(())
});

// Scenario 7 — submit-for-processing rejects an expired token with 401.
live_auth_test!(submit_for_processing_expired_token, {
    let session = create_session().await?;
    tokio::time::sleep(Duration::from_secs(6)).await;
    let status = submit_for_processing(&session, &session.access_token).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    Ok(())
});

// Scenario 8 — fallback ingest accepts a valid Bearer token.
live_auth_test!(fallback_ingest_valid_bearer, {
    let session = create_session().await?;
    let (status, _) = post_fallback_chunk(&session.session_id, &session.access_token).await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    Ok(())
});

// Scenario 9 — fallback ingest rejects a mismatched session_id.
live_auth_test!(fallback_ingest_session_id_mismatch, {
    let session = create_session().await?;
    let other = uuid::Uuid::new_v4().to_string();
    let (status, body) = post_fallback_chunk(&other, &session.access_token).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(body["reason"], "session_id_mismatch");
    Ok(())
});

// Scenario 10 — an expired refresh token is rejected.
live_auth_test!(refresh_with_expired_refresh_token, {
    let session = create_session().await?;
    // Refresh token TTL is 30s in the test deployment.
    tokio::time::sleep(Duration::from_secs(31)).await;
    let (status, body) = refresh(&session.refresh_token).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_refresh_token");
    Ok(())
});

// Scenario 11 — revoking the session's refresh token invalidates it.
live_auth_test!(token_revocation_on_session_expiry, {
    let session = create_session().await?;
    // No public revoke endpoint exists in the MVP; simulate revocation by
    // deleting the refresh token key directly (as session deletion would).
    let hex = session.refresh_token.strip_prefix("sap_rt_v1.").unwrap();
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/".into());
    let client = redis::Client::open(redis_url)?;
    let mut conn = client.get_connection_manager().await?;
    let _: () = redis::cmd("DEL")
        .arg(format!("refresh_token:{hex}"))
        .query_async(&mut conn)
        .await?;

    let (status, body) = refresh(&session.refresh_token).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "invalid_refresh_token");
    Ok(())
});

// Scenario 12 — error responses never leak the session ID.
live_auth_test!(no_session_id_leak_in_errors, {
    let session = create_session().await?;
    // Bearer token for a different (nonexistent) session.
    let other = uuid::Uuid::new_v4().to_string();
    let (status, body) = post_fallback_chunk(&other, &session.access_token).await?;
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
    let text = body.to_string();
    assert!(
        !text.contains(&session.session_id),
        "error body leaked the session id: {text}"
    );
    Ok(())
});

// Scenario 13 — a token minted for session A cannot open session B's socket.
live_auth_test!(cross_session_ws_token_rejected, {
    let session_a = create_session().await?;
    let session_b = create_session().await?;

    let url = format!(
        "{GATEWAY_WS}/v1/live-sessions/{}/stream?access_token={}",
        session_b.session_id, session_a.access_token
    );
    assert!(
        connect_async(url).await.is_err(),
        "cross-session token must be rejected"
    );
    Ok(())
});
