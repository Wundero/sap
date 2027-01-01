//! Stable-name DNS discovery for cluster peers.
//!
//! Nodes join through a shared record name instead of per-node fixed addresses.
//! The same name can publish TXT seed entries (including DNS hostnames resolved to
//! A/AAAA addresses) and SRV gateway targets whose node id comes from the target
//! hostname label or a TXT record at the target host. Results are recomputed on every
//! discovery tick and never cached, so removed records disappear naturally.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use iroh::{EndpointAddr, RelayUrl};

use crate::error::ClusterError;
use crate::id::{NodeId, PeerSeed};
use crate::runtime::PeerDiscovery;
use async_trait::async_trait;

/// One SRV target returned by a [`DiscoveryResolver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceTarget {
    /// Target hostname (without a trailing dot).
    pub host: String,
    /// Service port.
    pub port: u16,
}

/// DNS lookup surface used by [`DnsDiscovery`].
///
/// Production uses the hickory resolver adapter in the server crate; tests supply an
/// in-memory fake so stable-name joining is verified without public DNS.
#[async_trait]
pub trait DiscoveryResolver: Send + Sync {
    /// Returns TXT record strings for `name`.
    async fn txt(&self, name: &str) -> Result<Vec<String>, ClusterError>;
    /// Returns SRV targets for `name`.
    async fn srv(&self, name: &str) -> Result<Vec<ServiceTarget>, ClusterError>;
    /// Resolves `host` to IP addresses.
    async fn addrs(&self, host: &str) -> Result<Vec<IpAddr>, ClusterError>;
}

/// Peer discovery backed by stable DNS names with TXT and SRV records.
pub struct DnsDiscovery {
    names: Vec<String>,
    resolver: Arc<dyn DiscoveryResolver>,
}

impl DnsDiscovery {
    /// Creates discovery for the configured stable record names.
    #[must_use]
    pub fn new(names: Vec<String>, resolver: Arc<dyn DiscoveryResolver>) -> Self {
        Self { names, resolver }
    }
}

#[async_trait]
impl PeerDiscovery for DnsDiscovery {
    async fn discover(&self) -> Result<Vec<PeerSeed>, ClusterError> {
        let mut peers: BTreeMap<NodeId, EndpointAddr> = BTreeMap::new();
        for name in &self.names {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            match self.resolver.txt(name).await {
                Ok(records) => {
                    for record in records {
                        for entry in split_seed_entries(&record) {
                            match self.parse_seed_entry(&entry).await {
                                Ok((node_id, addr)) => merge_peer(&mut peers, node_id, addr),
                                Err(error) => tracing::warn!(
                                    %error,
                                    %name,
                                    entry = %entry,
                                    "ignoring malformed cluster discovery entry"
                                ),
                            }
                        }
                    }
                }
                Err(error) => tracing::warn!(%error, %name, "cluster discovery TXT lookup failed"),
            }
            match self.resolver.srv(name).await {
                Ok(targets) => {
                    for target in targets {
                        match self.resolve_srv_target(&target).await {
                            Ok((node_id, addr)) => merge_peer(&mut peers, node_id, addr),
                            Err(error) => tracing::warn!(
                                %error,
                                %name,
                                host = %target.host,
                                port = target.port,
                                "ignoring unresolved cluster discovery SRV target"
                            ),
                        }
                    }
                }
                Err(error) => tracing::warn!(%error, %name, "cluster discovery SRV lookup failed"),
            }
        }
        Ok(peers
            .into_iter()
            .map(|(node_id, addr)| PeerSeed::new(node_id, Some(addr), false))
            .collect())
    }
}

impl DnsDiscovery {
    async fn parse_seed_entry(&self, entry: &str) -> Result<(NodeId, EndpointAddr), ClusterError> {
        let (node_part, addr_part) = entry
            .split_once('@')
            .map_or((entry, None), |parts| (parts.0, Some(parts.1)));
        let node_id = NodeId::new(node_part.trim())?;
        let endpoint_id = node_id.to_endpoint_id()?;
        let mut endpoint_addr = EndpointAddr::new(endpoint_id);
        if let Some(raw_addrs) = addr_part {
            let raw_addrs = raw_addrs.trim();
            if raw_addrs.is_empty() {
                return Err(ClusterError::InvalidPeer {
                    value: entry.to_owned(),
                    reason: "empty address".into(),
                });
            }
            for raw in raw_addrs
                .split(',')
                .map(str::trim)
                .filter(|raw| !raw.is_empty())
            {
                if let Ok(socket) = raw.parse::<SocketAddr>() {
                    endpoint_addr = endpoint_addr.with_ip_addr(socket);
                } else if raw.contains("://")
                    && let Ok(relay) = raw.parse::<RelayUrl>()
                {
                    endpoint_addr = endpoint_addr.with_relay_url(relay);
                } else {
                    let (host, port) =
                        raw.rsplit_once(':')
                            .ok_or_else(|| ClusterError::InvalidPeer {
                                value: entry.to_owned(),
                                reason: format!("unsupported address '{raw}'"),
                            })?;
                    let port = port.parse::<u16>().map_err(|_| ClusterError::InvalidPeer {
                        value: entry.to_owned(),
                        reason: format!("unsupported address '{raw}'"),
                    })?;
                    let host = host.trim().trim_end_matches('.');
                    if host.is_empty() {
                        return Err(ClusterError::InvalidPeer {
                            value: entry.to_owned(),
                            reason: format!("unsupported address '{raw}'"),
                        });
                    }
                    let addrs = self.resolver.addrs(host).await?;
                    if addrs.is_empty() {
                        return Err(ClusterError::InvalidPeer {
                            value: entry.to_owned(),
                            reason: format!("host '{host}' did not resolve"),
                        });
                    }
                    for ip in addrs {
                        endpoint_addr = endpoint_addr.with_ip_addr(SocketAddr::new(ip, port));
                    }
                }
            }
        }
        Ok((node_id, endpoint_addr))
    }

    async fn resolve_srv_target(
        &self,
        target: &ServiceTarget,
    ) -> Result<(NodeId, EndpointAddr), ClusterError> {
        let host = target.host.trim().trim_end_matches('.');
        let node_id = match node_id_from_hostname(host) {
            Some(node_id) => node_id,
            None => {
                let records = self.resolver.txt(host).await?;
                records
                    .iter()
                    .flat_map(|record| record.split(','))
                    .find_map(node_id_from_txt_value)
                    .ok_or_else(|| ClusterError::InvalidPeer {
                        value: host.to_owned(),
                        reason: "SRV target has no node id label or TXT node id".into(),
                    })?
            }
        };
        let endpoint_id = node_id.to_endpoint_id()?;
        let mut endpoint_addr = EndpointAddr::new(endpoint_id);
        for ip in self.resolver.addrs(host).await? {
            endpoint_addr = endpoint_addr.with_ip_addr(SocketAddr::new(ip, target.port));
        }
        Ok((node_id, endpoint_addr))
    }
}

fn split_seed_entries(record: &str) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    for token in record
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        let continues = !token.contains('@')
            && looks_like_address(token)
            && entries.last().is_some_and(|entry| entry.contains('@'));
        if continues {
            if let Some(entry) = entries.last_mut() {
                entry.push(',');
                entry.push_str(token);
            }
        } else {
            entries.push(token.to_owned());
        }
    }
    entries
}

fn looks_like_address(raw: &str) -> bool {
    raw.parse::<SocketAddr>().is_ok()
        || (raw.contains("://") && raw.parse::<RelayUrl>().is_ok())
        || raw.rsplit_once(':').is_some_and(|(host, port)| {
            !host.trim().trim_end_matches('.').is_empty() && port.parse::<u16>().is_ok()
        })
}

fn merge_peer(peers: &mut BTreeMap<NodeId, EndpointAddr>, node_id: NodeId, addr: EndpointAddr) {
    match peers.get_mut(&node_id) {
        Some(existing) => {
            let mut merged = existing.clone();
            for relay in addr.relay_urls() {
                merged = merged.with_relay_url(relay.clone());
            }
            merged.addrs.extend(addr.addrs);
            *existing = merged;
        }
        None => {
            peers.insert(node_id, addr);
        }
    }
}

fn node_id_from_hostname(host: &str) -> Option<NodeId> {
    let label = host.split('.').next()?;
    let node_id = NodeId::new(label).ok()?;
    node_id.to_endpoint_id().ok()?;
    Some(node_id)
}

fn node_id_from_txt_value(value: &str) -> Option<NodeId> {
    let value = value.trim();
    let candidate = value
        .strip_prefix("node_id=")
        .or_else(|| value.strip_prefix("id="))
        .unwrap_or(value)
        .trim();
    let node_id = NodeId::new(candidate).ok()?;
    node_id.to_endpoint_id().ok()?;
    Some(node_id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::IpAddr;
    use std::sync::Mutex;

    use iroh::SecretKey;

    use super::*;

    #[derive(Default)]
    struct FakeResolver {
        txt: Mutex<BTreeMap<String, Vec<String>>>,
        srv: Mutex<BTreeMap<String, Vec<ServiceTarget>>>,
        addrs: Mutex<BTreeMap<String, Vec<IpAddr>>>,
    }

    impl FakeResolver {
        fn txt(&self, name: &str, values: Vec<&str>) {
            self.txt.lock().unwrap().insert(
                name.to_owned(),
                values.into_iter().map(str::to_owned).collect(),
            );
        }

        fn srv(&self, name: &str, values: Vec<(&str, u16)>) {
            self.srv.lock().unwrap().insert(
                name.to_owned(),
                values
                    .into_iter()
                    .map(|(host, port)| ServiceTarget {
                        host: host.to_owned(),
                        port,
                    })
                    .collect(),
            );
        }

        fn addrs(&self, host: &str, values: &[&str]) {
            self.addrs.lock().unwrap().insert(
                host.to_owned(),
                values.iter().map(|ip| ip.parse().unwrap()).collect(),
            );
        }
    }

    #[async_trait]
    impl DiscoveryResolver for FakeResolver {
        async fn txt(&self, name: &str) -> Result<Vec<String>, ClusterError> {
            Ok(self
                .txt
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or_default())
        }

        async fn srv(&self, name: &str) -> Result<Vec<ServiceTarget>, ClusterError> {
            Ok(self
                .srv
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or_default())
        }

        async fn addrs(&self, host: &str) -> Result<Vec<IpAddr>, ClusterError> {
            Ok(self
                .addrs
                .lock()
                .unwrap()
                .get(host)
                .cloned()
                .unwrap_or_default())
        }
    }

    fn node_id(byte: u8) -> NodeId {
        NodeId::from_endpoint_id(SecretKey::from_bytes(&[byte; 32]).public())
    }

    fn socket_addrs(seed: &PeerSeed) -> Vec<SocketAddr> {
        seed.endpoint_addr
            .as_ref()
            .unwrap()
            .ip_addrs()
            .copied()
            .collect()
    }

    #[tokio::test]
    async fn txt_entries_resolve_stable_hostnames_to_peer_addresses() {
        let resolver = Arc::new(FakeResolver::default());
        let id = node_id(7);
        resolver.txt(
            "_sap._tcp.cluster.internal",
            vec![&format!("{id}@gateway-a.cluster.internal:4000")],
        );
        resolver.addrs("gateway-a.cluster.internal", &["127.0.0.1", "10.0.0.12"]);
        let discovery =
            DnsDiscovery::new(vec!["_sap._tcp.cluster.internal".into()], resolver.clone());
        let peers = discovery.discover().await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].node_id, id);
        assert!(!peers[0].static_seed);
        assert_eq!(
            socket_addrs(&peers[0])
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            [
                "127.0.0.1:4000".parse::<SocketAddr>().unwrap(),
                "10.0.0.12:4000".parse().unwrap(),
            ]
            .into_iter()
            .collect()
        );
    }

    #[tokio::test]
    async fn srv_targets_resolve_node_ids_from_label_or_target_txt_and_merge() {
        let resolver = Arc::new(FakeResolver::default());
        let first = node_id(3);
        let second = node_id(4);
        resolver.srv(
            "_sap._tcp.cluster.internal",
            vec![
                (&format!("{first}.gateway.internal"), 4000),
                ("gw2.internal", 4100),
            ],
        );
        resolver.addrs(&format!("{first}.gateway.internal"), &["10.0.0.3"]);
        resolver.addrs("gw2.internal", &["10.0.0.4"]);
        resolver.txt("gw2.internal", vec![&format!("node_id={second}")]);
        resolver.txt(
            "_sap._tcp.cluster.internal",
            vec![&format!("{first}@10.0.0.30:4000")],
        );
        let discovery =
            DnsDiscovery::new(vec!["_sap._tcp.cluster.internal".into()], resolver.clone());
        let peers = discovery.discover().await.unwrap();
        assert_eq!(peers.len(), 2);
        let by_id: BTreeMap<_, _> = peers
            .iter()
            .map(|seed| (seed.node_id.clone(), seed))
            .collect();
        assert_eq!(
            socket_addrs(by_id[&first])
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            [
                "10.0.0.3:4000".parse::<SocketAddr>().unwrap(),
                "10.0.0.30:4000".parse().unwrap(),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            socket_addrs(by_id[&second]),
            vec!["10.0.0.4:4100".parse::<SocketAddr>().unwrap()]
        );
    }

    #[tokio::test]
    async fn malformed_and_unresolvable_entries_are_skipped_and_removed_records_disappear() {
        let resolver = Arc::new(FakeResolver::default());
        let valid = node_id(9);
        resolver.txt(
            "cluster.internal",
            vec![
                &format!("not a peer,{valid}@127.0.0.1:4000"),
                &format!("{}@missing.internal:4000", node_id(10)),
            ],
        );
        let discovery = DnsDiscovery::new(vec!["cluster.internal".into()], resolver.clone());
        let peers = discovery.discover().await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].node_id, valid);

        resolver.txt.lock().unwrap().remove("cluster.internal");
        let peers = discovery.discover().await.unwrap();
        assert!(
            peers.is_empty(),
            "removed discovery records must clear peers"
        );
    }

    #[tokio::test]
    async fn relay_url_entries_are_preserved() {
        let resolver = Arc::new(FakeResolver::default());
        let id = node_id(11);
        resolver.txt(
            "cluster.internal",
            vec![&format!("{id}@https://relay.example.test")],
        );
        let discovery = DnsDiscovery::new(vec!["cluster.internal".into()], resolver.clone());
        let peers = discovery.discover().await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(
            peers[0]
                .endpoint_addr
                .as_ref()
                .unwrap()
                .relay_urls()
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn txt_entries_parse_multiple_addresses_per_peer_and_multiple_peers() {
        let resolver = Arc::new(FakeResolver::default());
        let first = node_id(12);
        let second = node_id(13);
        resolver.txt(
            "cluster.internal",
            vec![
                &format!("{first}@10.0.0.1:4000,10.0.0.2:4000"),
                &format!("not-a-peer,{second}@10.0.0.3:4000"),
            ],
        );
        let discovery = DnsDiscovery::new(vec!["cluster.internal".into()], resolver.clone());
        let peers = discovery.discover().await.unwrap();
        assert_eq!(peers.len(), 2);
        let by_id: BTreeMap<_, _> = peers
            .iter()
            .map(|seed| (seed.node_id.clone(), seed))
            .collect();
        assert_eq!(
            socket_addrs(by_id[&first])
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            [
                "10.0.0.1:4000".parse::<SocketAddr>().unwrap(),
                "10.0.0.2:4000".parse().unwrap(),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            socket_addrs(by_id[&second]),
            vec!["10.0.0.3:4000".parse::<SocketAddr>().unwrap()]
        );
    }

    #[tokio::test]
    async fn later_relay_urls_merge_into_existing_peer() {
        let resolver = Arc::new(FakeResolver::default());
        let id = node_id(14);
        resolver.txt(
            "cluster.internal",
            vec![
                &format!("{id}@10.0.0.1:4000"),
                &format!("{id}@https://relay.example.test"),
            ],
        );
        let discovery = DnsDiscovery::new(vec!["cluster.internal".into()], resolver.clone());
        let peers = discovery.discover().await.unwrap();
        assert_eq!(peers.len(), 1);
        let addr = peers[0].endpoint_addr.as_ref().unwrap();
        assert_eq!(
            addr.ip_addrs().copied().collect::<Vec<_>>(),
            vec!["10.0.0.1:4000".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(addr.relay_urls().count(), 1);
    }
}
