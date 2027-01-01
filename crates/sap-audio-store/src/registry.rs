use std::collections::HashMap;
use std::sync::Arc;

use sap_domain::{NetworkClass, NetworkClassifier};

use crate::{AudioStore, AudioStoreError, AudioStoreMeter, MeteredAudioStore};

/// Static destination metadata exposed for metering and costing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDestinationInfo {
    /// Whether bytes are sent over a network rather than a local filesystem.
    pub remote: bool,
    /// Destination network class.
    pub network_class: NetworkClass,
    /// Expected external lifecycle lifetime in seconds, when configured.
    pub lifecycle_seconds: Option<u64>,
}

impl Default for AudioDestinationInfo {
    fn default() -> Self {
        Self {
            remote: false,
            network_class: NetworkClass::SameRegion,
            lifecycle_seconds: None,
        }
    }
}

/// Named audio destinations with one configured default.
#[derive(Clone)]
pub struct AudioStoreRegistry {
    stores: HashMap<String, Arc<dyn AudioStore>>,
    default: String,
    destinations: HashMap<String, AudioDestinationInfo>,
    classifier: NetworkClassifier,
}

impl AudioStoreRegistry {
    /// Creates a registry. The default name must refer to one of the stores.
    pub fn new(
        default: impl Into<String>,
        stores: HashMap<String, Arc<dyn AudioStore>>,
    ) -> Result<Self, AudioStoreError> {
        let default = default.into();
        if !stores.contains_key(&default) {
            return Err(AudioStoreError::InvalidConfig(format!(
                "default destination '{default}' is not configured"
            )));
        }
        let destinations = stores
            .iter()
            .map(|(name, store)| {
                (
                    name.clone(),
                    AudioDestinationInfo {
                        remote: store.is_remote(),
                        ..AudioDestinationInfo::default()
                    },
                )
            })
            .collect();
        Ok(Self {
            stores,
            default,
            destinations,
            classifier: NetworkClassifier::default(),
        })
    }

    /// Attaches destination metadata and the network classifier.
    #[must_use]
    pub fn with_metadata(
        mut self,
        destinations: HashMap<String, AudioDestinationInfo>,
        classifier: NetworkClassifier,
    ) -> Self {
        self.destinations = destinations;
        self.classifier = classifier;
        self
    }

    /// Wraps every store in a metered decorator using `meter`.
    #[must_use]
    pub fn with_meter(self, meter: Arc<dyn AudioStoreMeter>) -> Self {
        let stores = self
            .stores
            .into_iter()
            .map(|(name, store)| {
                let metered: Arc<dyn AudioStore> = Arc::new(MeteredAudioStore::new(
                    name.clone(),
                    store,
                    Arc::clone(&meter),
                ));
                (name, metered)
            })
            .collect();
        Self { stores, ..self }
    }

    /// Returns the configured default destination name.
    pub fn default_name(&self) -> &str {
        &self.default
    }

    /// Returns a configured destination by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn AudioStore>> {
        self.stores.get(name).cloned()
    }

    /// Returns whether a destination name is configured.
    pub fn contains(&self, name: &str) -> bool {
        self.stores.contains_key(name)
    }

    /// Returns configured destination names in stable order.
    pub fn destination_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.stores.keys().cloned().collect();
        names.sort();
        names
    }

    /// Returns metadata for a destination.
    pub fn destination_info(&self, name: &str) -> Option<&AudioDestinationInfo> {
        self.destinations.get(name)
    }

    /// Returns the configured destination network class.
    #[must_use]
    pub fn destination_class(&self, name: &str) -> NetworkClass {
        self.destinations
            .get(name)
            .map(|info| info.network_class)
            .unwrap_or(NetworkClass::SameRegion)
    }

    /// Returns the configured network classifier.
    #[must_use]
    pub fn classifier(&self) -> &NetworkClassifier {
        &self.classifier
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalAudioStore;

    #[test]
    fn rejects_missing_default_and_resolves_named_store() {
        let stores: HashMap<String, Arc<dyn AudioStore>> = HashMap::from([(
            "local".to_owned(),
            Arc::new(LocalAudioStore::new("/tmp/registry-test")) as Arc<dyn AudioStore>,
        )]);
        assert!(AudioStoreRegistry::new("missing", stores.clone()).is_err());
        let registry = AudioStoreRegistry::new("local", stores).unwrap();
        assert_eq!(registry.default_name(), "local");
        assert!(registry.get("local").is_some());
        assert!(registry.get("missing").is_none());
    }
}
