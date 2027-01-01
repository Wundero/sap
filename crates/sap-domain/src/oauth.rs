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
    /// Temporary AWS IAM role credentials verified through STS.
    AwsRole,
}

impl OAuthClientKind {
    /// Returns the database value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::PrivateKeyJwt => "private_key_jwt",
            Self::Workload => "workload",
            Self::AwsRole => "aws_role",
        }
    }

    /// Parses a stored client kind.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "secret" => Some(Self::Secret),
            "private_key_jwt" => Some(Self::PrivateKeyJwt),
            "workload" => Some(Self::Workload),
            "aws_role" => Some(Self::AwsRole),
            _ => None,
        }
    }
}

/// How an OAuth client was registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OAuthClientRegistrationSource {
    /// Created through the admin or tenant management API.
    Management,
    /// Created through RFC 7591 dynamic client registration.
    Rfc7591,
    /// Approved from a client ID metadata document URL.
    MetadataDocument,
}

impl OAuthClientRegistrationSource {
    /// Returns the database value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Management => "management",
            Self::Rfc7591 => "rfc7591",
            Self::MetadataDocument => "metadata_document",
        }
    }

    /// Parses a stored registration source.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "management" => Some(Self::Management),
            "rfc7591" => Some(Self::Rfc7591),
            "metadata_document" => Some(Self::MetadataDocument),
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

/// Supported AWS partitions for IAM role ARNs and STS endpoints.
pub const AWS_PARTITIONS: &[&str] = &[
    "aws",
    "aws-cn",
    "aws-us-gov",
    "aws-iso",
    "aws-iso-b",
    "aws-iso-e",
    "aws-iso-f",
];

fn valid_iam_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment.len() <= 256
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "+=,.@_-".contains(ch))
}

/// A validated, exact AWS IAM role ARN.
///
/// Paths are accepted in configuration but STS `assumed-role` ARNs omit the path,
/// so matching uses the partition, account, and role name (role names are unique
/// inside an account).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsRoleArn {
    /// AWS partition such as `aws`, `aws-cn`, or `aws-us-gov`.
    pub partition: String,
    /// Twelve-digit AWS account id.
    pub account: String,
    /// IAM role name (the final resource segment).
    pub role_name: String,
}

impl AwsRoleArn {
    /// Parses and validates an exact IAM role ARN. Wildcards are never accepted.
    pub fn parse(value: &str) -> Result<Self, String> {
        if value.is_empty() || value.len() > 2048 {
            return Err("AWS role ARN must contain 1 to 2048 characters".into());
        }
        if value.chars().any(char::is_control)
            || value.chars().any(char::is_whitespace)
            || value.contains('*')
            || value.contains('?')
        {
            return Err("AWS role ARN must be an exact ARN without wildcards".into());
        }
        let parts: Vec<&str> = value.split(':').collect();
        if parts.len() != 6 || parts[0] != "arn" {
            return Err("AWS role ARN must start with arn:".into());
        }
        let partition = parts[1];
        if !AWS_PARTITIONS.contains(&partition) {
            return Err(format!("unsupported AWS partition: {partition}"));
        }
        if parts[2] != "iam" {
            return Err("AWS role ARN service must be iam".into());
        }
        if !parts[3].is_empty() {
            return Err("AWS role ARN must not include a region".into());
        }
        let account = parts[4];
        if account.len() != 12 || !account.chars().all(|ch| ch.is_ascii_digit()) {
            return Err("AWS role ARN account must be 12 digits".into());
        }
        let resource = parts[5]
            .strip_prefix("role/")
            .ok_or_else(|| "AWS role ARN resource must be role/<name>".to_owned())?;
        let segments: Vec<&str> = resource.split('/').collect();
        if segments.iter().any(|segment| !valid_iam_segment(segment)) {
            return Err("AWS role ARN contains an invalid role path or name".into());
        }
        let role_name = segments
            .last()
            .copied()
            .ok_or_else(|| "AWS role ARN is missing a role name".to_owned())?;
        if role_name.len() > 64 {
            return Err("AWS role name must be at most 64 characters".into());
        }
        Ok(Self {
            partition: partition.to_owned(),
            account: account.to_owned(),
            role_name: role_name.to_owned(),
        })
    }

    /// Returns the configured role's STS `assumed-role` ARN prefix.
    #[must_use]
    pub fn assumed_role_prefix(&self) -> String {
        format!(
            "arn:{}:sts::{}:assumed-role/{}/",
            self.partition, self.account, self.role_name
        )
    }

    /// Verifies that an STS `GetCallerIdentity` ARN belongs to this exact role.
    ///
    /// The role session name may vary; partition, account, and role name must match.
    pub fn matches_assumed_role(&self, assumed: &str) -> Result<(), String> {
        if assumed.len() > 2048 || assumed.chars().any(char::is_control) {
            return Err("AWS STS caller ARN is invalid".into());
        }
        let parts: Vec<&str> = assumed.split(':').collect();
        if parts.len() != 6 || parts[0] != "arn" || parts[2] != "sts" || !parts[3].is_empty() {
            return Err("AWS STS caller is not an assumed-role session".into());
        }
        if parts[1] != self.partition || parts[4] != self.account {
            return Err("AWS STS caller partition or account does not match the role".into());
        }
        let resource = parts[5]
            .strip_prefix("assumed-role/")
            .ok_or_else(|| "AWS STS caller is not an assumed-role session".to_owned())?;
        let segments: Vec<&str> = resource.split('/').collect();
        if segments.len() != 2 {
            return Err("AWS STS assumed-role ARN is malformed".into());
        }
        if segments[0] != self.role_name {
            return Err("AWS STS caller role does not match the configured role".into());
        }
        if segments[1].is_empty()
            || segments[1].len() > 64
            || !segments[1]
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "+=,.@_-".contains(ch))
        {
            return Err("AWS STS role session name is invalid".into());
        }
        Ok(())
    }
}

/// Validates an exact AWS IAM role ARN for admin configuration.
pub fn validate_aws_role_arn(value: &str) -> Result<(), String> {
    AwsRoleArn::parse(value).map(|_| ())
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

    #[test]
    fn aws_role_arns_are_exact_and_map_assumed_role_sessions() {
        for valid in [
            "arn:aws:iam::111122223333:role/sap-app",
            "arn:aws:iam::111122223333:role/team/prod/sap-app",
            "arn:aws-cn:iam::111122223333:role/sap-app",
            "arn:aws-us-gov:iam::111122223333:role/sap-app",
            "arn:aws-iso-b:iam::111122223333:role/sap-app",
        ] {
            let parsed = AwsRoleArn::parse(valid).unwrap_or_else(|e| panic!("{valid}: {e}"));
            assert_eq!(parsed.role_name, "sap-app");
        }
        for invalid in [
            "",
            "*",
            "arn:aws:iam::111122223333:role/*",
            "arn:aws:iam::111122223333:role/sap-*",
            "arn:aws-foo:iam::111122223333:role/sap-app",
            "arn:aws:sts::111122223333:assumed-role/sap-app/session",
            "arn:aws:iam::11112222333:role/sap-app",
            "arn:aws:iam:us-east-1:111122223333:role/sap-app",
            "arn:aws:iam::111122223333:role/../sap-app",
            "arn:aws:iam::111122223333:role/team//sap-app",
            "arn:aws:iam::111122223333:user/sap-app",
            "arn:aws:iam::111122223333:role/sap app",
        ] {
            assert!(AwsRoleArn::parse(invalid).is_err(), "accepted {invalid}");
        }
        let role = AwsRoleArn::parse("arn:aws:iam::111122223333:role/team/sap-app").unwrap();
        assert_eq!(
            role.assumed_role_prefix(),
            "arn:aws:sts::111122223333:assumed-role/sap-app/"
        );
        assert!(
            role.matches_assumed_role(
                "arn:aws:sts::111122223333:assumed-role/sap-app/worker-session-1"
            )
            .is_ok()
        );
        for wrong in [
            "arn:aws:sts::111122223333:assumed-role/other/session",
            "arn:aws:sts::999999999999:assumed-role/sap-app/session",
            "arn:aws-cn:sts::111122223333:assumed-role/sap-app/session",
            "arn:aws:iam::111122223333:user/sap-app",
            "arn:aws:sts::111122223333:assumed-role/sap-app/bad/session",
            "arn:aws:sts::111122223333:assumed-role/sap-app/",
        ] {
            assert!(
                role.matches_assumed_role(wrong).is_err(),
                "accepted {wrong}"
            );
        }
    }
}
