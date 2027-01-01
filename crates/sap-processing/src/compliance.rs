//! Compliance levels, retention/residency qualifiers, and session overrides.
//!
//! A deployment chooses a default compliance level and a hard ceiling (the loosest
//! level any session may request). Each model manifest declares the level at which
//! its backend may receive data plus whether it retains data or processes it with
//! foreign residency. Sessions may always tighten those requirements; loosening
//! them is resolved here and must be authorised by the server with the
//! `compliance:override` permission.

use serde::{Deserialize, Serialize};

/// Data handling level for a session or model backend, ordered from strictest to
/// loosest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceLevel {
    /// In-process or node-local processing only.
    Local,
    /// Self-hosted/operator-controlled processing with no third party.
    Private,
    /// A third party covered by a business associate agreement (BAA).
    Baa,
    /// No additional handling restrictions.
    Open,
}

impl ComplianceLevel {
    /// Lower-case level name used in configuration, API payloads and errors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Private => "private",
            Self::Baa => "baa",
            Self::Open => "open",
        }
    }

    /// Parses a case-insensitive level name.
    pub fn parse(value: &str) -> Result<Self, ComplianceError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" => Ok(Self::Local),
            "private" => Ok(Self::Private),
            "baa" => Ok(Self::Baa),
            "open" => Ok(Self::Open),
            other => Err(ComplianceError(format!(
                "unknown compliance level '{other}'; expected local, private, baa, or open"
            ))),
        }
    }
}

impl std::fmt::Display for ComplianceLevel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Effective compliance constraints applied to a session or job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ComplianceRequirements {
    /// Loosest backend level permitted by this session.
    pub level: ComplianceLevel,
    /// When true, a backend that retains input or output beyond the request is rejected.
    pub zero_retention: bool,
    /// When false, a backend that processes or stores data outside the local jurisdiction is rejected.
    pub allow_foreign_residency: bool,
}

impl ComplianceRequirements {
    /// Default retention and residency qualifiers implied by a compliance level.
    #[must_use]
    pub const fn for_level(level: ComplianceLevel) -> Self {
        match level {
            ComplianceLevel::Local | ComplianceLevel::Private => Self {
                level,
                zero_retention: true,
                allow_foreign_residency: false,
            },
            ComplianceLevel::Baa => Self {
                level,
                zero_retention: false,
                allow_foreign_residency: false,
            },
            ComplianceLevel::Open => Self {
                level,
                zero_retention: false,
                allow_foreign_residency: true,
            },
        }
    }

    /// Returns whether `self` is strictly or equally stricter than `baseline`.
    #[must_use]
    pub fn is_tightening_from(&self, baseline: &Self) -> bool {
        self.level <= baseline.level
            && (!self.zero_retention || baseline.zero_retention)
            && (!self.allow_foreign_residency || baseline.allow_foreign_residency)
    }

    /// Returns whether `self` permits looser handling than `baseline`.
    #[must_use]
    pub fn is_looser_than(&self, baseline: &Self) -> bool {
        self.level > baseline.level
            || (baseline.zero_retention && !self.zero_retention)
            || (self.allow_foreign_residency && !baseline.allow_foreign_residency)
    }

    /// Checks one backend profile and explains the first denial.
    pub fn permits(&self, profile: &ModelCompliance) -> Result<(), String> {
        if profile.level > self.level {
            return Err(format!(
                "backend compliance level '{}' is looser than the session's '{}' level",
                profile.level, self.level
            ));
        }
        if self.zero_retention && !profile.zero_retention {
            return Err(format!(
                "backend '{}' retains data but the session requires zero retention",
                profile.level
            ));
        }
        if !self.allow_foreign_residency && profile.foreign_residency {
            return Err(format!(
                "backend '{}' allows foreign residency but the session forbids it",
                profile.level
            ));
        }
        Ok(())
    }
}

/// Data categories covered by compliance enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceData {
    /// Raw or encoded audio.
    Audio,
    /// Draft or keyterm hints supplied to transcription.
    Hints,
    /// Transcript text and word timings.
    Transcripts,
    /// Speaker or text embeddings.
    Embeddings,
    /// Transcript rescoring models.
    Rescorers,
    /// Shadow evaluation models.
    ShadowModels,
}

/// Backend data-handling profile resolved from a manifest declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelCompliance {
    /// Backend compliance level.
    pub level: ComplianceLevel,
    /// Whether the backend promises not to retain input or output beyond the request.
    pub zero_retention: bool,
    /// Whether the backend may process or store data outside the local jurisdiction.
    pub foreign_residency: bool,
}

impl ModelCompliance {
    /// Conservative profile for a remote endpoint whose handling is unknown.
    #[must_use]
    pub const fn unknown_remote() -> Self {
        Self {
            level: ComplianceLevel::Open,
            zero_retention: false,
            foreign_residency: true,
        }
    }

    /// Profile for local native or ONNX inference.
    #[must_use]
    pub const fn local() -> Self {
        Self {
            level: ComplianceLevel::Local,
            zero_retention: true,
            foreign_residency: false,
        }
    }

    /// Checks this profile for one data category under `requirements`.
    pub fn check(
        &self,
        requirements: &ComplianceRequirements,
        _data: ComplianceData,
    ) -> Result<(), String> {
        requirements.permits(self)
    }
}

/// Optional `[compliance]` declaration in a model manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComplianceDeclaration {
    /// Backend compliance level; defaults to local for in-process backends and open for remote ones.
    #[serde(default)]
    pub level: Option<ComplianceLevel>,
    /// Whether the backend promises zero retention; defaults to true only for local in-process backends.
    #[serde(default)]
    pub zero_retention: Option<bool>,
    /// Whether the backend may process data outside local jurisdiction; defaults to true for remote backends.
    #[serde(default)]
    pub foreign_residency: Option<bool>,
}

impl ComplianceDeclaration {
    /// Resolves the declaration against the backend kind.
    #[must_use]
    pub fn resolve(self, backend: crate::registry::BackendKind) -> ModelCompliance {
        let in_process = matches!(
            backend,
            crate::registry::BackendKind::Native
                | crate::registry::BackendKind::Onnx
                | crate::registry::BackendKind::TranscribeCpp
        );
        let level = self.level.unwrap_or(if in_process {
            ComplianceLevel::Local
        } else {
            ComplianceLevel::Open
        });
        let local = level == ComplianceLevel::Local;
        ModelCompliance {
            level,
            zero_retention: self.zero_retention.unwrap_or(local),
            foreign_residency: self.foreign_residency.unwrap_or(!local),
        }
    }
}

/// Per-session or per-job compliance request carried in `policy.compliance`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComplianceRequest {
    /// Requested compliance level.
    #[serde(default)]
    pub level: Option<ComplianceLevel>,
    /// Override the level's default zero-retention qualifier.
    #[serde(default)]
    pub zero_retention: Option<bool>,
    /// Override the level's default foreign-residency qualifier.
    #[serde(default)]
    pub allow_foreign_residency: Option<bool>,
    /// Reason for loosening compliance above the deployment default.
    #[serde(default)]
    pub reason: Option<String>,
    /// Server-written marker accepted so an echoed effective policy can be resubmitted; ignored on input.
    #[serde(default)]
    pub overridden: Option<bool>,
}

/// Compliance input accepting either a shorthand level string or a request object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ComplianceInput {
    /// Shorthand level name.
    Level(ComplianceLevel),
    /// Full request with qualifiers and optional override reason.
    Request(ComplianceRequest),
}

impl ComplianceInput {
    /// Converts the input into a request.
    #[must_use]
    pub fn into_request(self) -> ComplianceRequest {
        match self {
            Self::Level(level) => ComplianceRequest {
                level: Some(level),
                ..ComplianceRequest::default()
            },
            Self::Request(request) => request,
        }
    }
}

/// Deployment-wide default and ceiling for session compliance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeploymentCompliance {
    /// Compliance level used when a session does not request one.
    pub default_level: ComplianceLevel,
    /// Loosest level any session may request, even with an override.
    pub loosest_level: ComplianceLevel,
    /// Whether loosening above the default requires a non-empty reason.
    pub require_override_reason: bool,
}

impl Default for DeploymentCompliance {
    fn default() -> Self {
        Self {
            default_level: ComplianceLevel::Open,
            loosest_level: ComplianceLevel::Open,
            require_override_reason: false,
        }
    }
}

/// Resolved session compliance and whether it loosened the deployment default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComplianceResolution {
    /// Effective constraints to store and enforce.
    pub requirements: ComplianceRequirements,
    /// Whether authorisation with `compliance:override` is required.
    pub loosened: bool,
    /// Trimmed override reason, when supplied.
    pub reason: Option<String>,
}

/// Human-readable compliance policy error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ComplianceError(pub String);

impl DeploymentCompliance {
    /// Returns the requirements used when a request specifies no compliance.
    #[must_use]
    pub const fn default_requirements(&self) -> ComplianceRequirements {
        ComplianceRequirements::for_level(self.default_level)
    }

    /// Resolves a request against the deployment default and ceiling.
    pub fn resolve(
        &self,
        request: Option<&ComplianceRequest>,
    ) -> Result<ComplianceResolution, ComplianceError> {
        if self.default_level > self.loosest_level {
            return Err(ComplianceError(format!(
                "compliance default level '{}' is looser than the loosest allowed level '{}'",
                self.default_level, self.loosest_level
            )));
        }
        let baseline = self.default_requirements();
        let level = request
            .and_then(|request| request.level)
            .unwrap_or(self.default_level);
        if level > self.loosest_level {
            return Err(ComplianceError(format!(
                "requested compliance level '{level}' is looser than the loosest allowed level '{}'",
                self.loosest_level
            )));
        }
        let preset = ComplianceRequirements::for_level(level);
        let requirements = ComplianceRequirements {
            level,
            zero_retention: request
                .and_then(|request| request.zero_retention)
                .unwrap_or(preset.zero_retention),
            allow_foreign_residency: request
                .and_then(|request| request.allow_foreign_residency)
                .unwrap_or(preset.allow_foreign_residency),
        };
        let ceiling = ComplianceRequirements::for_level(self.loosest_level);
        if requirements.is_looser_than(&ceiling) {
            return Err(ComplianceError(format!(
                "requested compliance requirements are looser than the loosest allowed level '{}'",
                self.loosest_level
            )));
        }
        let loosened = requirements.is_looser_than(&baseline);
        let reason = request
            .and_then(|request| request.reason.as_deref())
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned);
        if loosened && self.require_override_reason && reason.is_none() {
            return Err(ComplianceError(
                "loosening the session compliance level requires a reason".into(),
            ));
        }
        Ok(ComplianceResolution {
            requirements,
            loosened,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_ordered_and_parse_case_insensitively() {
        assert!(ComplianceLevel::Local < ComplianceLevel::Private);
        assert!(ComplianceLevel::Private < ComplianceLevel::Baa);
        assert!(ComplianceLevel::Baa < ComplianceLevel::Open);
        assert_eq!(ComplianceLevel::parse("BAA").unwrap(), ComplianceLevel::Baa);
        assert!(ComplianceLevel::parse("secret").is_err());
    }

    #[test]
    fn qualifiers_gate_retention_and_foreign_residency() {
        let private = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let clean_private = ModelCompliance {
            level: ComplianceLevel::Private,
            zero_retention: true,
            foreign_residency: false,
        };
        assert!(private.permits(&clean_private).is_ok());
        assert!(
            private
                .permits(&ModelCompliance {
                    zero_retention: false,
                    ..clean_private
                })
                .unwrap_err()
                .contains("zero retention")
        );
        assert!(
            private
                .permits(&ModelCompliance {
                    foreign_residency: true,
                    ..clean_private
                })
                .unwrap_err()
                .contains("foreign residency")
        );
        let baa = ComplianceRequirements::for_level(ComplianceLevel::Baa);
        assert!(
            baa.permits(&ModelCompliance {
                level: ComplianceLevel::Baa,
                zero_retention: false,
                foreign_residency: false,
            })
            .is_ok()
        );
        assert!(baa.permits(&clean_private).is_ok());
        assert!(
            baa.permits(&ModelCompliance {
                level: ComplianceLevel::Open,
                zero_retention: true,
                foreign_residency: false,
            })
            .unwrap_err()
            .contains("looser")
        );
    }

    #[test]
    fn declaration_defaults_are_conservative_for_remote_backends() {
        use crate::registry::BackendKind;
        let remote = ComplianceDeclaration::default().resolve(BackendKind::Sidecar);
        assert_eq!(remote, ModelCompliance::unknown_remote());
        let local = ComplianceDeclaration::default().resolve(BackendKind::Onnx);
        assert_eq!(local, ModelCompliance::local());
        let gpu_child = ComplianceDeclaration::default().resolve(BackendKind::TranscribeCpp);
        assert_eq!(gpu_child, ModelCompliance::local());
        let declared = ComplianceDeclaration {
            level: Some(ComplianceLevel::Private),
            zero_retention: Some(true),
            foreign_residency: Some(false),
        }
        .resolve(BackendKind::Sidecar);
        assert_eq!(declared.level, ComplianceLevel::Private);
        assert!(declared.zero_retention);
        assert!(!declared.foreign_residency);
    }

    #[test]
    fn session_tightening_needs_no_override_and_loosening_respects_ceiling_and_reason() {
        let deployment = DeploymentCompliance {
            default_level: ComplianceLevel::Private,
            loosest_level: ComplianceLevel::Baa,
            require_override_reason: true,
        };
        let tightened = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Local),
                ..ComplianceRequest::default()
            }))
            .unwrap();
        assert_eq!(tightened.requirements.level, ComplianceLevel::Local);
        assert!(!tightened.loosened);

        let loosened = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Baa),
                reason: Some("  support case 123  ".into()),
                ..ComplianceRequest::default()
            }))
            .unwrap();
        assert!(loosened.loosened);
        assert_eq!(loosened.reason.as_deref(), Some("support case 123"));

        let missing_reason = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Baa),
                ..ComplianceRequest::default()
            }))
            .unwrap_err();
        assert!(missing_reason.to_string().contains("requires a reason"));

        let beyond_ceiling = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Open),
                reason: Some("too far".into()),
                ..ComplianceRequest::default()
            }))
            .unwrap_err();
        assert!(beyond_ceiling.to_string().contains("loosest allowed"));

        let qualifier_loosened = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Private),
                zero_retention: Some(false),
                reason: Some("covered by contract".into()),
                ..ComplianceRequest::default()
            }))
            .unwrap();
        assert!(qualifier_loosened.loosened);
    }

    #[test]
    fn loosest_level_ceiling_rejects_looser_qualifiers() {
        let deployment = DeploymentCompliance {
            default_level: ComplianceLevel::Private,
            loosest_level: ComplianceLevel::Private,
            require_override_reason: true,
        };
        let retention = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Private),
                zero_retention: Some(false),
                reason: Some("ceiling bypass".into()),
                ..ComplianceRequest::default()
            }))
            .unwrap_err();
        assert!(retention.to_string().contains("loosest allowed"));
        let residency = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Private),
                allow_foreign_residency: Some(true),
                reason: Some("ceiling bypass".into()),
                ..ComplianceRequest::default()
            }))
            .unwrap_err();
        assert!(residency.to_string().contains("loosest allowed"));
        let tightened = deployment
            .resolve(Some(&ComplianceRequest {
                level: Some(ComplianceLevel::Local),
                ..ComplianceRequest::default()
            }))
            .unwrap();
        assert_eq!(tightened.requirements.level, ComplianceLevel::Local);
        assert!(!tightened.loosened);
    }

    #[test]
    fn shorthand_level_string_deserializes() {
        let input: ComplianceInput = serde_json::from_str("\"private\"").unwrap();
        assert_eq!(input.into_request().level, Some(ComplianceLevel::Private));
    }
}
