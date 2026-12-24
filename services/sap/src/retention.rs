use std::time::Duration;

use sap_audio_store::AudioStoreRegistry;
use sap_store::Store;

pub async fn run(store: Store, audio_stores: AudioStoreRegistry, retention: Duration) {
    loop {
        match store.prune_finished_jobs(retention).await {
            Ok(objects) => {
                for object in objects.audio {
                    if let Some(destination) = audio_stores.get(&object.destination) {
                        let _ = destination.delete(&object.object_key).await;
                    }
                }
                for (destination, key) in objects.chunk_keys {
                    if let Some(store) = audio_stores.get(&destination) {
                        let _ = store.delete(&key).await;
                    }
                }
            }
            Err(error) => tracing::error!(%error, "retention prune failed"),
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}
