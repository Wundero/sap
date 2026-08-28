//! Pure speaker-matching math shared by every full-labeling tier.
//!
//! All three tiers (in-cluster, external API, external Postgres) converge on
//! the same step: compute each diarization cluster's centroid embedding, then
//! brute-force cosine similarity against candidate embeddings.

/// Compute the cosine similarity between two equal-length embeddings.
///
/// Returns `0.0` when either vector has zero norm (avoids division by zero).
/// Embeddings of unequal length are treated as dissimilar (`0.0`).
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let x = f64::from(x);
        let y = f64::from(y);
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a.sqrt() * norm_b.sqrt())
}

/// Compute the mean (centroid) of a set of equal-length embeddings.
///
/// Returns `None` when the input is empty or embeddings have differing lengths.
#[must_use]
pub fn mean_embedding(embeddings: &[Vec<f32>]) -> Option<Vec<f32>> {
    let dim = embeddings.first()?.len();
    if embeddings.iter().any(|e| e.len() != dim) {
        return None;
    }
    let mut sum = vec![0.0_f32; dim];
    for embedding in embeddings {
        for (acc, &v) in sum.iter_mut().zip(embedding.iter()) {
            *acc += v;
        }
    }
    let n = embeddings.len() as f32;
    for v in &mut sum {
        *v /= n;
    }
    Some(sum)
}

/// The best candidate match for one cluster, if any clears the threshold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BestMatch {
    /// Index into the candidate list supplied to [`match_clusters`].
    pub candidate_index: usize,
    /// Cosine similarity of the winning match.
    pub score: f64,
}

/// Match each cluster centroid against all candidate embeddings.
///
/// Returns one entry per centroid: the highest-scoring candidate whose cosine
/// similarity is strictly greater than `threshold`, or `None` when no
/// candidate clears it.
#[must_use]
pub fn match_clusters(
    centroids: &[Vec<f32>],
    candidates: &[Vec<f32>],
    threshold: f64,
) -> Vec<Option<BestMatch>> {
    centroids
        .iter()
        .map(|centroid| {
            let mut best: Option<BestMatch> = None;
            for (index, candidate) in candidates.iter().enumerate() {
                let score = cosine_similarity(centroid, candidate);
                if score > threshold && best.is_none_or(|b| score > b.score) {
                    best = Some(BestMatch {
                        candidate_index: index,
                        score,
                    });
                }
            }
            best
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_identical_is_one() {
        let v = vec![1.0_f32, 2.0, 3.0];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn cosine_orthogonal_is_zero() {
        let a = vec![1.0_f32, 0.0];
        let b = vec![0.0_f32, 1.0];
        assert!(cosine_similarity(&a, &b).abs() < 1e-9);
    }

    #[test]
    fn cosine_zero_norm_is_zero() {
        assert_eq!(cosine_similarity(&[0.0_f32], &[1.0]), 0.0);
    }

    #[test]
    fn cosine_mismatched_len_is_zero() {
        assert_eq!(cosine_similarity(&[1.0_f32], &[1.0, 2.0]), 0.0);
    }

    #[test]
    fn mean_embedding_averages() {
        let a = vec![1.0_f32, 3.0];
        let b = vec![3.0_f32, 1.0];
        let centroid = mean_embedding(&[a, b]).expect("centroid");
        assert_eq!(centroid, vec![2.0_f32, 2.0]);
    }

    #[test]
    fn mean_embedding_empty_is_none() {
        assert!(mean_embedding(&[]).is_none());
    }

    #[test]
    fn mean_embedding_mismatched_len_is_none() {
        assert!(mean_embedding(&[vec![1.0_f32], vec![1.0, 2.0]]).is_none());
    }

    #[test]
    fn match_clusters_best_above_threshold() {
        let centroids = vec![vec![1.0_f32, 0.0]];
        let candidates = vec![vec![1.0_f32, 0.0], vec![0.0_f32, 1.0]];
        let matches = match_clusters(&centroids, &candidates, 0.7);
        let m = matches[0].expect("match");
        assert_eq!(m.candidate_index, 0);
        assert!((m.score - 1.0).abs() < 1e-9);
    }

    #[test]
    fn match_clusters_below_threshold_is_none() {
        let centroids = vec![vec![1.0_f32, 0.0]];
        let candidates = vec![vec![0.0_f32, 1.0]];
        let matches = match_clusters(&centroids, &candidates, 0.7);
        assert!(matches[0].is_none());
    }
}
