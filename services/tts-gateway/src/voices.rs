//! Per-tier voice preset catalog.

use figment::Figment;
use figment::providers::{Format, Toml};
use serde::Deserialize;

/// Model tier a synthesis request is routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Primary tier (Qwen3-TTS CustomVoice presets).
    Primary,
    /// Fallback tier (Chatterbox presets).
    Fallback,
}

/// A single voice preset mapping a stable id to per-tier preset names.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct VoiceEntry {
    /// Stable voice id exposed by the gateway API.
    pub id: String,
    /// Preset name on the primary tier.
    pub primary: String,
    /// Preset name on the fallback tier.
    pub fallback: String,
}

/// The voice catalog: a list of [`VoiceEntry`] presets.
#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
pub struct VoiceCatalog {
    /// Voice preset entries.
    pub voices: Vec<VoiceEntry>,
}

/// Errors from loading or resolving the voice catalog.
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    /// The requested voice id is not in the catalog.
    #[error("unknown voice id: {0}")]
    UnknownVoice(String),
    /// The catalog file failed to parse.
    #[error("invalid voices config: {0}")]
    Parse(String),
    /// The catalog file failed to read.
    #[error("failed to read voices config: {0}")]
    Io(String),
}

impl VoiceCatalog {
    /// Parse a catalog from a TOML string.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceError::Parse`] when the TOML is malformed or does not
    /// match the expected schema.
    pub fn from_toml_str(s: &str) -> Result<Self, VoiceError> {
        Figment::new()
            .merge(Toml::string(s))
            .extract::<Self>()
            .map_err(|e| VoiceError::Parse(e.to_string()))
    }

    /// Load a catalog from `path`, falling back to [`Self::placeholder`] when
    /// the file is absent.
    ///
    /// # Errors
    ///
    /// Returns [`VoiceError::Io`] when the file exists but cannot be read, and
    /// [`VoiceError::Parse`] when it cannot be parsed.
    pub fn load(path: &str) -> Result<Self, VoiceError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::from_toml_str(&s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::placeholder()),
            Err(e) => Err(VoiceError::Io(e.to_string())),
        }
    }

    /// Build the placeholder catalog (three agent voices).
    #[must_use]
    pub fn placeholder() -> Self {
        Self {
            voices: vec![
                VoiceEntry {
                    id: "agent-default".into(),
                    primary: "aiden".into(),
                    fallback: "chatterbox-neutral".into(),
                },
                VoiceEntry {
                    id: "agent-warm".into(),
                    primary: "serena".into(),
                    fallback: "chatterbox-warm".into(),
                },
                VoiceEntry {
                    id: "agent-calm".into(),
                    primary: "dylan".into(),
                    fallback: "chatterbox-calm".into(),
                },
            ],
        }
    }

    /// Resolve a voice id to the preset name for the given [`Tier`].
    ///
    /// # Errors
    ///
    /// Returns [`VoiceError::UnknownVoice`] when the id is not in the catalog.
    pub fn resolve(&self, id: &str, tier: Tier) -> Result<&str, VoiceError> {
        self.voices
            .iter()
            .find(|v| v.id == id)
            .map(|v| match tier {
                Tier::Primary => v.primary.as_str(),
                Tier::Fallback => v.fallback.as_str(),
            })
            .ok_or_else(|| VoiceError::UnknownVoice(id.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACEHOLDER_TOML: &str = r#"
[[voices]]
id = "agent-default"
primary = "aiden"
fallback = "chatterbox-neutral"

[[voices]]
id = "agent-warm"
primary = "serena"
fallback = "chatterbox-warm"

[[voices]]
id = "agent-calm"
primary = "dylan"
fallback = "chatterbox-calm"
"#;

    #[test]
    fn from_toml_round_trips() {
        let catalog = VoiceCatalog::from_toml_str(PLACEHOLDER_TOML).unwrap();
        assert_eq!(catalog.voices.len(), 3);
        assert_eq!(
            catalog.resolve("agent-default", Tier::Primary).unwrap(),
            "aiden"
        );
        assert_eq!(
            catalog.resolve("agent-warm", Tier::Fallback).unwrap(),
            "chatterbox-warm"
        );
    }

    #[test]
    fn resolve_known_id_per_tier() {
        let catalog = VoiceCatalog::placeholder();
        assert_eq!(
            catalog.resolve("agent-default", Tier::Primary).unwrap(),
            "aiden"
        );
        assert_eq!(
            catalog.resolve("agent-default", Tier::Fallback).unwrap(),
            "chatterbox-neutral"
        );
        assert_eq!(
            catalog.resolve("agent-warm", Tier::Primary).unwrap(),
            "serena"
        );
        assert_eq!(
            catalog.resolve("agent-warm", Tier::Fallback).unwrap(),
            "chatterbox-warm"
        );
        assert_eq!(
            catalog.resolve("agent-calm", Tier::Primary).unwrap(),
            "dylan"
        );
        assert_eq!(
            catalog.resolve("agent-calm", Tier::Fallback).unwrap(),
            "chatterbox-calm"
        );
    }

    #[test]
    fn resolve_unknown_id_errors() {
        let catalog = VoiceCatalog::placeholder();
        let err = catalog.resolve("nope", Tier::Primary).unwrap_err();
        assert!(matches!(err, VoiceError::UnknownVoice(ref v) if v == "nope"));
    }

    #[test]
    fn placeholder_matches_toml() {
        let placeholder = VoiceCatalog::placeholder();
        let parsed = VoiceCatalog::from_toml_str(PLACEHOLDER_TOML).unwrap();
        assert_eq!(placeholder, parsed);
    }

    #[test]
    fn load_missing_file_returns_placeholder() {
        let catalog = VoiceCatalog::load("/nonexistent/voices.toml").unwrap();
        assert_eq!(catalog, VoiceCatalog::placeholder());
    }
}
