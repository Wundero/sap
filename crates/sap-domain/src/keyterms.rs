//! Keyterm biasing entries and transcript match annotations.

use serde::{Deserialize, Serialize};

/// Maximum number of keyterm entries accepted in a processing policy.
pub const MAX_KEYTERMS: usize = 128;
/// Maximum characters in one keyterm spelling.
pub const MAX_KEYTERM_CHARS: usize = 128;
/// Maximum total characters across all keyterm spellings.
pub const MAX_KEYTERMS_TOTAL_CHARS: usize = 2048;
/// Maximum characters in a scene-setting prompt.
pub const MAX_PROMPT_CHARS: usize = 512;

/// One entry of a `keyterms` list: a plain string or an alternate-spelling group.
///
/// JSON `"CBT"` parses to [`KeytermEntry::Plain`]; JSON `{ "keys": ["CBT", "see BT"] }`
/// parses to [`KeytermEntry::Group`]. Only these two shapes are accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum KeytermEntry {
    /// A single canonical spelling of the keyterm.
    Plain(String),
    /// Alternate spellings of one keyterm that all bias toward a single canonical output.
    Group {
        /// Every variant spelling that should be recognized for this keyterm.
        keys: Vec<String>,
    },
}

impl KeytermEntry {
    /// Returns the canonical output spelling for this entry.
    ///
    /// A group yields its longest variant (ties keep the last of the longest).
    #[must_use]
    pub fn canonical(&self) -> String {
        match self {
            Self::Plain(value) => value.clone(),
            Self::Group { keys } => keys
                .iter()
                .max_by_key(|key| key.len())
                .cloned()
                .unwrap_or_default(),
        }
    }

    /// Returns every spelling that should be recognized for this entry.
    #[must_use]
    pub fn variants(&self) -> Vec<String> {
        match self {
            Self::Plain(value) => vec![value.clone()],
            Self::Group { keys } => keys.clone(),
        }
    }
}

impl utoipa::PartialSchema for KeytermEntry {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{
            AdditionalProperties, ArrayBuilder, ObjectBuilder, OneOfBuilder, Schema, Type,
        };
        let plain = ObjectBuilder::new()
            .schema_type(Type::String)
            .max_length(Some(MAX_KEYTERM_CHARS))
            .build();
        let keys = ArrayBuilder::new()
            .items(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .max_length(Some(MAX_KEYTERM_CHARS))
                    .build(),
            )
            .min_items(Some(1))
            .max_items(Some(MAX_KEYTERMS))
            .build();
        let group = ObjectBuilder::new()
            .schema_type(Type::Object)
            .additional_properties(Some(AdditionalProperties::FreeForm(false)))
            .property("keys", Schema::Array(keys))
            .required("keys")
            .build();
        utoipa::openapi::RefOr::T(Schema::OneOf(
            OneOfBuilder::new()
                .item(Schema::Object(plain))
                .item(Schema::Object(group))
                .build(),
        ))
    }
}

impl utoipa::ToSchema for KeytermEntry {}

/// A detected keyterm match in one transcript utterance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeytermMatch {
    /// Canonical keyterm text that was matched.
    pub key: String,
    /// Display or replacement value associated with the match.
    pub value: String,
    /// Start offset in characters within the utterance text (inclusive).
    pub start_index: i32,
    /// End offset in characters within the utterance text (exclusive).
    pub end_index: i32,
    /// Detection confidence (`1.0` for exact literal matches).
    pub confidence: f64,
    /// Whether the matched text was rewritten to `value`.
    #[serde(default)]
    pub replaced: bool,
}

impl utoipa::PartialSchema for KeytermMatch {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};
        let object = ObjectBuilder::new()
            .schema_type(Type::Object)
            .property("key", ObjectBuilder::new().schema_type(Type::String))
            .property("value", ObjectBuilder::new().schema_type(Type::String))
            .property(
                "start_index",
                ObjectBuilder::new().schema_type(Type::Integer),
            )
            .property("end_index", ObjectBuilder::new().schema_type(Type::Integer))
            .property("confidence", ObjectBuilder::new().schema_type(Type::Number))
            .property("replaced", ObjectBuilder::new().schema_type(Type::Boolean))
            .required("key")
            .required("value")
            .required("start_index")
            .required("end_index")
            .required("confidence")
            .required("replaced")
            .build();
        utoipa::openapi::RefOr::T(Schema::Object(object))
    }
}

impl utoipa::ToSchema for KeytermMatch {}

/// Validates keyterm count and spelling length limits.
///
/// Errors never include keyterm text because keyterms are patient data.
///
/// # Errors
///
/// Returns a generic validation message when a limit is exceeded.
pub fn validate_keyterms(keyterms: &[KeytermEntry]) -> Result<(), String> {
    if keyterms.len() > MAX_KEYTERMS {
        return Err(format!(
            "keyterms must contain at most {MAX_KEYTERMS} entries"
        ));
    }
    let mut total = 0_usize;
    for (index, entry) in keyterms.iter().enumerate() {
        let variants = entry.variants();
        if variants.is_empty() && matches!(entry, KeytermEntry::Group { keys } if keys.is_empty()) {
            return Err(format!("keyterms[{index}] has no spellings"));
        }
        for variant in variants {
            let length = variant.chars().count();
            if length > MAX_KEYTERM_CHARS {
                return Err(format!(
                    "keyterms[{index}] spelling exceeds {MAX_KEYTERM_CHARS} characters"
                ));
            }
            total += length;
            if total > MAX_KEYTERMS_TOTAL_CHARS {
                return Err(format!(
                    "keyterms total length exceeds {MAX_KEYTERMS_TOTAL_CHARS} characters"
                ));
            }
        }
    }
    Ok(())
}

/// Validates the prompt character limit.
///
/// Errors never include prompt text because prompts are patient data.
///
/// # Errors
///
/// Returns a generic validation message when the prompt is too long.
pub fn validate_prompt(prompt: Option<&str>) -> Result<(), String> {
    if prompt.is_some_and(|value| value.chars().count() > MAX_PROMPT_CHARS) {
        return Err(format!("prompt exceeds {MAX_PROMPT_CHARS} characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_helpers_and_json_roundtrip() {
        let plain: KeytermEntry = serde_json::from_str(r#""CBT""#).unwrap();
        assert_eq!(plain, KeytermEntry::Plain("CBT".into()));
        assert_eq!(plain.canonical(), "CBT");
        assert_eq!(plain.variants(), vec!["CBT".to_string()]);

        let group = KeytermEntry::Group {
            keys: vec!["CBT".into(), "cognitive behavioural therapy".into()],
        };
        let json = serde_json::to_string(&group).unwrap();
        assert_eq!(json, r#"{"keys":["CBT","cognitive behavioural therapy"]}"#);
        let back: KeytermEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, group);
        assert!(
            serde_json::from_str::<KeytermEntry>(r#"{"keys":["CBT"],"extra":true}"#).is_err(),
            "unknown group fields must be rejected"
        );
        assert_eq!(back.canonical(), "cognitive behavioural therapy");
        assert_eq!(
            back.variants(),
            vec![
                "CBT".to_string(),
                "cognitive behavioural therapy".to_string()
            ]
        );
    }

    #[test]
    fn validation_limits_do_not_echo_patient_data() {
        let secret = "secret-term";
        let too_long = vec![KeytermEntry::Plain(secret.repeat(20))];
        let error = validate_keyterms(&too_long).unwrap_err();
        assert!(error.contains("spelling exceeds"));
        assert!(!error.contains(secret));

        let too_many = vec![KeytermEntry::Plain("x".into()); MAX_KEYTERMS + 1];
        assert!(validate_keyterms(&too_many).is_err());

        let too_total = vec![KeytermEntry::Plain("a".repeat(MAX_KEYTERM_CHARS)); MAX_KEYTERMS];
        assert!(validate_keyterms(&too_total).is_err());

        let error = validate_prompt(Some(&secret.repeat(100))).unwrap_err();
        assert!(error.contains("prompt exceeds"));
        assert!(!error.contains(secret));
        assert!(validate_prompt(Some(&"x".repeat(MAX_PROMPT_CHARS))).is_ok());
        assert!(validate_keyterms(&[]).is_ok());
        assert!(validate_keyterms(&[KeytermEntry::Group { keys: vec![] }]).is_err());
    }
}
