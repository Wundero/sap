//! Session-cluster bootstrap intervals.

use serde::{Deserialize, Serialize};

use crate::score::Counts;

/// A percentile confidence interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    /// Lower percentile.
    pub lower: f64,
    /// Upper percentile.
    pub upper: f64,
}

/// Bootstraps WER over independent session totals.
#[must_use]
pub fn bootstrap_wer(sessions: &[Counts], iterations: usize, seed: u64) -> Option<Interval> {
    if sessions.len() < 2 || iterations == 0 {
        return None;
    }
    let mut random = Rng::new(seed);
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let mut total = Counts::default();
        for _ in 0..sessions.len() {
            total.add(sessions[random.index(sessions.len())]);
        }
        if let Some(wer) = total.wer() {
            samples.push(wer);
        }
    }
    percentile_interval(&mut samples)
}

/// Bootstraps the paired difference `first - second` over session pairs.
#[must_use]
pub fn bootstrap_difference(
    sessions: &[(Counts, Counts)],
    iterations: usize,
    seed: u64,
) -> Option<Interval> {
    if sessions.len() < 2 || iterations == 0 {
        return None;
    }
    let mut random = Rng::new(seed);
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let mut first = Counts::default();
        let mut second = Counts::default();
        for _ in 0..sessions.len() {
            let (left, right) = sessions[random.index(sessions.len())];
            first.add(left);
            second.add(right);
        }
        if let (Some(left), Some(right)) = (first.wer(), second.wer()) {
            samples.push(left - right);
        }
    }
    percentile_interval(&mut samples)
}

fn percentile_interval(samples: &mut [f64]) -> Option<Interval> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_by(f64::total_cmp);
    let last = samples.len() - 1;
    let lower = samples[(last as f64 * 0.025).round() as usize];
    let upper = samples[(last as f64 * 0.975).round() as usize];
    Some(Interval { lower, upper })
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn index(&mut self, length: usize) -> usize {
        (self.next() % u64::try_from(length).unwrap_or(1)) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(ref_words: u64, errors: u64) -> Counts {
        Counts { ref_words, errors }
    }

    #[test]
    fn bootstrap_is_deterministic_and_brackets_the_estimate() {
        let sessions = [counts(100, 10), counts(100, 20), counts(100, 30)];
        let first = bootstrap_wer(&sessions, 200, 7).unwrap();
        let second = bootstrap_wer(&sessions, 200, 7).unwrap();
        assert_eq!(first, second);
        assert!(first.lower <= 0.2 && first.upper >= 0.2);
    }

    #[test]
    fn one_session_does_not_claim_an_interval() {
        assert!(bootstrap_wer(&[counts(100, 10)], 200, 7).is_none());
    }

    #[test]
    fn paired_difference_is_zero_for_identical_sessions() {
        let sessions = [(counts(100, 10), counts(100, 10)); 3];
        let interval = bootstrap_difference(&sessions, 100, 7).unwrap();
        assert_eq!(interval.lower, 0.0);
        assert_eq!(interval.upper, 0.0);
    }
}
