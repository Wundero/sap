//! Escalation gate: decide whether a segment needs secondary review.

/// Default agreement-score threshold below which a segment is escalated.
pub const DEFAULT_ESCALATION_THRESHOLD: f64 = 0.8;

/// Default minimum signal-to-noise ratio in dB required to skip escalation.
pub const DEFAULT_SNR_THRESHOLD_DB: f64 = 10.0;

/// Decide whether a segment should be escalated to the secondary model.
///
/// A segment is escalated when either condition holds:
///
/// - `avg_confidence` is strictly below `escalation_threshold`;
/// - `snr` is `Some(s)` where `s` is finite and strictly below `snr_threshold`.
///
/// A missing or non-finite SNR (`None`, `NaN`, `±infinity`) never triggers the
/// SNR condition, because the measurement is then meaningless.
#[must_use]
pub fn should_escalate(
    avg_confidence: f64,
    snr: Option<f64>,
    escalation_threshold: f64,
    snr_threshold: f64,
) -> bool {
    if avg_confidence < escalation_threshold {
        return true;
    }
    snr.is_some_and(|s| s.is_finite() && s < snr_threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_confidence_escalates() {
        assert!(should_escalate(0.5, None, 0.8, 10.0));
    }

    #[test]
    fn high_confidence_does_not_escalate() {
        assert!(!should_escalate(0.9, None, 0.8, 10.0));
    }

    #[test]
    fn low_snr_escalates() {
        assert!(should_escalate(0.9, Some(5.0), 0.8, 10.0));
    }

    #[test]
    fn high_snr_does_not_escalate() {
        assert!(!should_escalate(0.9, Some(15.0), 0.8, 10.0));
    }

    #[test]
    fn both_bad_escalates() {
        assert!(should_escalate(0.5, Some(5.0), 0.8, 10.0));
    }

    #[test]
    fn confidence_at_threshold_does_not_escalate() {
        assert!(!should_escalate(0.8, None, 0.8, 10.0));
    }

    #[test]
    fn snr_at_threshold_does_not_escalate() {
        assert!(!should_escalate(0.9, Some(10.0), 0.8, 10.0));
    }

    #[test]
    fn neg_infinity_snr_does_not_escalate() {
        assert!(!should_escalate(0.9, Some(f64::NEG_INFINITY), 0.8, 10.0));
    }

    #[test]
    fn nan_snr_does_not_escalate() {
        assert!(!should_escalate(0.9, Some(f64::NAN), 0.8, 10.0));
    }
}
