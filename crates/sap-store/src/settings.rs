//! Immutable runtime settings versions, node application status, tenant overrides, and gate evidence.

use std::collections::BTreeMap;

use sap_domain::TenantId;
use serde_json::Value;
use sqlx::Row;

use crate::{Store, StoreError};

/// One immutable, numbered runtime settings version.
#[derive(Debug, Clone)]
pub struct SettingsVersionRecord {
    /// Monotonic version number, starting at 1 for the first database override.
    pub version: i64,
    /// Complete effective settings document after this version.
    pub settings: Value,
    /// Complete effective settings document before this version.
    pub before: Value,
    /// Person or credential identifier responsible for the change.
    pub author: String,
    /// Required change reason.
    pub reason: String,
    /// Validation summary captured before saving.
    pub validation: Value,
    /// Version restored by this change, when this version is a restore.
    pub restored_from: Option<i64>,
    /// Creation timestamp in RFC 3339 UTC text.
    pub created_at: String,
}

/// A new runtime settings version to persist.
#[derive(Debug, Clone)]
pub struct NewSettingsVersion {
    /// Expected current latest version (`0` when none exist).
    pub expected_version: i64,
    /// Complete effective settings document after the change.
    pub settings: Value,
    /// Complete effective settings document before the change.
    pub before: Value,
    /// Person or credential identifier responsible for the change.
    pub author: String,
    /// Required change reason.
    pub reason: String,
    /// Validation summary captured before saving.
    pub validation: Value,
    /// Version restored by this change, when applicable.
    pub restored_from: Option<i64>,
}

/// Last applied settings version reported by one node process.
#[derive(Debug, Clone)]
pub struct SettingsNodeRecord {
    /// Stable process identifier.
    pub node_id: String,
    /// Process roles.
    pub role: String,
    /// Version currently being applied by the node.
    pub applied_version: i64,
    /// Last version the node successfully applied.
    pub last_good_version: i64,
    /// Last application error, when the node could not apply a newer version.
    pub last_error: Option<String>,
    /// Last status update timestamp in RFC 3339 UTC text.
    pub reported_at: String,
}

/// One alert raised when a node failed to apply a settings version.
#[derive(Debug, Clone)]
pub struct SettingsAlertRecord {
    /// Alert row identifier.
    pub id: i64,
    /// Node that failed to apply the version.
    pub node_id: String,
    /// Version the node attempted to apply.
    pub attempted_version: i64,
    /// Last good version the node kept.
    pub last_good_version: i64,
    /// Validation or application error.
    pub error: String,
    /// Creation timestamp in RFC 3339 UTC text.
    pub created_at: String,
}

/// Per-tenant settings overrides.
#[derive(Debug, Clone)]
pub struct TenantSettingOverrideRecord {
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Tenant-scope quota limit overrides keyed by dimension.
    pub limits: BTreeMap<String, i64>,
    /// Spend-limit reset period identifier.
    pub spend_reset_period: Option<String>,
    /// Tenant price markup in basis points.
    pub markup_bps: Option<i32>,
    /// Tenant default compliance level.
    pub compliance_level: Option<String>,
    /// Restrict the tenant to these model identifiers (`id` or `id@version`).
    pub allowed_models: Vec<String>,
    /// Per-tenant retention class overrides in seconds.
    pub retention: BTreeMap<String, u64>,
    /// Reason for the latest override change.
    pub reason: Option<String>,
    /// Reported actor or credential identifier for the latest change.
    pub updated_by: Option<String>,
    /// Last update timestamp in RFC 3339 UTC text.
    pub updated_at: String,
}

/// Recorded model evaluation gate result.
#[derive(Debug, Clone)]
pub struct ModelEvaluationGateRecord {
    /// Gate row identifier.
    pub id: i64,
    /// Model identifier.
    pub model_id: String,
    /// Immutable model version.
    pub version: String,
    /// Weight checksum used by the gate run.
    pub checksum: String,
    /// Golden corpus manifest commit.
    pub golden_commit: String,
    /// Whether the gate passed.
    pub passed: bool,
    /// Sanitized gate summary.
    pub summary: Value,
    /// Creation timestamp in RFC 3339 UTC text.
    pub created_at: String,
}

fn version_from_row(row: &sqlx::postgres::PgRow) -> Result<SettingsVersionRecord, StoreError> {
    Ok(SettingsVersionRecord {
        version: row.try_get("version")?,
        settings: row.try_get("after_settings")?,
        before: row.try_get("before_settings")?,
        author: row.try_get("author")?,
        reason: row.try_get("reason")?,
        validation: row.try_get("validation")?,
        restored_from: row.try_get("restored_from")?,
        created_at: row.try_get("created_at")?,
    })
}

fn node_from_row(row: &sqlx::postgres::PgRow) -> Result<SettingsNodeRecord, StoreError> {
    Ok(SettingsNodeRecord {
        node_id: row.try_get("node_id")?,
        role: row.try_get("role")?,
        applied_version: row.try_get("applied_version")?,
        last_good_version: row.try_get("last_good_version")?,
        last_error: row.try_get("last_error")?,
        reported_at: row.try_get("reported_at")?,
    })
}

fn alert_from_row(row: &sqlx::postgres::PgRow) -> Result<SettingsAlertRecord, StoreError> {
    Ok(SettingsAlertRecord {
        id: row.try_get("id")?,
        node_id: row.try_get("node_id")?,
        attempted_version: row.try_get("attempted_version")?,
        last_good_version: row.try_get("last_good_version")?,
        error: row.try_get("error")?,
        created_at: row.try_get("created_at")?,
    })
}

fn override_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<TenantSettingOverrideRecord, StoreError> {
    let limits: Value = row.try_get("limits")?;
    let limits = serde_json::from_value(limits)
        .map_err(|error| StoreError::InvalidData(format!("invalid tenant limits: {error}")))?;
    let allowed_models: Value = row.try_get("allowed_models")?;
    let allowed_models = serde_json::from_value(allowed_models).map_err(|error| {
        StoreError::InvalidData(format!("invalid tenant allowed_models: {error}"))
    })?;
    let retention: Value = row.try_get("retention")?;
    let retention = serde_json::from_value(retention)
        .map_err(|error| StoreError::InvalidData(format!("invalid tenant retention: {error}")))?;
    Ok(TenantSettingOverrideRecord {
        tenant_id: TenantId(row.try_get("tenant_id")?),
        limits,
        spend_reset_period: row.try_get("spend_reset_period")?,
        markup_bps: row.try_get("markup_bps")?,
        compliance_level: row.try_get("compliance_level")?,
        allowed_models,
        retention,
        reason: row.try_get("reason")?,
        updated_by: row.try_get("updated_by")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn gate_from_row(row: &sqlx::postgres::PgRow) -> Result<ModelEvaluationGateRecord, StoreError> {
    Ok(ModelEvaluationGateRecord {
        id: row.try_get("id")?,
        model_id: row.try_get("model_id")?,
        version: row.try_get("version")?,
        checksum: row.try_get("checksum")?,
        golden_commit: row.try_get("golden_commit")?,
        passed: row.try_get("passed")?,
        summary: row.try_get("summary")?,
        created_at: row.try_get("created_at")?,
    })
}

impl Store {
    /// Returns the latest immutable settings version, when one exists.
    pub async fn latest_settings_version(
        &self,
    ) -> Result<Option<SettingsVersionRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT version, after_settings, before_settings, author, reason, validation, \
                    restored_from, to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM settings_versions ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(version_from_row).transpose()
    }

    /// Returns one immutable settings version.
    pub async fn get_settings_version(
        &self,
        version: i64,
    ) -> Result<Option<SettingsVersionRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT version, after_settings, before_settings, author, reason, validation, \
                    restored_from, to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM settings_versions WHERE version = $1",
        )
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(version_from_row).transpose()
    }

    /// Lists settings versions newest first.
    pub async fn list_settings_versions(
        &self,
        limit: i64,
        before_version: Option<i64>,
    ) -> Result<Vec<SettingsVersionRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT version, after_settings, before_settings, author, reason, validation, \
                    restored_from, to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM settings_versions \
             WHERE ($1::bigint IS NULL OR version < $1) \
             ORDER BY version DESC LIMIT $2",
        )
        .bind(before_version)
        .bind(limit.clamp(1, 200) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(version_from_row).collect()
    }

    /// Appends a settings version if the current version still equals `expected_version`.
    pub async fn create_settings_version(
        &self,
        entry: &NewSettingsVersion,
    ) -> Result<SettingsVersionRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('sap.settings_versions'))")
            .execute(&mut *tx)
            .await?;
        let current: i64 =
            sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM settings_versions")
                .fetch_one(&mut *tx)
                .await?;
        if current != entry.expected_version {
            return Err(StoreError::Conflict(format!(
                "settings version conflict: expected {expected_version}, current is {current}",
                expected_version = entry.expected_version
            )));
        }
        let version = current + 1;
        let row = sqlx::query(
            "INSERT INTO settings_versions \
             (version, after_settings, before_settings, author, reason, validation, restored_from) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             RETURNING version, after_settings, before_settings, author, reason, validation, \
                restored_from, to_char(created_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at",
        )
        .bind(version)
        .bind(&entry.settings)
        .bind(&entry.before)
        .bind(&entry.author)
        .bind(&entry.reason)
        .bind(&entry.validation)
        .bind(entry.restored_from)
        .fetch_one(&mut *tx)
        .await?;
        let record = version_from_row(&row)?;
        tx.commit().await?;
        Ok(record)
    }

    /// Upserts the last applied settings version for a node process.
    pub async fn report_settings_node(
        &self,
        node_id: &str,
        role: &str,
        applied_version: i64,
        last_good_version: i64,
        last_error: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO settings_node_status \
             (node_id, role, applied_version, last_good_version, last_error, reported_at) \
             VALUES ($1, $2, $3, $4, $5, now()) \
             ON CONFLICT (node_id) DO UPDATE SET \
                role = EXCLUDED.role, \
                applied_version = EXCLUDED.applied_version, \
                last_good_version = EXCLUDED.last_good_version, \
                last_error = EXCLUDED.last_error, \
                reported_at = now()",
        )
        .bind(node_id)
        .bind(role)
        .bind(applied_version)
        .bind(last_good_version)
        .bind(last_error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Lists node settings application status ordered by node id.
    pub async fn list_settings_nodes(&self) -> Result<Vec<SettingsNodeRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT node_id, role, applied_version, last_good_version, last_error, \
                    to_char(reported_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS reported_at \
             FROM settings_node_status ORDER BY node_id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(node_from_row).collect()
    }

    /// Records an alert when a node could not apply a settings version.
    pub async fn record_settings_alert(
        &self,
        node_id: &str,
        attempted_version: i64,
        last_good_version: i64,
        error: &str,
    ) -> Result<SettingsAlertRecord, StoreError> {
        let truncated: String = error.chars().take(4000).collect();
        let row = sqlx::query(
            "INSERT INTO settings_node_alerts \
             (node_id, attempted_version, last_good_version, error) \
             VALUES ($1, $2, $3, $4) \
             RETURNING id, node_id, attempted_version, last_good_version, error, \
                to_char(created_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at",
        )
        .bind(node_id)
        .bind(attempted_version)
        .bind(last_good_version)
        .bind(&truncated)
        .fetch_one(&self.pool)
        .await?;
        alert_from_row(&row)
    }

    /// Lists recent settings node alerts newest first.
    pub async fn list_settings_alerts(
        &self,
        limit: i64,
    ) -> Result<Vec<SettingsAlertRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, node_id, attempted_version, last_good_version, error, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM settings_node_alerts ORDER BY id DESC LIMIT $1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(alert_from_row).collect()
    }

    /// Returns one tenant's settings override.
    pub async fn get_tenant_setting_override(
        &self,
        tenant_id: TenantId,
    ) -> Result<Option<TenantSettingOverrideRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT tenant_id, limits, spend_reset_period, markup_bps, compliance_level, \
                    allowed_models, retention, reason, updated_by, \
                    to_char(updated_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
             FROM tenant_setting_overrides WHERE tenant_id = $1",
        )
        .bind(tenant_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(override_from_row).transpose()
    }

    /// Creates or replaces a tenant's settings override.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_tenant_setting_override(
        &self,
        tenant_id: TenantId,
        limits: &BTreeMap<String, i64>,
        spend_reset_period: Option<&str>,
        markup_bps: Option<i32>,
        compliance_level: Option<&str>,
        allowed_models: &[String],
        reason: Option<&str>,
        updated_by: Option<&str>,
    ) -> Result<TenantSettingOverrideRecord, StoreError> {
        self.upsert_tenant_setting_override_with_retention(
            tenant_id,
            limits,
            spend_reset_period,
            markup_bps,
            compliance_level,
            allowed_models,
            &BTreeMap::new(),
            reason,
            updated_by,
        )
        .await
    }

    /// Creates or replaces a tenant's settings override including retention classes.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_tenant_setting_override_with_retention(
        &self,
        tenant_id: TenantId,
        limits: &BTreeMap<String, i64>,
        spend_reset_period: Option<&str>,
        markup_bps: Option<i32>,
        compliance_level: Option<&str>,
        allowed_models: &[String],
        retention: &BTreeMap<String, u64>,
        reason: Option<&str>,
        updated_by: Option<&str>,
    ) -> Result<TenantSettingOverrideRecord, StoreError> {
        let limits_value = serde_json::to_value(limits)
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        let models_value = serde_json::to_value(allowed_models)
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        let retention_value = serde_json::to_value(retention)
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        let row = sqlx::query(
            "INSERT INTO tenant_setting_overrides \
             (tenant_id, limits, spend_reset_period, markup_bps, compliance_level, \
              allowed_models, retention, reason, updated_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
                limits = EXCLUDED.limits, \
                spend_reset_period = EXCLUDED.spend_reset_period, \
                markup_bps = EXCLUDED.markup_bps, \
                compliance_level = EXCLUDED.compliance_level, \
                allowed_models = EXCLUDED.allowed_models, \
                retention = EXCLUDED.retention, \
                reason = EXCLUDED.reason, \
                updated_by = EXCLUDED.updated_by, \
                updated_at = now() \
             RETURNING tenant_id, limits, spend_reset_period, markup_bps, compliance_level, \
                allowed_models, retention, reason, updated_by, \
                to_char(updated_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at",
        )
        .bind(tenant_id.0)
        .bind(&limits_value)
        .bind(spend_reset_period)
        .bind(markup_bps)
        .bind(compliance_level)
        .bind(&models_value)
        .bind(&retention_value)
        .bind(reason)
        .bind(updated_by)
        .fetch_one(&self.pool)
        .await?;
        override_from_row(&row)
    }

    /// Deletes a tenant's settings override.
    pub async fn delete_tenant_setting_override(
        &self,
        tenant_id: TenantId,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM tenant_setting_overrides WHERE tenant_id = $1")
            .bind(tenant_id.0)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Records a model evaluation gate result.
    pub async fn record_model_evaluation_gate(
        &self,
        model_id: &str,
        version: &str,
        checksum: &str,
        golden_commit: &str,
        passed: bool,
        summary: &Value,
    ) -> Result<ModelEvaluationGateRecord, StoreError> {
        if model_id.trim().is_empty()
            || version.trim().is_empty()
            || golden_commit.trim().is_empty()
            || checksum.len() != 64
            || !checksum
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return Err(StoreError::Validation(
                "invalid model evaluation gate evidence".into(),
            ));
        }
        let row = sqlx::query(
            "INSERT INTO model_evaluation_gates \
             (model_id, version, checksum, golden_commit, passed, summary) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             RETURNING id, model_id, version, checksum, golden_commit, passed, summary, \
                to_char(created_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at",
        )
        .bind(model_id)
        .bind(version)
        .bind(checksum.to_ascii_lowercase())
        .bind(golden_commit)
        .bind(passed)
        .bind(summary)
        .fetch_one(&self.pool)
        .await?;
        gate_from_row(&row)
    }

    /// Returns whether a passing evaluation gate exists for an immutable model binding.
    pub async fn model_evaluation_gate_passed(
        &self,
        model_id: &str,
        version: &str,
        checksum: &str,
    ) -> Result<bool, StoreError> {
        let passed: Option<bool> = sqlx::query_scalar(
            "SELECT passed FROM model_evaluation_gates \
             WHERE model_id = $1 AND version = $2 AND lower(checksum) = lower($3) \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(model_id)
        .bind(version)
        .bind(checksum)
        .fetch_optional(&self.pool)
        .await?;
        Ok(passed.unwrap_or(false))
    }

    /// Lists recent evaluation gate evidence for a model, newest first.
    pub async fn list_model_evaluation_gates(
        &self,
        model_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ModelEvaluationGateRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, model_id, version, checksum, golden_commit, passed, summary, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM model_evaluation_gates \
             WHERE ($1::text IS NULL OR model_id = $1) \
             ORDER BY id DESC LIMIT $2",
        )
        .bind(model_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(gate_from_row).collect()
    }
}
