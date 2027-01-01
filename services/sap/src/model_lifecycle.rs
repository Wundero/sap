//! Promotion and rollback of model manifest files with durable history.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sap_processing::ModelManifest;
use sap_store::{ModelPromotion, Store, StoreError};

/// Result of a model promotion or rollback applied to the manifest directory.
#[derive(Debug, Clone)]
pub struct LifecycleOutcome {
    /// Newly active and retired version records.
    pub promotion: ModelPromotion,
    /// Manifest file rewritten so the runtime reloads the active version.
    pub manifest_path: PathBuf,
}

/// Promotes a candidate manifest to active and rewrites the manifest directory.
///
/// The caller's candidate file is validated but not moved; the active manifest
/// path for the model is atomically replaced with the candidate contents.
pub async fn promote(
    store: &Store,
    candidate_path: &Path,
    manifest_dir: &Path,
) -> Result<LifecycleOutcome, String> {
    let manifest_toml = std::fs::read_to_string(candidate_path).map_err(|error| {
        format!(
            "read candidate manifest {}: {error}",
            candidate_path.display()
        )
    })?;
    let manifest = ModelManifest::load(candidate_path).map_err(|error| error.to_string())?;
    let checksum = manifest.binding().checksum;
    if !store
        .model_evaluation_gate_passed(&manifest.id, &manifest.version, &checksum)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err(format!(
            "model '{}' version '{}' has no passing evaluation gate; run `sap eval --record --manifest <candidate.toml>` first",
            manifest.id, manifest.version
        ));
    }
    let target = Mutex::new(None);
    let promotion = store
        .activate_model_version_then(
            &manifest.id,
            &manifest.version,
            &checksum,
            &manifest_toml,
            |_| {
                std::fs::create_dir_all(manifest_dir).map_err(|error| {
                    StoreError::Lifecycle(format!(
                        "create manifest directory {}: {error}",
                        manifest_dir.display()
                    ))
                })?;
                let path = active_manifest_path(manifest_dir, &manifest.id)
                    .map_err(StoreError::Lifecycle)?;
                write_atomic(&path, manifest_toml.as_bytes()).map_err(StoreError::Lifecycle)?;
                *target
                    .lock()
                    .map_err(|_| StoreError::Lifecycle("manifest target lock poisoned".into()))? =
                    Some(path);
                Ok(())
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    let manifest_path = target
        .into_inner()
        .map_err(|_| "manifest target lock poisoned".to_owned())?
        .ok_or_else(|| "manifest path was not recorded".to_owned())?;
    Ok(LifecycleOutcome {
        promotion,
        manifest_path,
    })
}

/// Promotes an inline manifest TOML to active and rewrites the active manifest file.
///
/// The manifest is parsed and validated before the transaction starts; callers that
/// enforce deployment licence/compliance policy do so before calling this helper.
pub async fn promote_manifest(
    store: &Store,
    manifest_toml: &str,
    manifest_dir: &Path,
) -> Result<LifecycleOutcome, String> {
    let manifest = ModelManifest::parse(manifest_toml).map_err(|error| error.to_string())?;
    let checksum = manifest.binding().checksum;
    if !store
        .model_evaluation_gate_passed(&manifest.id, &manifest.version, &checksum)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err(format!(
            "model '{}' version '{}' has no passing evaluation gate; run `sap eval --record --manifest <candidate.toml>` first",
            manifest.id, manifest.version
        ));
    }
    let target = Mutex::new(None);
    let promotion = store
        .activate_model_version_then(
            &manifest.id,
            &manifest.version,
            &checksum,
            manifest_toml,
            |_| {
                std::fs::create_dir_all(manifest_dir).map_err(|error| {
                    StoreError::Lifecycle(format!(
                        "create manifest directory {}: {error}",
                        manifest_dir.display()
                    ))
                })?;
                let path = active_manifest_path(manifest_dir, &manifest.id)
                    .map_err(StoreError::Lifecycle)?;
                write_atomic(&path, manifest_toml.as_bytes()).map_err(StoreError::Lifecycle)?;
                *target
                    .lock()
                    .map_err(|_| StoreError::Lifecycle("manifest target lock poisoned".into()))? =
                    Some(path);
                Ok(())
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    let manifest_path = target
        .into_inner()
        .map_err(|_| "manifest target lock poisoned".to_owned())?
        .ok_or_else(|| "manifest path was not recorded".to_owned())?;
    Ok(LifecycleOutcome {
        promotion,
        manifest_path,
    })
}

/// Rolls a model back to its most recently retired version and rewrites its manifest.
pub async fn rollback(
    store: &Store,
    model_id: &str,
    manifest_dir: &Path,
) -> Result<LifecycleOutcome, String> {
    let target = Mutex::new(None);
    let promotion = store
        .rollback_model_version_then(model_id, |promotion| {
            let path = active_manifest_path(manifest_dir, &promotion.active.model_id)
                .map_err(StoreError::Lifecycle)?;
            write_atomic(&path, promotion.active.manifest_toml.as_bytes())
                .map_err(StoreError::Lifecycle)?;
            *target
                .lock()
                .map_err(|_| StoreError::Lifecycle("manifest target lock poisoned".into()))? =
                Some(path);
            Ok(())
        })
        .await
        .map_err(|error| error.to_string())?;
    let manifest_path = target
        .into_inner()
        .map_err(|_| "manifest target lock poisoned".to_owned())?
        .ok_or_else(|| "manifest path was not recorded".to_owned())?;
    Ok(LifecycleOutcome {
        promotion,
        manifest_path,
    })
}

fn active_manifest_path(manifest_dir: &Path, model_id: &str) -> Result<PathBuf, String> {
    let entries = std::fs::read_dir(manifest_dir).map_err(|error| {
        format!(
            "read manifest directory {}: {error}",
            manifest_dir.display()
        )
    })?;
    let mut existing = None;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "toml") {
            continue;
        }
        let Ok(manifest) = ModelManifest::load(&path) else {
            continue;
        };
        if manifest.id == model_id {
            if existing.is_some() {
                return Err(format!(
                    "model '{model_id}' has more than one manifest file in {}",
                    manifest_dir.display()
                ));
            }
            existing = Some(path);
        }
    }
    if let Some(path) = existing {
        return Ok(path);
    }
    let fallback = manifest_dir.join(format!("{model_id}.toml"));
    if fallback.exists() {
        return Err(format!(
            "manifest file {} already exists for a different model",
            fallback.display()
        ));
    }
    Ok(fallback)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("invalid output path {path:?}"))?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(file_name);
    temporary_name.push(format!(".{}.tmp", std::process::id()));
    let temporary = path.with_file_name(temporary_name);
    std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.to_string());
    }
    Ok(())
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
    async fn promote_and_rollback_rewrite_active_manifest_file() {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let root = std::env::temp_dir().join(format!("sap-lifecycle-{}", uuid::Uuid::new_v4()));
        let manifest_dir = root.join("manifests");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        let model_id = format!("cli-lifecycle-{}", uuid::Uuid::new_v4().simple());
        let first_checksum = "a".repeat(64);
        let second_checksum = "b".repeat(64);
        let first_path = root.join("first.toml");
        let second_path = root.join("second.toml");
        let first = manifest_toml(&model_id, "1.0.0", &first_checksum);
        let second = manifest_toml(&model_id, "1.1.0", &second_checksum);
        std::fs::write(&first_path, &first).unwrap();
        std::fs::write(&second_path, &second).unwrap();
        for (version, checksum) in [("1.0.0", &first_checksum), ("1.1.0", &second_checksum)] {
            store
                .record_model_evaluation_gate(
                    &model_id,
                    version,
                    checksum,
                    "golden-test",
                    true,
                    &serde_json::json!({"passed": true}),
                )
                .await
                .unwrap();
        }

        let outcome = promote(&store, &first_path, &manifest_dir).await.unwrap();
        assert_eq!(outcome.promotion.active.version, "1.0.0");
        assert_eq!(
            outcome.manifest_path,
            manifest_dir.join(format!("{model_id}.toml"))
        );
        assert_eq!(
            std::fs::read_to_string(&outcome.manifest_path).unwrap(),
            first
        );

        let outcome = promote(&store, &second_path, &manifest_dir).await.unwrap();
        assert_eq!(outcome.promotion.active.version, "1.1.0");
        assert_eq!(outcome.promotion.retired.unwrap().version, "1.0.0");
        assert_eq!(
            std::fs::read_to_string(&outcome.manifest_path).unwrap(),
            second
        );

        let outcome = rollback(&store, &model_id, &manifest_dir).await.unwrap();
        assert_eq!(outcome.promotion.active.version, "1.0.0");
        assert_eq!(
            outcome.manifest_path,
            manifest_dir.join(format!("{model_id}.toml"))
        );
        assert_eq!(
            std::fs::read_to_string(&outcome.manifest_path).unwrap(),
            first
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn promotion_requires_passing_evaluation_gate() {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let root =
            std::env::temp_dir().join(format!("sap-lifecycle-gate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let model_id = format!("lifecycle-gate-{}", uuid::Uuid::new_v4().simple());
        let checksum = "d".repeat(64);
        let candidate = root.join("candidate.toml");
        std::fs::write(&candidate, manifest_toml(&model_id, "1.0.0", &checksum)).unwrap();
        let manifest_dir = root.join("manifests");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        let error = promote(&store, &candidate, &manifest_dir)
            .await
            .unwrap_err();
        assert!(error.contains("evaluation gate"), "{error}");
        store
            .record_model_evaluation_gate(
                &model_id,
                "1.0.0",
                &checksum,
                "golden-test",
                true,
                &serde_json::json!({"passed": true}),
            )
            .await
            .unwrap();
        promote(&store, &candidate, &manifest_dir).await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn lifecycle_file_errors_do_not_commit_db_state() {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let root =
            std::env::temp_dir().join(format!("sap-lifecycle-fail-{}", uuid::Uuid::new_v4()));
        let model_id = format!("cli-lifecycle-fail-{}", uuid::Uuid::new_v4().simple());
        let first_checksum = "a".repeat(64);
        let second_checksum = "b".repeat(64);
        let first = manifest_toml(&model_id, "1.0.0", &first_checksum);
        let second = manifest_toml(&model_id, "1.1.0", &second_checksum);
        let first_path = root.join("first.toml");
        let second_path = root.join("second.toml");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&first_path, &first).unwrap();
        std::fs::write(&second_path, &second).unwrap();
        for (version, checksum) in [("1.0.0", &first_checksum), ("1.1.0", &second_checksum)] {
            store
                .record_model_evaluation_gate(
                    &model_id,
                    version,
                    checksum,
                    "golden-test",
                    true,
                    &serde_json::json!({"passed": true}),
                )
                .await
                .unwrap();
        }

        let promote_dir = root.join("promote");
        std::fs::create_dir_all(&promote_dir).unwrap();
        std::fs::write(promote_dir.join("a.toml"), &first).unwrap();
        std::fs::write(promote_dir.join("b.toml"), &second).unwrap();
        let error = promote(&store, &first_path, &promote_dir)
            .await
            .unwrap_err();
        assert!(error.contains("more than one manifest"), "{error}");
        assert!(
            store
                .list_model_versions(Some(&model_id))
                .await
                .unwrap()
                .is_empty()
        );

        let rollback_dir = root.join("rollback");
        std::fs::create_dir_all(&rollback_dir).unwrap();
        promote(&store, &first_path, &rollback_dir).await.unwrap();
        promote(&store, &second_path, &rollback_dir).await.unwrap();
        std::fs::write(
            rollback_dir.join("duplicate.toml"),
            manifest_toml(&model_id, "0.9.0", &"c".repeat(64)),
        )
        .unwrap();
        let error = rollback(&store, &model_id, &rollback_dir)
            .await
            .unwrap_err();
        assert!(error.contains("more than one manifest"), "{error}");
        let versions = store.list_model_versions(Some(&model_id)).await.unwrap();
        let active: Vec<_> = versions.iter().filter(|version| version.active).collect();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].version, "1.1.0");
        assert_eq!(
            std::fs::read_to_string(rollback_dir.join(format!("{model_id}.toml"))).unwrap(),
            second
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
