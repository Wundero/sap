//! Speaker-count constraint logic for diarization clustering.
//!
//! The sherpa-onnx binding exposes a single `num_clusters` integer per
//! clustering pass (`-1` = auto-detect). This module maps the V2
//! `{min,max}` speaker-count bounds onto that single-knob API:
//!
//! * neither bound → one fully automatic pass;
//! * equal bounds (`min == max == n`) → one fixed-target pass at `n`;
//! * otherwise → an auto pass first, then at most one constrained re-pass
//!   targeting the violated bound, keeping the auto result when the re-pass
//!   fails.

use crate::handler::DiarizationTurn;

/// Outcome of deciding how to cluster given the requested speaker-count
/// bounds and the auto-detected cluster count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterDecision {
    /// No bounds requested: keep the fully automatic result.
    Auto,
    /// Equal bounds `min == max == n`: cluster into exactly `n` speakers.
    Fixed(u32),
    /// Ranged bounds whose auto-detected count already satisfies them.
    WithinBounds,
    /// Ranged bounds whose auto-detected count violates one side: re-cluster
    /// once with the violated bound as the fixed target.
    ReCluster(u32),
}

/// Decide what to do with an auto-detected cluster count under the given
/// speaker-count bounds.
///
/// * neither bound set → [`ClusterDecision::Auto`]
/// * `min == max == n` → [`ClusterDecision::Fixed`]`(n)` (one pass, no auto
///   detection)
/// * otherwise the auto count is compared against the bounds: below `min`
///   → re-cluster targeting `min`; above `max` → re-cluster targeting
///   `max`; inside → keep the auto result.
#[must_use]
pub fn resolve_cluster_target(
    min: Option<u32>,
    max: Option<u32>,
    auto_count: usize,
) -> ClusterDecision {
    match (min, max) {
        (None, None) => ClusterDecision::Auto,
        (Some(n), Some(m)) if n == m => ClusterDecision::Fixed(n),
        (min, max) => {
            let count = u64::try_from(auto_count).unwrap_or(u64::MAX);
            match (min, max) {
                (Some(lo), _) if count < u64::from(lo) => ClusterDecision::ReCluster(lo),
                (_, Some(hi)) if count > u64::from(hi) => ClusterDecision::ReCluster(hi),
                _ => ClusterDecision::WithinBounds,
            }
        }
    }
}

/// Run an auto clustering pass and, when the auto-detected speaker count
/// falls outside `[min, max]`, re-cluster once with the violated bound as
/// the fixed target.
///
/// `cluster` performs a single clustering pass for a given `num_clusters`
/// (negative = auto) and returns the turns plus the resulting speaker count.
/// A constrained re-pass that errors falls back to the auto result instead
/// of failing the request.
pub fn cluster_constrained<F>(
    mut cluster: F,
    min: Option<u32>,
    max: Option<u32>,
) -> Result<Vec<DiarizationTurn>, String>
where
    F: FnMut(i32) -> Result<(Vec<DiarizationTurn>, usize), String>,
{
    let (auto_turns, auto_count) = cluster(-1)?;
    match resolve_cluster_target(min, max, auto_count) {
        ClusterDecision::ReCluster(target) => {
            let Ok(target) = i32::try_from(target) else {
                return Ok(auto_turns);
            };
            match cluster(target) {
                Ok((turns, _)) => Ok(turns),
                Err(_) => Ok(auto_turns),
            }
        }
        ClusterDecision::WithinBounds | ClusterDecision::Auto | ClusterDecision::Fixed(_) => {
            Ok(auto_turns)
        }
    }
}

/// Count the number of distinct speaker labels across the turns.
#[must_use]
pub fn unique_speaker_count(turns: &[DiarizationTurn]) -> usize {
    turns
        .iter()
        .map(|turn| turn.speaker.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(speaker: &str) -> DiarizationTurn {
        DiarizationTurn {
            start: 0.0,
            end: 1.0,
            speaker: speaker.to_string(),
        }
    }

    fn turns_for(n: usize) -> (Vec<DiarizationTurn>, usize) {
        let turns: Vec<DiarizationTurn> =
            (0..n).map(|i| turn(&format!("speaker_{i:02}"))).collect();
        (turns.clone(), turns.len())
    }

    #[test]
    fn resolve_target_neither_bound_is_auto() {
        assert_eq!(resolve_cluster_target(None, None, 7), ClusterDecision::Auto);
    }

    #[test]
    fn resolve_target_equal_bounds_is_fixed() {
        assert_eq!(
            resolve_cluster_target(Some(2), Some(2), 0),
            ClusterDecision::Fixed(2)
        );
    }

    #[test]
    fn resolve_target_min_only_below_reclusters_to_min() {
        assert_eq!(
            resolve_cluster_target(Some(3), None, 2),
            ClusterDecision::ReCluster(3)
        );
    }

    #[test]
    fn resolve_target_min_only_within_keeps_auto() {
        assert_eq!(
            resolve_cluster_target(Some(3), None, 5),
            ClusterDecision::WithinBounds
        );
    }

    #[test]
    fn resolve_target_max_only_above_reclusters_to_max() {
        assert_eq!(
            resolve_cluster_target(None, Some(4), 6),
            ClusterDecision::ReCluster(4)
        );
    }

    #[test]
    fn resolve_target_max_only_within_keeps_auto() {
        assert_eq!(
            resolve_cluster_target(None, Some(4), 4),
            ClusterDecision::WithinBounds
        );
    }

    #[test]
    fn resolve_target_ranged_below_reclusters_to_min() {
        assert_eq!(
            resolve_cluster_target(Some(2), Some(4), 1),
            ClusterDecision::ReCluster(2)
        );
    }

    #[test]
    fn resolve_target_ranged_above_reclusters_to_max() {
        assert_eq!(
            resolve_cluster_target(Some(2), Some(4), 5),
            ClusterDecision::ReCluster(4)
        );
    }

    #[test]
    fn resolve_target_ranged_within_keeps_auto() {
        assert_eq!(
            resolve_cluster_target(Some(2), Some(4), 3),
            ClusterDecision::WithinBounds
        );
    }

    #[test]
    fn constrained_auto_below_min_reclusters_up() {
        // Given auto pass yields 1 speaker with min 2: re-cluster targeting 2.
        let mut targets = Vec::new();
        let turns = cluster_constrained(
            |target| {
                targets.push(target);
                Ok(turns_for(if target < 0 { 1 } else { 2 }))
            },
            Some(2),
            Some(4),
        )
        .unwrap();
        assert_eq!(targets, vec![-1, 2]);
        assert_eq!(turns.len(), 2);
    }

    #[test]
    fn constrained_auto_above_max_reclusters_down() {
        let mut targets = Vec::new();
        let turns = cluster_constrained(
            |target| {
                targets.push(target);
                Ok(turns_for(if target < 0 { 6 } else { 4 }))
            },
            Some(2),
            Some(4),
        )
        .unwrap();
        assert_eq!(targets, vec![-1, 4]);
        assert_eq!(turns.len(), 4);
    }

    #[test]
    fn constrained_auto_within_bounds_single_pass() {
        let mut targets = Vec::new();
        let turns = cluster_constrained(
            |target| {
                targets.push(target);
                Ok(turns_for(if target < 0 { 3 } else { 9 }))
            },
            Some(2),
            Some(4),
        )
        .unwrap();
        assert_eq!(targets, vec![-1]);
        assert_eq!(turns.len(), 3);
    }

    #[test]
    fn constrained_recluster_error_falls_back_to_auto() {
        let mut targets = Vec::new();
        let turns = cluster_constrained(
            |target| {
                targets.push(target);
                if target < 0 {
                    Ok(turns_for(1))
                } else {
                    Err("re-cluster failed".to_string())
                }
            },
            Some(2),
            Some(4),
        )
        .unwrap();
        assert_eq!(targets, vec![-1, 2]);
        assert_eq!(turns.len(), 1, "fallback keeps the auto result");
    }
}
