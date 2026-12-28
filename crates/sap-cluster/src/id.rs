//! Node and model identifiers plus peer discovery seeds.

use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

use iroh::{EndpointAddr, EndpointId, PublicKey, RelayUrl, SecretKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::error::ClusterError;

/// Stable identifier of a cluster node.
///
/// On a real iroh cluster this is the lowercase hexadecimal endpoint public key.
/// Simpler names remain usable in unit tests and pure state-machine checks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    /// Validates and creates a node identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, ClusterError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if !valid {
            return Err(ClusterError::InvalidNodeId(value));
        }
        Ok(Self(value))
    }

    /// Returns this identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Builds the identifier for an iroh endpoint public key.
    #[must_use]
    pub fn from_endpoint_id(id: EndpointId) -> Self {
        Self(id.to_string())
    }

    /// Parses this identifier as an iroh endpoint public key.
    pub fn to_endpoint_id(&self) -> Result<EndpointId, ClusterError> {
        PublicKey::from_str(&self.0)
            .map_err(|error| ClusterError::InvalidNodeId(format!("{}: {error}", self.0)))
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for NodeId {
    type Err = ClusterError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

/// One immutable model version (`id` + `version`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelKey {
    /// Model manifest id.
    pub id: String,
    /// Immutable model version.
    pub version: String,
}

impl ModelKey {
    /// Creates a model key.
    #[must_use]
    pub fn new(id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
        }
    }
}

impl fmt::Display for ModelKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}@{}", self.id, self.version)
    }
}

impl Serialize for ModelKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ModelKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        let Some((id, version)) = encoded.split_once('@') else {
            return Err(de::Error::custom(format!(
                "model key '{encoded}' must be formatted as id@version"
            )));
        };
        if id.is_empty() || version.is_empty() {
            return Err(de::Error::custom(format!(
                "model key '{encoded}' must have non-empty id and version"
            )));
        }
        Ok(Self::new(id, version))
    }
}

/// A seed peer or discovered peer used to join the gossip topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSeed {
    /// Peer endpoint identifier.
    pub node_id: NodeId,
    /// iroh addressing information, when known locally.
    pub endpoint_addr: Option<EndpointAddr>,
    /// Whether this peer was supplied as a static seed rather than discovered.
    pub static_seed: bool,
}

impl PeerSeed {
    /// Creates a peer seed from a node id and optional iroh address.
    #[must_use]
    pub fn new(node_id: NodeId, endpoint_addr: Option<EndpointAddr>, static_seed: bool) -> Self {
        Self {
            node_id,
            endpoint_addr,
            static_seed,
        }
    }

    /// Parses `node_id` or `node_id@addr[,addr...]`.
    ///
    /// An address is either a socket address (`127.0.0.1:4000`, `[::1]:4000`) or a
    /// relay URL (`https://relay.example.com`). With no address, iroh's configured
    /// address lookup resolves the endpoint id.
    pub fn parse(value: &str, static_seed: bool) -> Result<Self, ClusterError> {
        let value = value.trim();
        let invalid = |reason: &str| ClusterError::InvalidPeer {
            value: value.to_owned(),
            reason: reason.to_owned(),
        };
        if value.is_empty() {
            return Err(invalid("empty peer"));
        }
        let (node_part, addr_part) = value
            .split_once('@')
            .map_or((value, None), |parts| (parts.0, Some(parts.1)));
        let node_id = NodeId::new(node_part.trim()).map_err(|error| invalid(&error.to_string()))?;
        let public_key = node_id
            .to_endpoint_id()
            .map_err(|error| invalid(&error.to_string()))?;
        let mut endpoint_addr = EndpointAddr::new(public_key);
        if let Some(addrs) = addr_part {
            if addrs.trim().is_empty() {
                return Err(invalid("empty address list"));
            }
            for raw in addrs.split(',') {
                let raw = raw.trim();
                if let Ok(socket) = raw.parse::<SocketAddr>() {
                    endpoint_addr = endpoint_addr.with_ip_addr(socket);
                } else if let Ok(relay) = raw.parse::<RelayUrl>() {
                    endpoint_addr = endpoint_addr.with_relay_url(relay);
                } else {
                    return Err(invalid(&format!("unsupported address '{raw}'")));
                }
            }
        }
        Ok(Self {
            node_id,
            endpoint_addr: Some(endpoint_addr),
            static_seed,
        })
    }

    /// Parses a seed and requires it to be marked as a static seed.
    pub fn parse_static(value: &str) -> Result<Self, ClusterError> {
        Self::parse(value, true)
    }
}

/// Builds a node id and secret key pair for a local node.
///
/// When `encoded_key` is present it must be a hex or base32 iroh secret key; otherwise
/// a fresh key is generated for this process.
pub fn node_identity(encoded_key: Option<&str>) -> Result<(SecretKey, NodeId), ClusterError> {
    let secret = match encoded_key.map(str::trim).filter(|value| !value.is_empty()) {
        Some(encoded) => encoded
            .parse::<SecretKey>()
            .map_err(|error| ClusterError::InvalidConfig(format!("invalid node key: {error}")))?,
        None => SecretKey::generate(),
    };
    let node_id = NodeId::from_endpoint_id(secret.public());
    Ok((secret, node_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_direct_and_relay_seed_peers() {
        let secret = SecretKey::from_bytes(&[7; 32]);
        let id = secret.public().to_string();
        let bare = PeerSeed::parse_static(&id).unwrap();
        assert_eq!(bare.node_id.as_str(), id);
        assert_eq!(bare.endpoint_addr.as_ref().unwrap().ip_addrs().count(), 0);

        let direct = PeerSeed::parse_static(&format!("{id}@127.0.0.1:4000")).unwrap();
        assert_eq!(
            direct
                .endpoint_addr
                .as_ref()
                .unwrap()
                .ip_addrs()
                .copied()
                .collect::<Vec<_>>(),
            vec!["127.0.0.1:4000".parse::<SocketAddr>().unwrap()]
        );

        let relay = PeerSeed::parse_static(&format!("{id}@https://relay.example.test")).unwrap();
        assert_eq!(
            relay.endpoint_addr.as_ref().unwrap().relay_urls().count(),
            1
        );
        assert!(PeerSeed::parse_static("not a key").is_err());
        assert!(PeerSeed::parse_static(&format!("{id}@bad address")).is_err());
    }
}
