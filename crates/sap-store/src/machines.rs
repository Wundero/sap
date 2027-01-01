//! Machine heartbeats, hardware inventory and hourly uptime reconciliation.

use serde::{Deserialize, Serialize};
use sqlx::Row as _;

use crate::{Store, StoreError};

/// One durable machine heartbeat payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineHeartbeatRecord {
    /// Stable machine identifier shared by all services on the host.
    pub machine_id: String,
    /// Reporting service name.
    pub service_name: String,
    /// Reporting service role.
    pub service_role: String,
    /// Hostname.
    pub hostname: String,
    /// Instance type label.
    pub instance_type: String,
    /// Hardware JSON snapshot (CPU, RAM, GPU devices).
    pub hardware: serde_json::Value,
    /// Host uptime in seconds.
    pub uptime_seconds: f64,
    /// Fraction of a shared GPU claimed by this service.
    pub gpu_device_share: f64,
    /// Optional RFC 3339 observation timestamp.
    pub observed_at: Option<String>,
}

/// Reconciled machine uptime for one clock hour.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MachineHourReconciliation {
    /// Machine identifier.
    pub machine_id: String,
    /// RFC 3339 hour bucket start in UTC.
    pub hour_start: String,
    /// Machine uptime observed in the hour.
    pub uptime_seconds: f64,
    /// Attributed machine occupancy seconds clamped to uptime.
    pub attributed_seconds: f64,
    /// Idle seconds such that attributed plus idle equals uptime.
    pub idle_seconds: f64,
}

impl Store {
    /// Appends one machine heartbeat.
    pub async fn record_machine_heartbeat(
        &self,
        heartbeat: &MachineHeartbeatRecord,
    ) -> Result<i64, StoreError> {
        validate_heartbeat(heartbeat)?;
        let materialized = sqlx::query(
            "INSERT INTO machine_heartbeats \
             (machine_id, observed_at, service_name, service_role, hostname, instance_type, \
              hardware, uptime_seconds, gpu_device_share) \
             VALUES ($1, COALESCE($2::timestamptz, now()), $3, $4, $5, $6, $7, $8, $9) \
             RETURNING id",
        )
        .bind(&heartbeat.machine_id)
        .bind(&heartbeat.observed_at)
        .bind(&heartbeat.service_name)
        .bind(&heartbeat.service_role)
        .bind(&heartbeat.hostname)
        .bind(&heartbeat.instance_type)
        .bind(&heartbeat.hardware)
        .bind(heartbeat.uptime_seconds)
        .bind(heartbeat.gpu_device_share)
        .fetch_one(&self.pool)
        .await?;
        materialized.try_get("id").map_err(Into::into)
    }

    /// Returns the latest heartbeat for each machine.
    pub async fn latest_machine_heartbeats(
        &self,
    ) -> Result<Vec<MachineHeartbeatRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT DISTINCT ON (machine_id) \
                    machine_id, service_name, service_role, hostname, instance_type, hardware, \
                    uptime_seconds, gpu_device_share, \
                    to_char(observed_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS observed_at \
             FROM machine_heartbeats \
             ORDER BY machine_id, observed_at DESC, id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(MachineHeartbeatRecord {
                    machine_id: row.try_get("machine_id")?,
                    service_name: row.try_get("service_name")?,
                    service_role: row.try_get("service_role")?,
                    hostname: row.try_get("hostname")?,
                    instance_type: row.try_get("instance_type")?,
                    hardware: row.try_get("hardware")?,
                    uptime_seconds: row.try_get("uptime_seconds")?,
                    gpu_device_share: row.try_get("gpu_device_share")?,
                    observed_at: row.try_get("observed_at")?,
                })
            })
            .collect()
    }

    /// Reconciles attributed plus idle time to uptime for a machine and clock hour.
    pub async fn reconcile_machine_hour(
        &self,
        machine_id: &str,
        hour_start: &str,
    ) -> Result<MachineHourReconciliation, StoreError> {
        if machine_id.trim().is_empty() {
            return Err(StoreError::Validation("machine_id is required".into()));
        }
        let row = sqlx::query(
            "WITH bounds AS ( \
                 SELECT $2::timestamptz AS start_at, \
                        $2::timestamptz + interval '1 hour' AS end_at \
             ), uptime AS ( \
                 SELECT GREATEST(0, \
                     COALESCE((SELECT MAX(uptime_seconds) FROM machine_heartbeats, bounds \
                               WHERE machine_id = $1 AND observed_at >= bounds.start_at \
                                 AND observed_at < bounds.end_at), 0) \
                     - COALESCE((SELECT MAX(uptime_seconds) FROM machine_heartbeats, bounds \
                                 WHERE machine_id = $1 AND observed_at < bounds.start_at), \
                                (SELECT MIN(uptime_seconds) FROM machine_heartbeats, bounds \
                                 WHERE machine_id = $1 AND observed_at >= bounds.start_at \
                                   AND observed_at < bounds.end_at), 0) \
                 ) AS seconds \
             ), attributed AS ( \
                 SELECT COALESCE(SUM(amount), 0)::double precision AS seconds \
                 FROM usage_records, bounds \
                 WHERE machine = $1 AND dimension = 'machine_seconds' \
                   AND occurred_at >= bounds.start_at AND occurred_at < bounds.end_at \
             ) \
             SELECT to_char(bounds.start_at AT TIME ZONE 'UTC', \
                            'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS hour_start, \
                    uptime.seconds AS uptime_seconds, \
                    LEAST(attributed.seconds, uptime.seconds) AS attributed_seconds, \
                    GREATEST(0, uptime.seconds - LEAST(attributed.seconds, uptime.seconds)) \
                        AS idle_seconds \
             FROM bounds, uptime, attributed",
        )
        .bind(machine_id)
        .bind(hour_start)
        .fetch_one(&self.pool)
        .await?;
        let reconciliation = MachineHourReconciliation {
            machine_id: machine_id.to_owned(),
            hour_start: row.try_get("hour_start")?,
            uptime_seconds: row.try_get("uptime_seconds")?,
            attributed_seconds: row.try_get("attributed_seconds")?,
            idle_seconds: row.try_get("idle_seconds")?,
        };
        sqlx::query(
            "INSERT INTO machine_hour_reconciliations \
             (machine_id, hour_start, uptime_seconds, attributed_seconds, idle_seconds) \
             VALUES ($1, $2::timestamptz, $3, $4, $5) \
             ON CONFLICT (machine_id, hour_start) DO UPDATE SET \
               uptime_seconds = EXCLUDED.uptime_seconds, \
               attributed_seconds = EXCLUDED.attributed_seconds, \
               idle_seconds = EXCLUDED.idle_seconds, \
               updated_at = now()",
        )
        .bind(&reconciliation.machine_id)
        .bind(&reconciliation.hour_start)
        .bind(reconciliation.uptime_seconds)
        .bind(reconciliation.attributed_seconds)
        .bind(reconciliation.idle_seconds)
        .execute(&self.pool)
        .await?;
        Ok(reconciliation)
    }

    /// Returns a stored reconciliation row, when present.
    pub async fn machine_hour_reconciliation(
        &self,
        machine_id: &str,
        hour_start: &str,
    ) -> Result<Option<MachineHourReconciliation>, StoreError> {
        let row = sqlx::query(
            "SELECT machine_id, \
                    to_char(hour_start AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
                        AS hour_start, \
                    uptime_seconds, attributed_seconds, idle_seconds \
             FROM machine_hour_reconciliations \
             WHERE machine_id = $1 AND hour_start = $2::timestamptz",
        )
        .bind(machine_id)
        .bind(hour_start)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(MachineHourReconciliation {
                machine_id: row.try_get("machine_id")?,
                hour_start: row.try_get("hour_start")?,
                uptime_seconds: row.try_get("uptime_seconds")?,
                attributed_seconds: row.try_get("attributed_seconds")?,
                idle_seconds: row.try_get("idle_seconds")?,
            })
        })
        .transpose()
    }
}

fn validate_heartbeat(heartbeat: &MachineHeartbeatRecord) -> Result<(), StoreError> {
    if heartbeat.machine_id.trim().is_empty() || heartbeat.machine_id.chars().count() > 256 {
        return Err(StoreError::Validation(
            "machine_id must contain 1 to 256 characters".into(),
        ));
    }
    if !heartbeat.uptime_seconds.is_finite() || heartbeat.uptime_seconds < 0.0 {
        return Err(StoreError::Validation(
            "machine uptime must be finite and non-negative".into(),
        ));
    }
    if !heartbeat.gpu_device_share.is_finite()
        || heartbeat.gpu_device_share <= 0.0
        || heartbeat.gpu_device_share > 1.0
    {
        return Err(StoreError::Validation(
            "gpu_device_share must be between 0 and 1".into(),
        ));
    }
    Ok(())
}
