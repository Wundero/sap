//! Integration tests for the XAUTOCLAIM reaper.
//!
//! All tests produce-compile-fail: they compile against existing
//! `StreamConsumer` / `StreamProducer` APIs but FAIL assertions because
//! the reaper implementation (delivery-count tracking, dead-letter
//! routing) does not exist yet.  This is the RED phase.

use redis::aio::ConnectionManager;
use redis::cmd;
use sap_redis::consumer::{ReaperConfig, StreamConsumer};
use sap_redis::producer::StreamProducer;
use serde::{Deserialize, Serialize};
use std::time::Duration;

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct TestMsg {
    job_id: String,
    text: String,
}

async fn get_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
    client.get_connection_manager().await.unwrap()
}

async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
    }
}

/// Short alphanumeric suffix so every test has a unique stream key.
fn unique_suffix() -> String {
    uuid::Uuid::new_v4()
        .to_string()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(8)
        .collect()
}

// ---------------------------------------------------------------------------
// Test 1 — claim a stale message after a simulated crash
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_reaper_claims_stale_message() {
    let suffix = unique_suffix();
    let stream = format!("test:reaper:claims_stale:{suffix}");
    let group = "grp_claims";
    let mut conn = get_conn().await;

    let job_id = uuid::Uuid::new_v4().to_string();
    let msg = TestMsg {
        job_id: job_id.clone(),
        text: "hello".into(),
    };

    // 1. Produce one message
    let mut producer = StreamProducer::new(conn.clone());
    let msg_id = producer.enqueue(&stream, &msg).await.expect("enqueue");

    // 2. Consumer c1 reads the message (XREADGROUP → PEL), but does NOT ack
    //    (simulates a crash / hung consumer).
    let mut c1 = StreamConsumer::new(conn.clone(), &stream, group, "c1")
        .await
        .expect("c1 create");
    let reply = c1
        .next_message(2000)
        .await
        .expect("c1 read")
        .expect("got message");
    assert_eq!(reply.keys[0].ids[0].id, msg_id);
    // NO ack — message stays in the PEL.

    // Wait so the message exceeds the min-idle threshold.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // 3. A fresh consumer c2 on the same group claims the stale entry.
    let mut c2 = StreamConsumer::new(conn.clone(), &stream, group, "c2")
        .await
        .expect("c2 create");
    let claim_reply = c2
        .claim_pending(Duration::from_secs(1))
        .await
        .expect("claim_pending");

    // 4. Assert the stale message was claimed and its data is intact.
    assert_eq!(
        claim_reply.ids.len(),
        1,
        "claimed exactly one stale message"
    );
    let claimed = &claim_reply.ids[0];
    assert_eq!(claimed.id, msg_id);
    let data: String = claimed.get("data").expect("data field present");
    let back: TestMsg = serde_json::from_str(&data).expect("deserialize");
    assert_eq!(back, msg);

    let job_key = format!("job:{job_id}");
    cleanup(&mut conn, &[&stream, &job_key]).await;
}

// ---------------------------------------------------------------------------
// Test 2 — exceeding delivery_count should ack + dead-letter the message
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_reaper_exceeds_delivery_count() {
    let suffix = unique_suffix();
    let stream = format!("test:reaper:exceeds:{suffix}");
    let group = "grp_exceeds";
    let mut conn = get_conn().await;

    let job_id = uuid::Uuid::new_v4().to_string();
    let job_key = format!("job:{job_id}");

    // 1. Set delivery_count to 3 in the job hash — exceeds the reaper threshold.
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("delivery_count")
        .arg(3)
        .query_async(&mut conn)
        .await
        .unwrap();

    let msg = TestMsg {
        job_id: job_id.clone(),
        text: "exceeds".into(),
    };

    // 2. Produce and read (no ack) → PEL.
    let mut producer = StreamProducer::new(conn.clone());
    let msg_id = producer.enqueue(&stream, &msg).await.expect("enqueue");

    let mut c1 = StreamConsumer::new(conn.clone(), &stream, group, "c1")
        .await
        .expect("c1 create");
    let reply = c1
        .next_message(2000)
        .await
        .expect("read")
        .expect("got message");
    assert_eq!(reply.keys[0].ids[0].id, msg_id);
    // NO ack.

    tokio::time::sleep(Duration::from_secs(2)).await;

    // 3. Claim — the reaper sees delivery_count ≥ threshold,
    //    XACKs the message, and pushes it to dead-letter.
    let mut c2 = StreamConsumer::new(conn.clone(), &stream, group, "c2")
        .await
        .expect("c2 create");
    let reaper_config = ReaperConfig {
        min_idle_ms: 1_000,
        max_delivery_count: 3,
        ..ReaperConfig::default()
    };
    c2.reclaim_stale(&reaper_config, &mut conn)
        .await
        .expect("reclaim");

    // 4. Assertions (FAIL in RED phase — claim_pending only does XAUTOCLAIM):

    // a) Message should be XACK'd — not in the PEL anymore.
    let pending = c2.pending_count().await.expect("pending count");
    assert_eq!(
        pending, 0,
        "message should be acked after exceeding delivery count"
    );

    // b) Dead-letter stream should contain the routed message.
    let dl_len: usize = cmd("XLEN")
        .arg("q:dead-letter")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert!(
        dl_len > 0,
        "dead-letter stream should contain the message"
    );

    cleanup(&mut conn, &[&stream, &job_key, "q:dead-letter"]).await;
}

// ---------------------------------------------------------------------------
// Test 3 — delivery_count is incremented on each claim
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_reaper_delivery_count_incremented() {
    let suffix = unique_suffix();
    let stream = format!("test:reaper:incremented:{suffix}");
    let group = "grp_incremented";
    let mut conn = get_conn().await;

    let job_id = uuid::Uuid::new_v4().to_string();
    let job_key = format!("job:{job_id}");

    // 1. Set delivery_count to 1 — below the dead-letter threshold.
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("delivery_count")
        .arg(1)
        .query_async(&mut conn)
        .await
        .unwrap();

    let msg = TestMsg {
        job_id: job_id.clone(),
        text: "increment".into(),
    };

    // 2. Produce and read (no ack) → PEL.
    let mut producer = StreamProducer::new(conn.clone());
    let msg_id = producer.enqueue(&stream, &msg).await.expect("enqueue");

    let mut c1 = StreamConsumer::new(conn.clone(), &stream, group, "c1")
        .await
        .expect("c1 create");
    let reply = c1
        .next_message(2000)
        .await
        .expect("read")
        .expect("got message");
    assert_eq!(reply.keys[0].ids[0].id, msg_id);
    // NO ack.

    tokio::time::sleep(Duration::from_secs(2)).await;

    // 3. Claim — the reaper should increment delivery_count.
    let mut c2 = StreamConsumer::new(conn.clone(), &stream, group, "c2")
        .await
        .expect("c2 create");
    let reaper_config = ReaperConfig {
        min_idle_ms: 1_000,
        max_delivery_count: 3,
        ..ReaperConfig::default()
    };
    c2.reclaim_stale(&reaper_config, &mut conn)
        .await
        .expect("reclaim");

    // 4. Assertions:

    // a) delivery_count should now be 2 (incremented by reaper).
    let count: Option<String> = cmd("HGET")
        .arg(&job_key)
        .arg("delivery_count")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        count.as_deref(),
        Some("2"),
        "delivery_count should be incremented to 2"
    );

    // b) Message should still be in the PEL (not acked, not dead-lettered).
    let pending = c2.pending_count().await.expect("pending count");
    assert_eq!(pending, 1, "message still in PEL after claim");

    cleanup(&mut conn, &[&stream, &job_key]).await;
}

// ---------------------------------------------------------------------------
// Test 4 — noop when the message was already acked
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_reaper_noop_when_acked() {
    let suffix = unique_suffix();
    let stream = format!("test:reaper:noop:{suffix}");
    let group = "grp_noop";
    let mut conn = get_conn().await;

    let job_id = uuid::Uuid::new_v4().to_string();
    let msg = TestMsg {
        job_id: job_id.clone(),
        text: "acked".into(),
    };

    // 1. Produce, read, ACK immediately.
    let mut producer = StreamProducer::new(conn.clone());
    let msg_id = producer.enqueue(&stream, &msg).await.expect("enqueue");

    let mut c1 = StreamConsumer::new(conn.clone(), &stream, group, "c1")
        .await
        .expect("c1 create");
    let reply = c1
        .next_message(2000)
        .await
        .expect("read")
        .expect("got message");
    assert_eq!(reply.keys[0].ids[0].id, msg_id);
    c1.ack_message(&msg_id).await.expect("ack");

    // 2. Verify PEL is empty.
    let pending = c1.pending_count().await.expect("pending count");
    assert_eq!(pending, 0, "PEL empty after ack");

    // 3. Claim — should find nothing to claim.
    let claim_reply = c1
        .claim_pending(Duration::from_secs(1))
        .await
        .expect("claim");
    assert_eq!(
        claim_reply.ids.len(),
        0,
        "no messages claimed when PEL is empty"
    );

    // 4. Dead-letter stream should be empty.
    let dl_len: usize = cmd("XLEN")
        .arg("q:dead-letter")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        dl_len, 0,
        "dead-letter stream empty when all messages are acked"
    );

    let job_key = format!("job:{job_id}");
    cleanup(&mut conn, &[&stream, &job_key]).await;
}
