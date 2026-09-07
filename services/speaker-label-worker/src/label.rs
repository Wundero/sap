//! Cluster-centroid computation shared by every full-labeling tier.

use std::collections::HashMap;

use sap_core::types::Segment;

use crate::embedding::EmbeddingExtractor;

/// The centroid embedding of one diarization cluster.
#[derive(Debug, Clone)]
pub struct ClusterCentroid {
    /// Diarization cluster identifier (e.g. `speaker_00`).
    pub cluster_id: String,
    /// Mean of the per-segment embeddings assigned to this cluster.
    pub centroid: Vec<f32>,
}

/// Compute a centroid embedding for each diarization cluster.
///
/// For each segment, the segment's audio slice is embedded; the centroid is
/// the mean of all embeddings assigned to that cluster. Clusters whose
/// segments all yield empty audio are omitted. When `channel` is `Some`, only
/// segments tagged with that channel contribute, so centroids are computed per
/// `(channel, cluster)` partition.
///
/// # Errors
///
/// Returns an error when the original audio cannot be read or an embedding
/// extraction fails.
pub async fn compute_cluster_centroids(
    segments: &[Segment],
    channel: Option<i32>,
    audio_path: &str,
    extractor: &dyn EmbeddingExtractor,
) -> anyhow::Result<Vec<ClusterCentroid>> {
    let audio = sap_audio::io::read_audio(audio_path)
        .map_err(|e| anyhow::anyhow!("read original audio {audio_path}: {e}"))?;
    let total = audio.samples.len();

    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<Vec<f32>>> = HashMap::new();

    for segment in segments {
        if channel.is_some() && segment.channel != channel {
            continue;
        }
        let cluster_id = segment.speaker.cluster_id.clone();
        if !groups.contains_key(&cluster_id) {
            order.push(cluster_id.clone());
        }

        let start = ((segment.start * f64::from(audio.sample_rate)) as usize).min(total);
        let end = ((segment.end * f64::from(audio.sample_rate)) as usize).min(total);
        let start = start.min(end);
        if start >= end {
            continue;
        }

        let embedding = extractor
            .extract(&audio.samples[start..end], audio.sample_rate)
            .await?;
        groups.entry(cluster_id).or_default().push(embedding);
    }

    let mut out = Vec::with_capacity(order.len());
    for cluster_id in order {
        if let Some(embeddings) = groups.get(&cluster_id)
            && let Some(centroid) = sap_core::matching::mean_embedding(embeddings)
        {
            out.push(ClusterCentroid {
                cluster_id,
                centroid,
            });
        }
    }
    Ok(out)
}
