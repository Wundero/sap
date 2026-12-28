//! Session policy validation helpers for rolling correction.

use sap_domain::RollingCorrectionConfig;
use serde_json::{Map, Value};

/// Validates and normalizes a session's `rolling_correction` policy.
///
/// Accepts either a top-level session field (`explicit`) or an existing
/// `policy.rolling_correction` object, and stores the canonical form in policy.
///
/// # Errors
///
/// Returns the validation message for invalid configurations.
pub(crate) fn normalize_policy(policy: Value, explicit: Option<Value>) -> Result<Value, String> {
    let mut object = match policy {
        Value::Null => Map::new(),
        Value::Object(object) => object,
        _ => return Err("policy must be an object".into()),
    };
    let candidate = explicit.or_else(|| object.get("rolling_correction").cloned());
    if let Some(value) = candidate {
        let config = RollingCorrectionConfig::parse(&value)?;
        object.insert("rolling_correction".into(), config.to_json());
    }
    Ok(Value::Object(object))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_window_lifetime_default_and_bounds() {
        let policy = normalize_policy(
            json!({}),
            Some(json!({"enabled": true, "mode": "window_lifetime"})),
        )
        .unwrap();
        assert_eq!(
            policy["rolling_correction"],
            json!({"enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": 30})
        );
        assert!(normalize_policy(
            json!({}),
            Some(json!({"enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": 14}))
        )
        .is_err());
        assert!(normalize_policy(
            json!({}),
            Some(json!({"enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": 901}))
        )
        .is_err());
    }

    #[test]
    fn validates_turn_count_and_mutual_exclusion() {
        let policy = normalize_policy(
            json!({}),
            Some(json!({"enabled": true, "mode": "turn_count", "turn_count": 5})),
        )
        .unwrap();
        assert_eq!(
            policy["rolling_correction"],
            json!({"enabled": true, "mode": "turn_count", "turn_count": 5})
        );
        assert!(
            normalize_policy(
                json!({}),
                Some(json!({"enabled": true, "mode": "turn_count"}))
            )
            .is_err()
        );
        assert!(
            normalize_policy(
                json!({}),
                Some(json!({"enabled": true, "mode": "turn_count", "turn_count": 51}))
            )
            .is_err()
        );
        assert!(normalize_policy(
            json!({}),
            Some(json!({"enabled": true, "mode": "turn_count", "turn_count": 10, "window_lifetime_seconds": 30}))
        )
        .is_err());
    }

    #[test]
    fn disabled_config_is_canonical() {
        let policy =
            normalize_policy(json!({"language": "en"}), Some(json!({"enabled": false}))).unwrap();
        assert_eq!(policy["rolling_correction"], json!({"enabled": false}));
        assert_eq!(policy["language"], "en");
    }
}
