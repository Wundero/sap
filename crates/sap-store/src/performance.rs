//! Durable telemetry minute summaries and queue snapshots.

use sap_telemetry::{MinuteSummary, Telemetry};
use sqlx::Row as _;

use crate::{Store, StoreError};

/// Current pending and leased work counts for one queue and work kind.
#[derive(Debug, Clone)]
pub struct QueueDepth {
    /// Queue partition.
    pub queue: String,
    /// Work kind name.
    pub work_kind: String,
    /// Number of pending work items.
    pub pending: i64,
    /// Number of leased work items.
    pub leased: i64,
    /// Age in seconds of the oldest pending item, when any.
    pub oldest_pending_age_seconds: Option<f64>,
}

impl Store {
    /// Upserts replica-local minute summaries.
    ///
    /// Rows are idempotent replacements keyed by replica, minute, metric and
    /// labels. Later queries combine replicas by summing counts, sums and buckets.
    pub async fn upsert_performance_summaries(
        &self,
        rows: &[MinuteSummary],
    ) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for row in rows {
            let labels = serde_json::to_value(&row.labels).map_err(|error| {
                StoreError::InvalidData(format!("invalid performance labels: {error}"))
            })?;
            let count = i64::try_from(row.count).unwrap_or(i64::MAX);
            let buckets: Vec<i64> = row
                .bucket_counts
                .iter()
                .map(|value| i64::try_from(*value).unwrap_or(i64::MAX))
                .collect();
            sqlx::query(
                "INSERT INTO performance_minute_summaries \
                 (minute, replica_id, service_name, service_role, metric, unit, kind, \
                  labels, labels_key, count, sum, min, max, bucket_bounds, bucket_counts) \
                 VALUES (to_timestamp($1::bigint * 60), $2, $3, $4, $5, $6, $7, $8, $9, \
                         $10, $11, $12, $13, $14, $15) \
                 ON CONFLICT (replica_id, minute, metric, labels_key) DO UPDATE SET \
                   service_name = EXCLUDED.service_name, \
                   service_role = EXCLUDED.service_role, \
                   unit = EXCLUDED.unit, \
                   kind = EXCLUDED.kind, \
                   labels = EXCLUDED.labels, \
                   count = EXCLUDED.count, \
                   sum = EXCLUDED.sum, \
                   min = EXCLUDED.min, \
                   max = EXCLUDED.max, \
                   bucket_bounds = EXCLUDED.bucket_bounds, \
                   bucket_counts = EXCLUDED.bucket_counts, \
                   updated_at = now()",
            )
            .bind(row.minute)
            .bind(&row.replica_id)
            .bind(&row.service_name)
            .bind(&row.service_role)
            .bind(&row.metric)
            .bind(&row.unit)
            .bind(row.kind.as_str())
            .bind(&labels)
            .bind(&row.labels_key)
            .bind(count)
            .bind(row.sum)
            .bind(row.min)
            .bind(row.max)
            .bind(&row.bucket_bounds)
            .bind(&buckets)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Returns current queue depths and oldest pending age grouped by queue and kind.
    pub async fn queue_depths(&self) -> Result<Vec<QueueDepth>, StoreError> {
        let rows = sqlx::query(
            "SELECT queue, kind, \
                    count(*) FILTER (WHERE status = 'pending') AS pending, \
                    count(*) FILTER (WHERE status = 'leased') AS leased, \
                    MAX(GREATEST(EXTRACT(EPOCH FROM (now() - created_at)), 0)::double precision) \
                        FILTER (WHERE status = 'pending') AS oldest_age \
             FROM work_items \
             WHERE status IN ('pending', 'leased') \
             GROUP BY queue, kind \
             ORDER BY queue, kind",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(QueueDepth {
                    queue: row.try_get("queue")?,
                    work_kind: row.try_get("kind")?,
                    pending: row.try_get("pending")?,
                    leased: row.try_get("leased")?,
                    oldest_pending_age_seconds: row.try_get("oldest_age")?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()
    }
}

/// Records queue gauges for one snapshot into telemetry.
pub fn record_queue_depths(telemetry: &Telemetry, depths: &[QueueDepth]) {
    for depth in depths {
        let pending = depth.pending.max(0) as f64;
        let leased = depth.leased.max(0) as f64;
        for (state, value) in [("pending", pending), ("leased", leased)] {
            telemetry.record_gauge(
                sap_telemetry::spec::SAP_JOBS_QUEUE_DEPTH,
                &[
                    ("queue", depth.queue.as_str()),
                    ("work_kind", depth.work_kind.as_str()),
                    ("state", state),
                ],
                value,
            );
        }
        if let Some(age) = depth.oldest_pending_age_seconds {
            telemetry.record_gauge(
                sap_telemetry::spec::SAP_JOBS_QUEUE_OLDEST_AGE,
                &[
                    ("queue", depth.queue.as_str()),
                    ("work_kind", depth.work_kind.as_str()),
                ],
                age,
            );
        }
    }
}
