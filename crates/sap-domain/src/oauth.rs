//! OAuth client-credentials client types and workload trust validation.

use serde::{Deserialize, Serialize};

/// Lifetime of issued OAuth access tokens in seconds (15 minutes).
pub const OAUTH_ACCESS_TOKEN_TTL_SECONDS: i64 = 900;

/// Asymmetric JWT algorithms accepted for client assertions and workload tokens.
pub const SUPPORTED_OAUTH_ALGORITHMS: &[&str] = &[
    "RS256", "RS384", "RS512", "ES256", "ES384", "PS256", "PS384", "PS512", "EdDSA",
];

/// How an OAuth client authenticates to the token endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OAuthClientKind {
    /// Shared client secret using `client_secret_basic` or `client_secret_post`.
    Secret,
    /// Signed `private_key_jwt` client assertion using a registered JWK or JWKS URL.
    PrivateKeyJwt,
    /// Signed OIDC token from a trusted workload issuer.
    Workload,
}

impl OAuthClientKind {
    /// Returns the database value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::PrivateKeyJwt => "private_key_jwt",
            Self::Workload => "workload",
        }
    }

    /// Parses a stored client kind.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "secret" => Some(Self::Secret),
            "private_key_jwt" => Some(Self::PrivateKeyJwt),
            "workload" => Some(Self::Workload),
            _ => None,
        }
    }
}

/// Returns whether `alg` is an allowed asymmetric signing algorithm.
#[must_use]
pub fn validate_oauth_algorithm(alg: &str) -> bool {
    SUPPORTED_OAUTH_ALGORITHMS.contains(&alg)
}

/// Validates a workload subject pattern.
///
/// Exact subjects are accepted. Patterns may use `*` as a wildcard, but a wildcard
/// pattern must contain a literal segment after the leading provider/scheme prefix so
/// it cannot be left open to every repository or account (for example `repo:*/*` is
/// rejected, while `repo:octo-org/octo-repo:*` is accepted).
pub fn validate_subject_pattern(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() || pattern.len() > 512 {
        return Err("subject pattern must contain 1 to 512 characters".into());
    }
    if pattern.chars().any(char::is_control) {
        return Err("subject pattern must not contain control characters".into());
    }
    if !pattern.contains('*') {
        return Ok(());
    }
    let segments: Vec<&str> = pattern
        .split([':', '/', ' ', '\t'])
        .filter(|segment| !segment.is_empty())
        .collect();
    let has_specific_segment = segments.iter().skip(1).any(|segment| {
        !segment.contains('*')
            && segment
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .count()
                >= 2
    });
    if !has_specific_segment {
        return Err(
            "wildcard subject pattern must include a literal repository, account, or subject segment"
                .into(),
        );
    }
    let literal_alnum = pattern
        .chars()
        .filter(|ch| *ch != '*' && ch.is_ascii_alphanumeric())
        .count();
    if literal_alnum < 4 {
        return Err("subject pattern is too broad".into());
    }
    Ok(())
}

/// Matches a workload subject against a validated pattern where `*` matches any sequence.
#[must_use]
pub fn subject_matches(pattern: &str, subject: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let subject: Vec<char> = subject.chars().collect();
    let (mut p, mut s) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while s < subject.len() {
        if p < pattern.len() && pattern[p] == subject[s] {
            p += 1;
            s += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            mark = s;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            mark += 1;
            s = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_patterns_reject_open_wildcards_and_match_exact_and_globs() {
        for open in ["", "*", "**", "repo:*", "repo:*/*", "user:*", "*:*"] {
            assert!(
                validate_subject_pattern(open).is_err(),
                "open pattern accepted: {open}"
            );
        }
        for safe in [
            "repo:octo-org/octo-repo:environment:prod",
            "repo:octo-org/octo-repo:*",
            "https://github.com/octo-org/octo-repo",
            "subject-1",
        ] {
            assert!(validate_subject_pattern(safe).is_ok(), "rejected {safe}");
        }
        assert!(subject_matches("repo:octo-org/*", "repo:octo-org/app"));
        assert!(!subject_matches("repo:octo-org/*", "repo:other/app"));
        assert!(subject_matches("exact", "exact"));
        assert!(!subject_matches("exact", "exact2"));
    }

    #[test]
    fn only_asymmetric_algorithms_are_supported() {
        assert!(validate_oauth_algorithm("RS256"));
        assert!(!validate_oauth_algorithm("HS256"));
        assert!(!validate_oauth_algorithm("none"));
    }
}
