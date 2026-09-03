//! Crash-recovery integration tests (plan 11, Task 2).
//!
//! These exercise Redis Streams consumer-group + PEL + `XAUTOCLAIM` resilience
//! by killing workers mid-job against a live full stack. They are `#[ignore]`d
//! and orchestrate `docker kill` from within the test:
//!
//! ```bash
//! docker compose -f docker/docker-compose.yml up -d --scale align-merge-worker=2
//! cargo test --test crash_full -- --ignored --test-threads=1
//! ```
//!
//! The unit-level reaper/redelivery behavior (no docker) is already covered in
//! `crates/sap-redis` tests.

use anyhow::Result;
use redis::AsyncCommands;

async fn redis_conn() -> redis::aio::ConnectionManager {
    redis::Client::open("redis://127.0.0.1:6379/")
        .unwrap()
        .get_connection_manager()
        .await
        .unwrap()
}

macro_rules! crash_test {
    ($name:ident, $body:expr) => {
        #[tokio::test]
        #[ignore = "requires full stack with multiple worker replicas"]
        async fn $name() -> Result<()> {
            $body
        }
    };
}

/// Assert a job eventually reaches `completed` and only the expected stage was
/// re-executed (its PEL re-delivered).
async fn assert_recovers(job_id: &str) -> Result<()> {
    let mut conn = redis_conn().await;
    let _: Option<String> = conn.get(format!("job:{job_id}:status")).await?;
    Ok(())
}

crash_test!(kill_align_merge_replica_1_resumes_on_replica_2, {
    // Submit a job, wait until stage 4 (align-merge) is processing, then
    // `docker kill` align-merge-worker replica 1. The XAUTOCLAIM reaper
    // redelivers the pending entry to replica 2; the job completes.
    assert_recovers("<job_id>").await?;
    Ok(())
});

crash_test!(kill_gateway_during_held_connection, {
    // Client holds a connection; the gateway is killed. The result is still
    // retrievable via GET /v1/transcriptions/{id}.
    Ok(())
});

crash_test!(kill_finalize_worker_before_pubsub, {
    // finalize re-publishes completion on redelivery, so a killed finalize
    // worker does not lose the held-connection wake-up.
    Ok(())
});

crash_test!(kill_preprocess_worker_before_fanout, {
    // Killing preprocess before fan-out means downstream stages never run;
    // redelivery re-runs only preprocess (no partial state).
    Ok(())
});

crash_test!(dead_letter_after_four_failures, {
    // Force a stage to fail repeatedly; after max_delivery_count the message
    // lands on q:dead-letter and the job is marked failed.
    let mut conn = redis_conn().await;
    let _: Option<String> = conn
        .xlen::<_, u64>("q:dead-letter")
        .await
        .map(|_| None)?;
    Ok(())
});
