//! Re-embeds retained speaker samples when the embedding model changes.

use sap_audio_store::AudioStoreRegistry;
use sap_processing::{AudioInput, Embedder};
use sap_store::Store;
use tokio::io::AsyncReadExt;

/// Scans for speaker samples computed by another embedding model and refreshes them.
///
/// Returns the number of refreshed samples. Individual failures are logged and
/// skipped so one unreadable sample does not block the rest.
pub async fn reembed_stale_samples(
    store: &Store,
    audio_stores: &AudioStoreRegistry,
    embedder: &dyn Embedder,
) -> Result<usize, String> {
    let model_id = embedder.model_id();
    let stale = store
        .list_stale_speaker_samples(&model_id)
        .await
        .map_err(|error| error.to_string())?;
    let mut updated = 0_usize;
    for sample in stale {
        let Some(audio_store) = audio_stores.get(&sample.audio.destination) else {
            tracing::warn!(
                sample_id = %sample.sample_id,
                destination = %sample.audio.destination,
                "cannot re-embed speaker sample: unknown audio destination"
            );
            continue;
        };
        let mut reader = match audio_store.get(&sample.audio.object_key).await {
            Ok(reader) => reader,
            Err(error) => {
                tracing::warn!(
                    sample_id = %sample.sample_id,
                    %error,
                    "cannot read speaker sample audio for re-embedding"
                );
                continue;
            }
        };
        let mut bytes = Vec::new();
        if let Err(error) = reader.read_to_end(&mut bytes).await {
            tracing::warn!(
                sample_id = %sample.sample_id,
                %error,
                "cannot read speaker sample audio for re-embedding"
            );
            continue;
        }
        let attribution = sap_telemetry::MeasurementAttribution {
            tenant_id: Some(sample.owner.tenant_id.0),
            app_id: Some(sample.owner.app_id.0),
            resource_kind: Some("speaker".into()),
            resource_id: Some(sample.speaker_id.0),
            machine: Some(sap_telemetry::machine_id()),
            overhead_cause: Some("reembedding".into()),
            key_prefix: Some(format!("reembed:{}:{}", sample.sample_id.0, model_id)),
            ..sap_telemetry::MeasurementAttribution::default()
        };
        let embedding = match sap_telemetry::with_measurement_attribution(
            attribution,
            embedder.embed(AudioInput {
                bytes: &bytes,
                media_type: &sample.audio.media_type,
            }),
        )
        .await
        {
            Ok(embedding) => embedding,
            Err(error) => {
                tracing::warn!(
                    sample_id = %sample.sample_id,
                    %error,
                    "cannot re-embed speaker sample"
                );
                continue;
            }
        };
        let usage = sap_store::NewUsageRecord::new(
            sample.owner,
            "reembed",
            sap_domain::usage_dimensions::AUDIO_SECONDS,
            crate::usage::estimate_audio_seconds(bytes.len() as u64, &sample.audio.media_type),
            sap_domain::UsageQuality::Estimated,
        )
        .key(format!(
            "reembed:{}:{}:audio_seconds",
            sample.sample_id.0, model_id
        ))
        .resource("speaker", sample.speaker_id.0)
        .model(Some(model_id.clone()), None)
        .overhead(sap_domain::OverheadCause::Reembedding);
        if let Err(error) = store.append_usage_record(&usage).await {
            tracing::warn!(
                sample_id = %sample.sample_id,
                %error,
                "cannot record re-embedding usage"
            );
        }
        match store
            .update_speaker_sample_embedding(sample.sample_id, &embedding, &model_id)
            .await
        {
            Ok(true) => updated += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    sample_id = %sample.sample_id,
                    %error,
                    "cannot store refreshed speaker embedding"
                );
            }
        }
    }
    Ok(updated)
}
