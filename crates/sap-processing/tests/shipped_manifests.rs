//! Manifests shipped in `config/models` must load with the current schema.
#![allow(unused_crate_dependencies)]

use std::path::Path;

use sap_processing::{BackendKind, ModelManifest, QWEN3_LANGUAGES};

#[test]
fn shipped_manifests_parse_and_validate() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/models");
    let mut bindings = Vec::new();
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            let text = std::fs::read_to_string(&path).unwrap();
            let manifest = ModelManifest::parse(&text)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            bindings.push(manifest.binding());
        }
    }
    let qwen = bindings
        .iter()
        .find(|binding| binding.id == "qwen3-asr")
        .expect("config/models has a Qwen3-ASR manifest");
    assert_eq!(qwen.backend, BackendKind::TranscribeCpp);
    assert_eq!(qwen.capabilities.languages, QWEN3_LANGUAGES);
}
