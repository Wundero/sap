use std::time::Duration;

use sap_audio_store::{AudioStoreError, AudioStoreRegistry};
use sap_store::{
    PrunedObjects, StorageDeletionSource, Store, StoreError, TenantSettingOverrideRecord,
};

/// Deployment fallback retention values used when runtime settings are unset.
#[derive(Debug, Clone, Copy, Default)]
pub struct RetentionDefaults {
    /// Recordings, transcripts, and finished jobs.
    pub recordings: u64,
    /// Stopped conversations.
    pub conversations: u64,
    /// Speech request rows.
    pub speech_requests: u64,
    /// Speaker samples.
    pub speaker_samples: u64,
    /// Usage detail rows.
    pub usage_detail: u64,
    /// Usage rollup rows.
    pub usage_rollup: u64,
}

fn tenant_retention(record: Option<&TenantSettingOverrideRecord>, aliases: &[&str]) -> Option<u64> {
    let record = record?;
    aliases
        .iter()
        .find_map(|key| record.retention.get(*key).copied())
}

pub async fn run(
    store: Store,
    audio_stores: AudioStoreRegistry,
    fallback: RetentionDefaults,
    settings: crate::settings::SettingsRuntime,
) {
    loop {
        if let Err(error) = prune_once(&store, &audio_stores, &fallback, &settings).await {
            tracing::error!(%error, "retention prune failed");
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Runs one retention pass across all data classes and tenants.
pub async fn prune_once(
    store: &Store,
    audio_stores: &AudioStoreRegistry,
    fallback: &RetentionDefaults,
    settings: &crate::settings::SettingsRuntime,
) -> Result<(), StoreError> {
    let global_recordings = settings.retention_seconds(fallback.recordings).await;
    let global_conversations = settings
        .retention_key_seconds("retention.conversations_seconds", fallback.conversations)
        .await;
    let global_speech = settings
        .retention_key_seconds(
            "retention.speech_requests_seconds",
            fallback.speech_requests,
        )
        .await;
    let global_speakers = settings
        .retention_key_seconds(
            "retention.speaker_samples_seconds",
            fallback.speaker_samples,
        )
        .await;
    let global_detail = settings
        .retention_key_seconds("retention.usage_detail_seconds", fallback.usage_detail)
        .await;
    let global_rollup = settings
        .retention_key_seconds("retention.usage_rollup_seconds", fallback.usage_rollup)
        .await;

    let tenants = store.list_tenants().await?;
    for tenant in tenants {
        let override_record = store.get_tenant_setting_override(tenant.id).await?;
        let recordings = tenant_retention(
            override_record.as_ref(),
            &["recordings", "retention.seconds", "seconds"],
        )
        .unwrap_or(global_recordings);
        let conversations = tenant_retention(
            override_record.as_ref(),
            &[
                "conversations",
                "conversations_seconds",
                "retention.conversations_seconds",
            ],
        )
        .unwrap_or(global_conversations);
        let speech = tenant_retention(
            override_record.as_ref(),
            &[
                "speech_requests",
                "speech_requests_seconds",
                "retention.speech_requests_seconds",
            ],
        )
        .unwrap_or(global_speech);
        let speakers = tenant_retention(
            override_record.as_ref(),
            &[
                "speaker_samples",
                "speaker_samples_seconds",
                "retention.speaker_samples_seconds",
            ],
        )
        .unwrap_or(global_speakers);
        let usage_detail = tenant_retention(
            override_record.as_ref(),
            &[
                "usage_detail",
                "usage_detail_seconds",
                "retention.usage_detail_seconds",
            ],
        )
        .unwrap_or(global_detail);
        let usage_rollup = tenant_retention(
            override_record.as_ref(),
            &[
                "usage_rollup",
                "usage_rollup_seconds",
                "retention.usage_rollup_seconds",
            ],
        )
        .unwrap_or(global_rollup);

        if recordings > 0 {
            let duration = Duration::from_secs(recordings);
            let finished = store
                .prune_finished_jobs_for_tenant(duration, tenant.id)
                .await?;
            delete_pruned(store, audio_stores, finished).await?;
            let orphaned = store.prune_recordings(duration, Some(tenant.id)).await?;
            delete_pruned(store, audio_stores, orphaned).await?;
        }
        if conversations > 0 {
            let duration = Duration::from_secs(conversations);
            let objects = store.prune_conversations(duration, Some(tenant.id)).await?;
            delete_pruned(store, audio_stores, objects).await?;
        }
        if speech > 0 {
            let duration = Duration::from_secs(speech);
            let deleted = store
                .prune_speech_requests(duration, Some(tenant.id))
                .await?;
            if deleted > 0 {
                tracing::info!(deleted, tenant_id = %tenant.id, "pruned speech requests");
            }
        }
        if speakers > 0 {
            let duration = Duration::from_secs(speakers);
            let objects = store.prune_speakers(duration, Some(tenant.id)).await?;
            delete_pruned(store, audio_stores, objects).await?;
        }
        if usage_detail > 0 {
            let detail = store
                .prune_usage_detail_for_tenant(Duration::from_secs(usage_detail), tenant.id)
                .await?;
            if detail > 0 {
                tracing::info!(detail, tenant_id = %tenant.id, "pruned usage detail");
            }
        }
        if usage_rollup > 0 {
            let rollups = store
                .prune_usage_rollups_for_tenant(Duration::from_secs(usage_rollup), tenant.id)
                .await?;
            if rollups > 0 {
                tracing::info!(rollups, tenant_id = %tenant.id, "pruned usage rollups");
            }
        }
    }

    if global_recordings > 0 {
        let cleared = store
            .prune_privacy_exports(Duration::from_secs(global_recordings))
            .await?;
        if cleared > 0 {
            tracing::info!(cleared, "privacy export archives pruned");
        }
    }
    let _ = store.prune_privacy_audio_links().await?;
    Ok(())
}

async fn delete_pruned(
    store: &Store,
    audio_stores: &AudioStoreRegistry,
    objects: PrunedObjects,
) -> Result<(), StoreError> {
    for audio in objects.audio {
        delete_key(store, audio_stores, &audio.destination, &audio.object_key).await?;
    }
    for (destination, key) in objects.chunk_keys {
        delete_key(store, audio_stores, &destination, &key).await?;
    }
    Ok(())
}

async fn delete_key(
    store: &Store,
    audio_stores: &AudioStoreRegistry,
    destination: &str,
    key: &str,
) -> Result<(), StoreError> {
    let Some(audio_store) = audio_stores.get(destination) else {
        return Ok(());
    };
    match audio_store.delete(key).await {
        Ok(()) => {
            let _ = store
                .mark_storage_object_deleted_by_key(
                    destination,
                    key,
                    StorageDeletionSource::Retention,
                    None,
                    None,
                )
                .await;
        }
        Err(AudioStoreError::NotFound(_)) => {
            let _ = store
                .mark_storage_object_missing_by_key(destination, key)
                .await;
        }
        Err(error) => tracing::warn!(%error, destination, key, "retention storage delete failed"),
    }
    Ok(())
}

/// Periodically prunes usage detail and rollup rows with separate retention.
pub async fn run_usage(
    store: Store,
    detail_retention: Duration,
    rollup_retention: Duration,
    settings: crate::settings::SettingsRuntime,
) {
    let detail_fallback = detail_retention.as_secs();
    let rollup_fallback = rollup_retention.as_secs();
    loop {
        let detail = settings
            .retention_key_seconds("retention.usage_detail_seconds", detail_fallback)
            .await;
        let rollup = settings
            .retention_key_seconds("retention.usage_rollup_seconds", rollup_fallback)
            .await;
        match store
            .prune_usage_retention(Duration::from_secs(detail), Duration::from_secs(rollup))
            .await
        {
            Ok((detail, rollups)) if detail > 0 || rollups > 0 => {
                tracing::info!(detail, rollups, "usage retention pruned rows");
            }
            Ok((_, _)) => {}
            Err(error) => tracing::error!(%error, "usage retention prune failed"),
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}
