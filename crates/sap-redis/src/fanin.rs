//! Exactly-once multi-stage fan-in gate backed by Redis HSETNX.

use redis::aio::ConnectionManager;
use redis::{RedisResult, cmd};
use sap_core::types::JobId;
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_queue::messages::AlignMergeMessage;

/// A fan-in gate that triggers a downstream stream exactly once when all
/// required upstream stages report completion for a job.
///
/// Idempotency is guaranteed by `HSETNX`: the first completion for a stage
/// sets the field to `"1"` and returns `1`; duplicate completions return `0`
/// and are ignored. The downstream `XADD` fires only on the stage completion
/// that makes all required stages done for the first time.
pub struct FanInGate {
    conn: ConnectionManager,
}

impl FanInGate {
    /// Create a gate backed by the given connection manager.
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    /// Mark `stage` as done for `job_id`. If all `required_stages` are now done
    /// and this is the first time the final stage completed, enqueue an
    /// [`AlignMergeMessage`] onto `downstream_key`.
    ///
    /// Returns `true` when the downstream enqueue was triggered by this call.
    pub async fn check_and_enqueue(
        &mut self,
        job_id: &str,
        stage: &str,
        usage_context: &UsageContext,
        usage: &UsageAccumulator,
        required_stages: &[&str],
        downstream_key: &str,
    ) -> RedisResult<bool> {
        let job_key = format!("job:{job_id}");
        let stage_field = format!("{stage}_done");

        // HSETNX: 1 if field was newly set, 0 if it already existed.
        let set: u32 = cmd("HSETNX")
            .arg(&job_key)
            .arg(&stage_field)
            .arg("1")
            .query_async(&mut self.conn)
            .await?;

        // Persist this stage's usage on first completion only. A redelivery
        // re-parses the original message (pre-stage usage) and must not clobber
        // the real per-stage accumulator already stored here.
        if set == 1 {
            let usage_field = format!("usage:{stage}");
            let usage_json = serde_json::to_string(usage).expect("serialize UsageAccumulator");
            cmd("HSET")
                .arg(&job_key)
                .arg(&usage_field)
                .arg(&usage_json)
                .query_async::<_, ()>(&mut self.conn)
                .await?;
        }

        let fields: Vec<String> = required_stages
            .iter()
            .map(|s| format!("{s}_done"))
            .collect();

        let results: Vec<Option<String>> = cmd("HMGET")
            .arg(&job_key)
            .arg(&fields)
            .query_async(&mut self.conn)
            .await?;

        let all_done = results.iter().all(|v| v.as_deref() == Some("1"));

        if all_done && set == 1 {
            // Merge every required stage's usage accumulator into one record.
            let usage_fields: Vec<String> = required_stages
                .iter()
                .map(|s| format!("usage:{s}"))
                .collect();
            let usage_results: Vec<Option<String>> = cmd("HMGET")
                .arg(&job_key)
                .arg(&usage_fields)
                .query_async(&mut self.conn)
                .await?;

            let mut merged = UsageAccumulator::default();
            for json in usage_results.into_iter().flatten() {
                if let Ok(acc) = serde_json::from_str::<UsageAccumulator>(&json) {
                    merged.merge(&acc);
                }
            }

            let parsed = uuid::Uuid::parse_str(job_id)
                .map(JobId::from)
                .unwrap_or_else(|_| JobId::new());
            let msg = AlignMergeMessage {
                job_id: parsed,
                usage_context: usage_context.clone(),
                usage: merged,
            };
            let data = serde_json::to_string(&msg).expect("serialize AlignMergeMessage");
            cmd("XADD")
                .arg(downstream_key)
                .arg("MAXLEN")
                .arg("~")
                .arg("10000")
                .arg("*")
                .arg("data")
                .arg(data)
                .query_async::<_, String>(&mut self.conn)
                .await?;
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::cmd;

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
        for k in keys {
            let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
        }
    }

    #[tokio::test]
    async fn first_stage_no_trigger() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let downstream = "test:fanin:first_no_trigger";
        let mut conn = get_test_conn().await;
        let mut gate = FanInGate::new(conn.clone());

        let triggered = gate
            .check_and_enqueue(
                &job_id,
                "preprocess",
                &UsageContext::default(),
                &UsageAccumulator::default(),
                &["preprocess", "diarize", "transcribe"],
                downstream,
            )
            .await
            .expect("call");
        assert!(!triggered, "first stage alone must not trigger");

        // No downstream entry yet.
        let len: usize = cmd("XLEN")
            .arg(downstream)
            .query_async(&mut conn)
            .await
            .expect("xlen");
        assert_eq!(len, 0, "downstream empty after first stage");

        cleanup(&mut conn, &[downstream, &format!("job:{job_id}")]).await;
    }

    #[tokio::test]
    async fn last_stage_triggers_once() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let downstream = "test:fanin:last_triggers";
        let mut conn = get_test_conn().await;
        let mut gate = FanInGate::new(conn.clone());
        let stages = ["preprocess", "diarize", "transcribe"];

        let r1 = gate
            .check_and_enqueue(
                &job_id,
                "preprocess",
                &UsageContext::default(),
                &UsageAccumulator::default(),
                &stages,
                downstream,
            )
            .await
            .unwrap();
        assert!(!r1);
        let r2 = gate
            .check_and_enqueue(
                &job_id,
                "diarize",
                &UsageContext::default(),
                &UsageAccumulator::default(),
                &stages,
                downstream,
            )
            .await
            .unwrap();
        assert!(!r2);
        let r3 = gate
            .check_and_enqueue(
                &job_id,
                "transcribe",
                &UsageContext::default(),
                &UsageAccumulator::default(),
                &stages,
                downstream,
            )
            .await
            .unwrap();
        assert!(r3, "last stage triggers downstream");

        let len: usize = cmd("XLEN")
            .arg(downstream)
            .query_async(&mut conn)
            .await
            .unwrap();
        assert_eq!(len, 1, "exactly one downstream entry");

        cleanup(&mut conn, &[downstream, &format!("job:{job_id}")]).await;
    }

    #[tokio::test]
    async fn duplicate_stage_ignored() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let downstream = "test:fanin:dup_ignored";
        let mut conn = get_test_conn().await;
        let mut gate = FanInGate::new(conn.clone());
        let stages = ["preprocess", "diarize", "transcribe"];

        // Complete all three stages.
        gate.check_and_enqueue(
            &job_id,
            "preprocess",
            &UsageContext::default(),
            &UsageAccumulator::default(),
            &stages,
            downstream,
        )
        .await
        .unwrap();
        gate.check_and_enqueue(
            &job_id,
            "diarize",
            &UsageContext::default(),
            &UsageAccumulator::default(),
            &stages,
            downstream,
        )
        .await
        .unwrap();
        let r = gate
            .check_and_enqueue(
                &job_id,
                "transcribe",
                &UsageContext::default(),
                &UsageAccumulator::default(),
                &stages,
                downstream,
            )
            .await
            .unwrap();
        assert!(r, "first completion of last stage triggers");

        // Duplicate the last stage — must NOT trigger again.
        let dup = gate
            .check_and_enqueue(
                &job_id,
                "transcribe",
                &UsageContext::default(),
                &UsageAccumulator::default(),
                &stages,
                downstream,
            )
            .await
            .unwrap();
        assert!(!dup, "duplicate stage completion is a no-op");

        let len: usize = cmd("XLEN")
            .arg(downstream)
            .query_async(&mut conn)
            .await
            .unwrap();
        assert_eq!(len, 1, "still exactly one downstream entry");

        cleanup(&mut conn, &[downstream, &format!("job:{job_id}")]).await;
    }
}
