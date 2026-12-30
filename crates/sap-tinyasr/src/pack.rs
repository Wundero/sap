//! Checksum-verified, lazily loaded tinyasr pack storage.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::catalog::PackCatalog;
use crate::language::{LanguageMatch, resolve_language};

/// Options controlling pack lookup and tinyasr worker threads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PackStoreOptions {
    pub(crate) max_loaded_packs: usize,
    pub(crate) worker_threads: usize,
}

/// A loaded tinyasr pack shared across concurrent requests.
pub(crate) struct LoadedPack {
    pub(crate) models: tinyasr::Models,
    #[allow(dead_code)]
    pub(crate) pack_id: String,
}

/// Bounded least-recently-used cache that keeps evicted values alive while callers hold an `Arc`.
pub(crate) struct LruCache<T> {
    max_entries: usize,
    entries: HashMap<String, Arc<T>>,
    order: VecDeque<String>,
}

impl<T> LruCache<T> {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub(crate) fn get(&mut self, key: &str) -> Option<Arc<T>> {
        let value = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(value)
    }

    pub(crate) fn insert(&mut self, key: String, value: Arc<T>) -> Vec<Arc<T>> {
        self.entries.insert(key.clone(), value);
        self.touch(&key);
        let mut evicted = Vec::new();
        while self.entries.len() > self.max_entries {
            let Some(oldest) = self.order.pop_back() else {
                break;
            };
            if let Some(value) = self.entries.remove(&oldest) {
                evicted.push(value);
            }
        }
        evicted
    }

    pub(crate) fn remove(&mut self, key: &str) -> bool {
        self.order.retain(|entry| entry != key);
        self.entries.remove(key).is_some()
    }

    fn touch(&mut self, key: &str) {
        if let Some(index) = self.order.iter().position(|entry| entry == key) {
            self.order.remove(index);
        }
        self.order.push_front(key.to_owned());
    }
}

/// Pack files available in one verified tinyasr artifact directory.
pub(crate) struct PackStore {
    catalog: PackCatalog,
    assets: PathBuf,
    available_ids: BTreeSet<String>,
    #[cfg(test)]
    available_languages: BTreeSet<String>,
    vad_path: PathBuf,
    tinypar_path: Option<PathBuf>,
    worker_threads: usize,
    cache: Mutex<LruCache<LoadedPack>>,
}

impl PackStore {
    pub(crate) fn open(
        assets: &Path,
        catalog: PackCatalog,
        options: PackStoreOptions,
    ) -> Result<Self, String> {
        let vad = catalog
            .shared
            .iter()
            .find(|file| file.name == "silero_vad.onnx")
            .ok_or_else(|| "tinyasr catalog is missing silero_vad.onnx".to_owned())?;
        let vad_path = assets.join(&vad.name);
        verify_runtime_file(
            &vad_path,
            &vad.runtime_sha256,
            vad.runtime_size_bytes,
            "silero_vad.onnx",
        )?;
        let tinypar_path = match catalog
            .shared
            .iter()
            .find(|file| file.name == "tinypar.tpar")
        {
            Some(para) => {
                let path = assets.join(&para.name);
                if path.is_file() {
                    verify_runtime_file(
                        &path,
                        &para.runtime_sha256,
                        para.runtime_size_bytes,
                        "tinypar.tpar",
                    )?;
                    Some(path)
                } else {
                    None
                }
            }
            None => None,
        };
        let mut available_ids = BTreeSet::new();
        #[cfg(test)]
        let mut available_languages = BTreeSet::new();
        for pack in &catalog.packs {
            if assets.join(&pack.file).is_file() {
                available_ids.insert(pack.id.clone());
                #[cfg(test)]
                available_languages.extend(pack.languages.iter().cloned());
            }
        }
        if available_ids.is_empty() {
            return Err(format!(
                "no tinyasr packs found in {}; package at least one configured .tzf pack and silero_vad.onnx",
                assets.display()
            ));
        }
        Ok(Self {
            catalog,
            assets: assets.to_path_buf(),
            available_ids,
            #[cfg(test)]
            available_languages,
            vad_path,
            tinypar_path,
            worker_threads: options.worker_threads.max(1),
            cache: Mutex::new(LruCache::new(options.max_loaded_packs)),
        })
    }

    #[cfg(test)]
    pub(crate) fn available_languages(&self) -> &BTreeSet<String> {
        &self.available_languages
    }

    pub(crate) fn resolve_language(
        &self,
        requested: Option<&str>,
    ) -> Result<LanguageMatch, String> {
        resolve_language(&self.catalog, &self.available_ids, requested)
    }

    pub(crate) fn load_pack_for_language(
        &self,
        requested: Option<&str>,
    ) -> Result<(LanguageMatch, Arc<LoadedPack>), String> {
        let match_ = self.resolve_language(requested)?;
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pack) = cache.get(&match_.pack_id) {
            return Ok((match_, pack));
        }
        let pack = Arc::new(self.load_pack(&match_.pack_id)?);
        cache.insert(match_.pack_id.clone(), pack.clone());
        Ok((match_, pack))
    }

    pub(crate) fn evict_pack(&self, pack_id: &str) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.remove(pack_id);
    }

    fn load_pack(&self, pack_id: &str) -> Result<LoadedPack, String> {
        let pack = self
            .catalog
            .pack(pack_id)
            .ok_or_else(|| format!("unknown tinyasr pack '{pack_id}'"))?;
        let path = self.assets.join(&pack.file);
        verify_runtime_file(
            &path,
            &pack.runtime_sha256,
            pack.runtime_size_bytes,
            &format!("pack '{pack_id}'"),
        )?;
        let mut models = tinyasr::Models::load_file(&path, &self.vad_path)
            .map_err(|error| format!("tinyasr failed to load pack '{pack_id}': {error}"))?;
        if let Some(para) = &self.tinypar_path {
            models.set_para_file(Some(para)).map_err(|error| {
                format!("tinyasr failed to load tinypar for pack '{pack_id}': {error}")
            })?;
        }
        models.set_threads(self.worker_threads);
        Ok(LoadedPack {
            models,
            pack_id: pack_id.to_owned(),
        })
    }
}

fn verify_runtime_file(
    path: &Path,
    expected_sha256: &str,
    expected_size: u64,
    label: &str,
) -> Result<(), String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("tinyasr {label} is missing at {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "tinyasr {label} at {} is not a regular file",
            path.display()
        ));
    }
    if metadata.len() != expected_size {
        return Err(format!(
            "tinyasr {label} size mismatch for {}: expected {expected_size}, got {}",
            path.display(),
            metadata.len()
        ));
    }
    PackCatalog::verify_runtime_file(path, expected_sha256)
        .map_err(|error| format!("tinyasr {label}: {error}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use super::{LruCache, PackStore, PackStoreOptions};
    use crate::catalog::{ModelSource, PackArtifact, PackCatalog, SharedArtifact};
    use sha2::{Digest, Sha256};

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn catalog(vad: &[u8], packs: &[(&str, &str, &[u8])]) -> PackCatalog {
        PackCatalog {
            schema: 1,
            source: ModelSource {
                repository: "https://example.test/tinyasr".into(),
                commit: "a".repeat(40),
                license: "Apache-2.0".into(),
                license_url: "https://example.test/LICENSE".into(),
                attribution: "Apache-2.0 test".into(),
            },
            aliases: Default::default(),
            shared: vec![SharedArtifact {
                name: "silero_vad.onnx".into(),
                archive: "silero_vad.onnx.gz".into(),
                url: "https://example.test/vad.gz".into(),
                sha256: "b".repeat(64),
                size_bytes: 1,
                runtime_sha256: sha(vad),
                runtime_size_bytes: vad.len() as u64,
            }],
            packs: packs
                .iter()
                .map(|(id, language, bytes)| PackArtifact {
                    id: (*id).into(),
                    file: format!("{id}.tzf"),
                    archive: format!("{id}.tzf.gz"),
                    url: "https://example.test/pack.gz".into(),
                    languages: vec![(*language).into()],
                    sha256: "c".repeat(64),
                    size_bytes: 1,
                    runtime_sha256: sha(bytes),
                    runtime_size_bytes: bytes.len() as u64,
                })
                .collect(),
        }
    }

    fn options() -> PackStoreOptions {
        PackStoreOptions {
            max_loaded_packs: 1,
            worker_threads: 1,
        }
    }

    #[test]
    fn lru_cache_evicts_least_recently_used_and_keeps_in_use_arcs() {
        let mut cache = LruCache::new(2);
        let first = Arc::new("first");
        let second = Arc::new("second");
        let third = Arc::new("third");
        assert!(cache.insert("first".into(), first.clone()).is_empty());
        assert!(cache.insert("second".into(), second).is_empty());
        assert_eq!(cache.get("first"), Some(first.clone()));
        let evicted = cache.insert("third".into(), third.clone());
        assert_eq!(evicted.len(), 1);
        assert_eq!(*evicted[0], "second");
        assert_eq!(cache.get("second"), None);
        assert_eq!(cache.get("first"), Some(first));
        assert_eq!(cache.get("third"), Some(third));
    }

    #[test]
    fn open_requires_vad_and_discovers_only_present_packs() {
        let dir = tempfile::tempdir().unwrap();
        let vad = b"vad";
        let fixture = catalog(vad, &[("kk-ky", "kk", b"kk"), ("tr-az", "tr", b"tr")]);
        let error = PackStore::open(dir.path(), fixture.clone(), options())
            .err()
            .unwrap();
        assert!(error.contains("silero_vad.onnx"), "{error}");

        std::fs::write(dir.path().join("silero_vad.onnx"), b"wrong").unwrap();
        let error = PackStore::open(dir.path(), fixture.clone(), options())
            .err()
            .unwrap();
        assert!(
            error.contains("size mismatch") || error.contains("checksum mismatch"),
            "{error}"
        );

        std::fs::write(dir.path().join("silero_vad.onnx"), vad).unwrap();
        std::fs::write(dir.path().join("kk-ky.tzf"), b"kk").unwrap();
        let store = PackStore::open(dir.path(), fixture, options()).unwrap();
        assert_eq!(
            store.available_languages(),
            &BTreeSet::from(["kk".to_owned()])
        );
        let error = store.resolve_language(Some("tr")).unwrap_err();
        assert!(error.contains("does not support"), "{error}");
    }

    #[test]
    fn load_rejects_checksum_mismatch_before_model_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let vad = b"vad";
        let fixture = catalog(vad, &[("kk-ky", "kk", b"good pack")]);
        std::fs::write(dir.path().join("silero_vad.onnx"), vad).unwrap();
        std::fs::write(dir.path().join("kk-ky.tzf"), b"tampered!").unwrap();
        let store = PackStore::open(dir.path(), fixture, options()).unwrap();
        let error = store.load_pack_for_language(Some("kk")).err().unwrap();
        assert!(error.contains("checksum mismatch"), "{error}");
    }

    #[test]
    fn load_reports_open_pack_error_when_checksum_matches_invalid_model() {
        let dir = tempfile::tempdir().unwrap();
        let vad = b"vad";
        let fixture = catalog(vad, &[("kk-ky", "kk", b"not a model")]);
        std::fs::write(dir.path().join("silero_vad.onnx"), vad).unwrap();
        std::fs::write(dir.path().join("kk-ky.tzf"), b"not a model").unwrap();
        let store = PackStore::open(dir.path(), fixture, options()).unwrap();
        let error = store.load_pack_for_language(Some("kk")).err().unwrap();
        assert!(error.contains("tinyasr"), "{error}");
        assert!(error.contains("kk"), "{error}");
    }
}
