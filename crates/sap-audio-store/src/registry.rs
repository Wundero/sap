use std::collections::HashMap;
use std::sync::Arc;

use crate::{AudioStore, AudioStoreError};

/// Named audio destinations with one configured default.
#[derive(Clone)]
pub struct AudioStoreRegistry {
    stores: HashMap<String, Arc<dyn AudioStore>>,
    default: String,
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
        Ok(Self { stores, default })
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
