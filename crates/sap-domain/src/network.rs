//! Network destination classification and metering vocabulary.

use serde::{Deserialize, Serialize};

/// Network destination class used by later storage and egress costing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkClass {
    /// Traffic to or from the public internet.
    #[default]
    Internet,
    /// Traffic to a destination in the configured same region.
    SameRegion,
    /// Traffic to a destination in a different cloud region.
    OtherRegion,
}

impl NetworkClass {
    /// Stable wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internet => "internet",
            Self::SameRegion => "same_region",
            Self::OtherRegion => "other_region",
        }
    }

    /// Parses a stored class string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "internet" => Some(Self::Internet),
            "same_region" => Some(Self::SameRegion),
            "other_region" => Some(Self::OtherRegion),
            _ => None,
        }
    }
}

/// Network traffic direction relative to the SAP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkDirection {
    /// Bytes received by the server (uploads, downloads from storage, model responses).
    In,
    /// Bytes sent by the server (downloads to clients, model requests, webhooks).
    Out,
}

impl NetworkDirection {
    /// Stable wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
        }
    }
}

/// Object-storage request kind priced separately by S3-compatible providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectRequestKind {
    /// PUT, multipart create/part/complete, or DELETE request.
    Write,
    /// GET or HEAD request.
    Read,
    /// LIST request.
    List,
}

impl ObjectRequestKind {
    /// Stable wire and database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Read => "read",
            Self::List => "list",
        }
    }

    /// Parses a stored request kind.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "write" => Some(Self::Write),
            "read" => Some(Self::Read),
            "list" => Some(Self::List),
            _ => None,
        }
    }
}

/// Configurable destination classifier for network bytes.
///
/// Same-region hosts, the configured cloud region, loopback/private hosts and
/// AWS-style regional hosts are classified deterministically. Everything else is
/// internet traffic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkClassifier {
    /// The region this deployment runs in (for example `us-east-1`).
    pub region: Option<String>,
    /// Hosts or suffixes explicitly treated as same-region (for example an internal object store).
    pub same_region_hosts: Vec<String>,
    /// Network class used for client uploads/downloads when no better information exists.
    pub client_class: NetworkClass,
}

impl NetworkClassifier {
    /// Creates a classifier from a region and explicit same-region hosts.
    #[must_use]
    pub fn new(region: Option<String>, mut same_region_hosts: Vec<String>) -> Self {
        same_region_hosts = same_region_hosts
            .into_iter()
            .map(|host| host.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        Self {
            region: region
                .map(|region| region.trim().to_ascii_lowercase())
                .filter(|region| !region.is_empty()),
            same_region_hosts,
            client_class: NetworkClass::Internet,
        }
    }

    /// Overrides the network class used for client-facing traffic.
    #[must_use]
    pub fn with_client_class(mut self, class: NetworkClass) -> Self {
        self.client_class = class;
        self
    }

    /// Parses a client network class string.
    pub fn set_client_class_from_str(&mut self, value: &str) -> Result<(), String> {
        self.client_class = NetworkClass::parse(&value.trim().to_ascii_lowercase())
            .ok_or_else(|| format!("unknown network class '{value}'"))?;
        Ok(())
    }

    /// Classifies a URL or host string.
    #[must_use]
    pub fn classify_url(&self, value: &str) -> NetworkClass {
        let host = extract_host(value);
        self.classify_host(&host)
    }

    /// Classifies a host name or IP literal.
    #[must_use]
    pub fn classify_host(&self, host: &str) -> NetworkClass {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return NetworkClass::Internet;
        }
        let bare_host = host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(&host);
        let is_ip = bare_host.parse::<std::net::IpAddr>().ok();
        if let Some(ip) = is_ip {
            if is_local_ip(ip) {
                return NetworkClass::SameRegion;
            }
            return NetworkClass::Internet;
        }
        if is_local_hostname(&host) {
            return NetworkClass::SameRegion;
        }
        if self
            .same_region_hosts
            .iter()
            .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
        {
            return NetworkClass::SameRegion;
        }
        if let Some(host_region) = aws_region_in_host(&host) {
            return match self.region.as_deref() {
                Some(region) if region == host_region => NetworkClass::SameRegion,
                _ => NetworkClass::OtherRegion,
            };
        }
        NetworkClass::Internet
    }
}

fn extract_host(value: &str) -> String {
    let trimmed = value.trim();
    if let Ok(host) = reqwest_url_host(trimmed) {
        return host;
    }
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, rest)| rest);
    if let Some(rest) = host_port.strip_prefix('[') {
        return rest
            .split_once(']')
            .map_or(host_port.to_owned(), |(host, _)| host.to_owned());
    }
    host_port
        .split_once(':')
        .map_or(host_port, |(host, _)| host)
        .to_owned()
}

/// Minimal URL authority parser without pulling a URL crate into the domain.
fn reqwest_url_host(value: &str) -> Result<String, ()> {
    let (scheme, rest) = value.split_once("://").ok_or(())?;
    if scheme.is_empty() {
        return Err(());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if authority.is_empty() {
        return Err(());
    }
    if let Some(rest) = authority.strip_prefix('[') {
        return rest
            .split_once(']')
            .map(|(host, _)| host.to_owned())
            .ok_or(());
    }
    Ok(authority
        .split_once(':')
        .map_or(authority, |(host, _)| host)
        .to_owned())
}

fn is_local_hostname(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || !host.contains('.')
}

fn is_local_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
        }
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| is_local_ip(std::net::IpAddr::V4(mapped)))
        }
    }
}

/// Finds a standard cloud region token (`us-east-1`, `eu-west-2`, ...) in a hostname.
fn aws_region_in_host(host: &str) -> Option<&str> {
    const PREFIXES: &[&str] = &["af", "ap", "ca", "eu", "il", "me", "mx", "sa", "us"];
    const DIRECTIONS: &[&str] = &[
        "central",
        "east",
        "north",
        "northeast",
        "northwest",
        "south",
        "southeast",
        "southwest",
        "west",
    ];
    let bytes = host.as_bytes();
    for (index, _) in host.match_indices('-') {
        // Find the start of the `prefix-direction-number` token.
        let mut prefix_start = index;
        while prefix_start > 0 && bytes[prefix_start - 1].is_ascii_alphanumeric() {
            prefix_start -= 1;
        }
        let prefix = &host[prefix_start..index];
        if !PREFIXES.contains(&prefix) {
            continue;
        }
        let rest = &host[index + 1..];
        let Some(direction_len) = DIRECTIONS
            .iter()
            .filter(|direction| {
                rest.starts_with(**direction) && rest.as_bytes().get(direction.len()) == Some(&b'-')
            })
            .map(|direction| direction.len())
            .max()
        else {
            continue;
        };
        let digit = rest.as_bytes().get(direction_len + 1).copied()?;
        if !digit.is_ascii_digit() {
            continue;
        }
        let end = index + 1 + direction_len + 1 + 1;
        return Some(&host[prefix_start..end]);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_internet_same_region_other_region_and_local() {
        let classifier = NetworkClassifier::new(
            Some("us-east-1".into()),
            vec!["storage.internal.example".into()],
        );
        assert_eq!(
            classifier.classify_url("https://s3.us-east-1.amazonaws.com/bucket"),
            NetworkClass::SameRegion
        );
        assert_eq!(
            classifier.classify_url("https://s3.eu-west-1.amazonaws.com/bucket"),
            NetworkClass::OtherRegion
        );
        assert_eq!(
            classifier.classify_url("https://api.example.com/v1"),
            NetworkClass::Internet
        );
        assert_eq!(
            classifier.classify_url("https://storage.internal.example/key"),
            NetworkClass::SameRegion
        );
        assert_eq!(
            classifier.classify_url("http://127.0.0.1:9000/bucket"),
            NetworkClass::SameRegion
        );
        assert_eq!(
            classifier.classify_url("http://onnx-whisper:8081"),
            NetworkClass::SameRegion
        );
    }

    #[test]
    fn client_class_is_configurable() {
        let classifier = NetworkClassifier::new(Some("us-west-2".into()), vec![])
            .with_client_class(NetworkClass::SameRegion);
        assert_eq!(classifier.client_class, NetworkClass::SameRegion);
        assert_eq!(
            classifier.classify_url("https://example.org/blob"),
            NetworkClass::Internet
        );
    }
}
