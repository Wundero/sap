//! Durable model version promotion and rollback history.

use sqlx::Row;

use crate::{Store, StoreError};

/// One stored model version manifest and its lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelVersionRecord {
    /// Model identifier.
    pub model_id: String,
    /// Immutable model version.
    pub version: String,
    /// SHA-256 checksum of the weight object.
    pub checksum: String,
    /// Exact manifest TOML published for this version.
    pub manifest_toml: String,
    /// Whether this version is active for new sessions.
    pub active: bool,
    /// When this version was last activated.
    pub activated_at: String,
    /// When this version was retired, if it is not the first activation.
    pub retired_at: Option<String>,
}

/// Result of promoting or rolling back one model version.
#[derive(Debug, Clone)]
pub struct ModelPromotion {
    /// Newly active version.
    pub active: ModelVersionRecord,
    /// Version retired by this change, when one was active before.
    pub retired: Option<ModelVersionRecord>,
}

impl Store {
    /// Publishes a model version and makes it active for new sessions.
    ///
    /// The previous active version is retired rather than deleted so rollback
    /// and audit retention keep its manifest and loadable history.
    pub async fn activate_model_version(
        &self,
        model_id: &str,
        version: &str,
        checksum: &str,
        manifest_toml: &str,
    ) -> Result<ModelPromotion, StoreError> {
        self.activate_model_version_then(model_id, version, checksum, manifest_toml, |_| Ok(()))
            .await
    }

    /// Publishes a model version and runs `publish` before committing the transaction.
    ///
    /// Any error from `publish` rolls the lifecycle change back so the database
    /// never records an active version whose manifest file was not published.
    pub async fn activate_model_version_then<F>(
        &self,
        model_id: &str,
        version: &str,
        checksum: &str,
        manifest_toml: &str,
        publish: F,
    ) -> Result<ModelPromotion, StoreError>
    where
        F: FnOnce(&ModelPromotion) -> Result<(), StoreError>,
    {
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query(
            "SELECT checksum, manifest_toml, active FROM model_versions \
             WHERE model_id = $1 AND version = $2 FOR UPDATE",
        )
        .bind(model_id)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = &existing {
            let existing_checksum: String = row.try_get("checksum")?;
            if existing_checksum != checksum {
                return Err(StoreError::Conflict(format!(
                    "model '{model_id}' version '{version}' is immutable and already exists with checksum {existing_checksum}"
                )));
            }
            let existing_manifest: String = row.try_get("manifest_toml")?;
            if existing_manifest != manifest_toml {
                return Err(StoreError::Conflict(format!(
                    "model '{model_id}' version '{version}' is immutable and already exists with different manifest content"
                )));
            }
        }
        let previous = sqlx::query(
            "SELECT model_id, version, checksum, manifest_toml, active, \
                    to_char(activated_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS activated_at, \
                    CASE WHEN retired_at IS NULL THEN NULL ELSE \
                        to_char(retired_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS retired_at \
             FROM model_versions \
             WHERE model_id = $1 AND active AND version <> $2 FOR UPDATE",
        )
        .bind(model_id)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE model_versions SET active = false, retired_at = now() \
             WHERE model_id = $1 AND active AND version <> $2",
        )
        .bind(model_id)
        .bind(version)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO model_versions \
                (model_id, version, checksum, manifest_toml, active, activated_at, retired_at) \
             VALUES ($1, $2, $3, $4, true, now(), NULL) \
             ON CONFLICT (model_id, version) DO UPDATE SET \
                active = true, \
                activated_at = now(), \
                retired_at = NULL",
        )
        .bind(model_id)
        .bind(version)
        .bind(checksum)
        .bind(manifest_toml)
        .execute(&mut *tx)
        .await?;
        let active = version_row(&mut tx, model_id, version).await?;
        let retired = match previous {
            Some(row) => Some(record_from_row(&row)?),
            None => None,
        };
        let promotion = ModelPromotion { active, retired };
        publish(&promotion)?;
        tx.commit().await?;
        Ok(promotion)
    }

    /// Rolls a model back to its most recently retired version.
    pub async fn rollback_model_version(
        &self,
        model_id: &str,
    ) -> Result<ModelPromotion, StoreError> {
        self.rollback_model_version_then(model_id, |_| Ok(())).await
    }

    /// Rolls a model back and runs `publish` before committing the transaction.
    ///
    /// Any error from `publish` rolls the lifecycle change back so the database
    /// never records an active version whose manifest file was not published.
    pub async fn rollback_model_version_then<F>(
        &self,
        model_id: &str,
        publish: F,
    ) -> Result<ModelPromotion, StoreError>
    where
        F: FnOnce(&ModelPromotion) -> Result<(), StoreError>,
    {
        let mut tx = self.pool.begin().await?;
        let current = sqlx::query(
            "SELECT model_id, version, checksum, manifest_toml, active, \
                    to_char(activated_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS activated_at, \
                    CASE WHEN retired_at IS NULL THEN NULL ELSE \
                        to_char(retired_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS retired_at \
             FROM model_versions \
             WHERE model_id = $1 AND active FOR UPDATE",
        )
        .bind(model_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("model '{model_id}' has no active version")))?;
        let current = record_from_row(&current)?;
        let target = sqlx::query(
            "SELECT model_id, version, checksum, manifest_toml, active, \
                    to_char(activated_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS activated_at, \
                    CASE WHEN retired_at IS NULL THEN NULL ELSE \
                        to_char(retired_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS retired_at \
             FROM model_versions \
             WHERE model_id = $1 AND NOT active \
             ORDER BY retired_at DESC NULLS LAST, activated_at DESC \
             LIMIT 1 FOR UPDATE",
        )
        .bind(model_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            StoreError::Conflict(format!(
                "model '{model_id}' has no retired version to roll back to"
            ))
        })?;
        let target_version: String = target.try_get("version")?;
        sqlx::query(
            "UPDATE model_versions SET active = false, retired_at = now() \
             WHERE model_id = $1 AND active",
        )
        .bind(model_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE model_versions SET active = true, activated_at = now(), retired_at = NULL \
             WHERE model_id = $1 AND version = $2",
        )
        .bind(model_id)
        .bind(&target_version)
        .execute(&mut *tx)
        .await?;
        let active = version_row(&mut tx, model_id, &target_version).await?;
        let promotion = ModelPromotion {
            active,
            retired: Some(current),
        };
        publish(&promotion)?;
        tx.commit().await?;
        Ok(promotion)
    }

    /// Lists stored versions in deterministic model/activation order.
    pub async fn list_model_versions(
        &self,
        model_id: Option<&str>,
    ) -> Result<Vec<ModelVersionRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT model_id, version, checksum, manifest_toml, active, \
                    to_char(activated_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS activated_at, \
                    CASE WHEN retired_at IS NULL THEN NULL ELSE \
                        to_char(retired_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS retired_at \
             FROM model_versions \
             WHERE ($1::text IS NULL OR model_id = $1) \
             ORDER BY model_id, activated_at DESC, version",
        )
        .bind(model_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(record_from_row).collect()
    }
}

async fn version_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    model_id: &str,
    version: &str,
) -> Result<ModelVersionRecord, StoreError> {
    let row = sqlx::query(
        "SELECT model_id, version, checksum, manifest_toml, active, \
                to_char(activated_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS activated_at, \
                CASE WHEN retired_at IS NULL THEN NULL ELSE \
                    to_char(retired_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END AS retired_at \
         FROM model_versions WHERE model_id = $1 AND version = $2",
    )
    .bind(model_id)
    .bind(version)
    .fetch_one(&mut **tx)
    .await?;
    record_from_row(&row)
}

fn record_from_row(row: &sqlx::postgres::PgRow) -> Result<ModelVersionRecord, StoreError> {
    Ok(ModelVersionRecord {
        model_id: row.try_get("model_id")?,
        version: row.try_get("version")?,
        checksum: row.try_get("checksum")?,
        manifest_toml: row.try_get("manifest_toml")?,
        active: row.try_get("active")?,
        activated_at: row.try_get("activated_at")?,
        retired_at: row.try_get("retired_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_toml(id: &str, version: &str, checksum: &str) -> String {
        format!(
            r#"
schema = 1
id = "{id}"
version = "{version}"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/{id}/{version}/model.bin"
sha256 = "{checksum}"
"#
        )
    }

    #[tokio::test]
    async fn promote_and_rollback_keep_retired_versions() {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let model_id = format!("lifecycle-{}", uuid::Uuid::new_v4().simple());
        let first_checksum = "a".repeat(64);
        let second_checksum = "b".repeat(64);
        let first_toml = manifest_toml(&model_id, "1.0.0", &first_checksum);
        let second_toml = manifest_toml(&model_id, "1.1.0", &second_checksum);

        let promoted = store
            .activate_model_version(&model_id, "1.0.0", &first_checksum, &first_toml)
            .await
            .unwrap();
        assert_eq!(promoted.active.version, "1.0.0");
        assert!(promoted.retired.is_none());

        let upgraded = store
            .activate_model_version(&model_id, "1.1.0", &second_checksum, &second_toml)
            .await
            .unwrap();
        assert_eq!(upgraded.active.version, "1.1.0");
        assert_eq!(upgraded.retired.unwrap().version, "1.0.0");
        let versions = store.list_model_versions(Some(&model_id)).await.unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions.iter().filter(|version| version.active).count(), 1);

        let rolled_back = store.rollback_model_version(&model_id).await.unwrap();
        assert_eq!(rolled_back.active.version, "1.0.0");
        assert_eq!(rolled_back.retired.unwrap().version, "1.1.0");
        assert_eq!(rolled_back.active.manifest_toml, first_toml);

        // The same version cannot be republished with a different checksum.
        let error = store
            .activate_model_version(&model_id, "1.1.0", &"c".repeat(64), &second_toml)
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::Conflict(_)));

        // Nor with the same checksum but modified manifest content.
        let changed_toml = second_toml.replace("Apache-2.0", "MIT");
        assert_ne!(changed_toml, second_toml);
        let error = store
            .activate_model_version(&model_id, "1.1.0", &second_checksum, &changed_toml)
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::Conflict(_)));
        let versions = store.list_model_versions(Some(&model_id)).await.unwrap();
        let second = versions
            .iter()
            .find(|version| version.version == "1.1.0")
            .unwrap();
        assert_eq!(second.manifest_toml, second_toml);
    }
}
